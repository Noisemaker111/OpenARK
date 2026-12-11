//! Full-3D Flat Cache-Aligned Spatial BVH & Broadphase Engine.
//!
//! Designed with **ZERO 2D heightfield assumptions** — uses 3-axis binned Surface Area
//! Heuristic (SAH) across `(X, Y, Z)` so outdoor islands, multi-layer Aberration caves,
//! deep ocean Z-columns, and Genesis Zero-G Space asteroids all partition cleanly in 3D.
//!
//! Supports zero-alloc frustum culling, ordered front-to-back raycasts, sphere/AABB
//! overlap queries, and O(log N) incremental actor moves with fat-AABB hysteresis and
//! bottom-up dirty refit (no full rebuild required).

use crate::math::{Aabb, Frustum, FrustumTest, Ray, Vec3};

const LEAF_MAX_ACTORS: usize = 4;
const SAH_BINS: usize = 8;

/// 32-byte cache-aligned flat BVH node (2 nodes per 64-byte L1 cache line).
#[repr(C, align(32))]
#[derive(Clone, Copy, Debug)]
pub struct BvhNode {
    pub min: [f32; 3],
    /// If `count > 0`, start offset into `leaf_actors`; else index of left child (`right = left + 1`).
    pub left_or_first: u32,
    pub max: [f32; 3],
    /// `0` = internal node, `> 0` = leaf actor count.
    pub count: u32,
}

impl BvhNode {
    #[inline(always)]
    pub fn aabb(&self) -> Aabb {
        Aabb::new(Vec3::from_array(self.min), Vec3::from_array(self.max))
    }

    #[inline(always)]
    pub fn set_aabb(&mut self, aabb: Aabb) {
        self.min = aabb.min.to_array();
        self.max = aabb.max.to_array();
    }

    #[inline(always)]
    pub fn is_leaf(&self) -> bool {
        self.count > 0
    }
}

/// Closest raycast hit result.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    pub actor_id: u32,
    pub t: f32,
}

/// Statistics for incremental batch updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateStats {
    pub total_updates: usize,
    pub absorbed_by_fat_aabb: usize,
    pub refitted_leaves: usize,
    pub refitted_ancestors: usize,
}

/// Full-3D flat BVH supporting 100k+ world actors/foliage and fast incremental dynamic moves.
pub struct SpatialBvh {
    nodes: Vec<BvhNode>,
    parents: Vec<u32>,
    leaf_actors: Vec<u32>,
    actor_aabbs: Vec<Aabb>,
    fat_aabbs: Vec<Aabb>,
    actor_to_leaf: Vec<u32>,
    fat_margin: f32,
    /// Reusable generation stamps for zero-alloc batch refit deduplication.
    dirty_stamp: Vec<u32>,
    dirty_gen: u32,
    dirty_leaves: Vec<u32>,
}

impl SpatialBvh {
    /// Build a full-3D SAH BVH over `aabbs` (actor IDs are `0..aabbs.len()`).
    /// `fat_margin` pads leaf/internal bounds to absorb small dynamic movements without refits.
    pub fn build(aabbs: &[Aabb], fat_margin: f32) -> Self {
        let n = aabbs.len();
        let actor_aabbs = aabbs.to_vec();
        let mut fat_aabbs = Vec::with_capacity(n);
        let mut centroids = Vec::with_capacity(n);
        let mut leaf_actors = Vec::with_capacity(n);

        for (i, &b) in aabbs.iter().enumerate() {
            let fat = if fat_margin > 0.0 { b.expand(fat_margin) } else { b };
            fat_aabbs.push(fat);
            centroids.push(fat.center());
            leaf_actors.push(i as u32);
        }

        if n == 0 {
            return Self {
                nodes: Vec::new(),
                parents: Vec::new(),
                leaf_actors,
                actor_aabbs,
                fat_aabbs,
                actor_to_leaf: Vec::new(),
                fat_margin,
                dirty_stamp: Vec::new(),
                dirty_gen: 0,
                dirty_leaves: Vec::new(),
            };
        }

        let max_nodes = (2 * n).max(1);
        let mut nodes = Vec::with_capacity(max_nodes);
        let mut parents = Vec::with_capacity(max_nodes);
        let mut actor_to_leaf = vec![0u32; n];

        // Push root node (index 0)
        nodes.push(BvhNode {
            min: [0.0; 3],
            left_or_first: 0,
            max: [0.0; 3],
            count: n as u32,
        });
        parents.push(u32::MAX);

        // Iterative build stack: (node_idx, first_actor, actor_count)
        let mut stack = Vec::with_capacity(128);
        stack.push((0u32, 0usize, n));

        while let Some((node_idx, first, count)) = stack.pop() {
            // Compute tight bounds & centroid bounds over all 3 axes (X, Y, Z)
            let mut bounds = Aabb::EMPTY;
            let mut c_bounds = Aabb::EMPTY;
            for &aid in &leaf_actors[first..first + count] {
                let idx = aid as usize;
                bounds = bounds.union(fat_aabbs[idx]);
                c_bounds = c_bounds.grow_point(centroids[idx]);
            }

            nodes[node_idx as usize].set_aabb(bounds);

            if count <= LEAF_MAX_ACTORS {
                nodes[node_idx as usize].left_or_first = first as u32;
                nodes[node_idx as usize].count = count as u32;
                for &aid in &leaf_actors[first..first + count] {
                    actor_to_leaf[aid as usize] = node_idx;
                }
                continue;
            }

            // Full-3D Binned SAH across all 3 axes (0=X, 1=Y, 2=Z)
            let (best_axis, best_split_pos, found_sah) =
                find_best_3d_sah_split(&leaf_actors[first..first + count], &fat_aabbs, &centroids, c_bounds);

            let mid = if found_sah {
                let slice = &mut leaf_actors[first..first + count];
                let mut i = 0usize;
                let mut j = slice.len();
                while i < j {
                    let c = axis_component(centroids[slice[i] as usize], best_axis);
                    if c < best_split_pos {
                        i += 1;
                    } else {
                        j -= 1;
                        slice.swap(i, j);
                    }
                }
                if i == 0 || i == count {
                    first + count / 2
                } else {
                    first + i
                }
            } else {
                // Degenerate identical centroids: clean median split so depth stays O(log N)
                first + count / 2
            };

            let left_count = mid - first;
            let right_count = count - left_count;

            let left_idx = nodes.len() as u32;
            let right_idx = left_idx + 1;
            nodes.push(BvhNode {
                min: [0.0; 3],
                left_or_first: first as u32,
                max: [0.0; 3],
                count: left_count as u32,
            });
            nodes.push(BvhNode {
                min: [0.0; 3],
                left_or_first: mid as u32,
                max: [0.0; 3],
                count: right_count as u32,
            });
            parents.push(node_idx);
            parents.push(node_idx);

            nodes[node_idx as usize].left_or_first = left_idx;
            nodes[node_idx as usize].count = 0;

            // Push larger child first so smaller child is processed first (keeps stack tiny)
            if left_count > right_count {
                stack.push((left_idx, first, left_count));
                stack.push((right_idx, mid, right_count));
            } else {
                stack.push((right_idx, mid, right_count));
                stack.push((left_idx, first, left_count));
            }
        }

        let node_count = nodes.len();
        Self {
            nodes,
            parents,
            leaf_actors,
            actor_aabbs,
            fat_aabbs,
            actor_to_leaf,
            fat_margin,
            dirty_stamp: vec![0; node_count],
            dirty_gen: 0,
            dirty_leaves: Vec::with_capacity(256),
        }
    }

    #[inline]
    pub fn actor_count(&self) -> usize {
        self.actor_aabbs.len()
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn actor_aabb(&self, actor_id: u32) -> Aabb {
        self.actor_aabbs[actor_id as usize]
    }

    /// Incrementally update a single actor's 3D AABB with O(log N) ancestor refit.
    /// Returns `true` if the move escaped its fat AABB and triggered a tree refit.
    #[inline]
    pub fn update_actor(&mut self, actor_id: u32, new_aabb: Aabb) -> bool {
        let idx = actor_id as usize;
        self.actor_aabbs[idx] = new_aabb;

        if self.fat_aabbs[idx].contains_aabb(new_aabb) {
            return false;
        }

        self.fat_aabbs[idx] = if self.fat_margin > 0.0 {
            new_aabb.expand(self.fat_margin)
        } else {
            new_aabb
        };

        let leaf_idx = self.actor_to_leaf[idx];
        self.refit_from_leaf(leaf_idx);
        true
    }

    /// Batch incremental actor moves (e.g. 2,000 moving dinos per frame) with zero heap allocs.
    pub fn batch_update_actors(&mut self, updates: &[(u32, Aabb)]) -> UpdateStats {
        let mut stats = UpdateStats {
            total_updates: updates.len(),
            ..Default::default()
        };
        if self.nodes.is_empty() || updates.is_empty() {
            return stats;
        }

        self.dirty_gen = self.dirty_gen.wrapping_add(1);
        if self.dirty_gen == 0 {
            self.dirty_stamp.fill(0);
            self.dirty_gen = 1;
        }
        let gen = self.dirty_gen;
        self.dirty_leaves.clear();

        for &(actor_id, new_aabb) in updates {
            let idx = actor_id as usize;
            self.actor_aabbs[idx] = new_aabb;
            if self.fat_aabbs[idx].contains_aabb(new_aabb) {
                stats.absorbed_by_fat_aabb += 1;
                continue;
            }
            self.fat_aabbs[idx] = if self.fat_margin > 0.0 {
                new_aabb.expand(self.fat_margin)
            } else {
                new_aabb
            };
            let leaf_idx = self.actor_to_leaf[idx];
            if self.dirty_stamp[leaf_idx as usize] != gen {
                self.dirty_stamp[leaf_idx as usize] = gen;
                self.dirty_leaves.push(leaf_idx);
            }
        }

        stats.refitted_leaves = self.dirty_leaves.len();
        // Refit each unique dirty leaf and propagate upward with early exit when bounds stabilize
        for i in 0..self.dirty_leaves.len() {
            let leaf_idx = self.dirty_leaves[i];
            stats.refitted_ancestors += self.refit_from_leaf(leaf_idx);
        }
        stats
    }

    #[inline]
    fn refit_from_leaf(&mut self, leaf_idx: u32) -> usize {
        let leaf = self.nodes[leaf_idx as usize];
        let first = leaf.left_or_first as usize;
        let count = leaf.count as usize;

        let mut leaf_bounds = Aabb::EMPTY;
        for &aid in &self.leaf_actors[first..first + count] {
            leaf_bounds = leaf_bounds.union(self.fat_aabbs[aid as usize]);
        }
        if leaf_bounds == leaf.aabb() {
            return 0;
        }
        self.nodes[leaf_idx as usize].set_aabb(leaf_bounds);

        let mut cur = self.parents[leaf_idx as usize];
        let mut ancestors = 0usize;
        while cur != u32::MAX {
            let node = self.nodes[cur as usize];
            let left = self.nodes[node.left_or_first as usize].aabb();
            let right = self.nodes[(node.left_or_first + 1) as usize].aabb();
            let merged = left.union(right);
            if merged == node.aabb() {
                break;
            }
            self.nodes[cur as usize].set_aabb(merged);
            ancestors += 1;
            cur = self.parents[cur as usize];
        }
        ancestors
    }

    /// Zero-alloc hierarchical 3D frustum cull. Appends visible actor IDs into `out`.
    /// Uses `FrustumTest::Inside` subtree fast-path for interior branches while keeping
    /// 100% exact parity with brute-force `frustum.intersects_aabb(actor_aabb)`.
    pub fn query_frustum(&self, frustum: &Frustum, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() {
            return;
        }

        // Fixed stack: (node_idx, fully_inside_parent)
        let mut stack = [(0u32, false); 128];
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let (node_idx, parent_inside) = stack[sp];
            let node = &self.nodes[node_idx as usize];

            let fully_inside = if parent_inside {
                true
            } else {
                match frustum.classify_aabb(node.aabb()) {
                    FrustumTest::Outside => continue,
                    FrustumTest::Inside => true,
                    FrustumTest::Intersecting => false,
                }
            };

            if node.is_leaf() {
                let first = node.left_or_first as usize;
                let end = first + node.count as usize;
                if fully_inside {
                    out.extend_from_slice(&self.leaf_actors[first..end]);
                } else {
                    for &aid in &self.leaf_actors[first..end] {
                        if frustum.intersects_aabb(self.actor_aabbs[aid as usize]) {
                            out.push(aid);
                        }
                    }
                }
            } else {
                let left = node.left_or_first;
                stack[sp] = (left + 1, fully_inside);
                stack[sp + 1] = (left, fully_inside);
                sp += 2;
            }
        }
    }

    /// Zero-alloc ordered front-to-back 3D raycast returning the closest hit actor.
    /// Deterministic tie-breaking (`actor_id < best_actor_id` when `t == best_t`) guarantees
    /// 100% exact parity against brute-force reference.
    #[inline]
    pub fn raycast_closest(&self, ray: &Ray) -> Option<RayHit> {
        if self.nodes.is_empty() {
            return None;
        }
        if self.nodes[0].aabb().intersect_ray(ray, 0.0, ray.max_t).is_none() {
            return None;
        }

        let mut best_t = ray.max_t;
        let mut best_actor = u32::MAX;

        // Stack holds (node_idx, node_entry_t)
        let mut stack = [(0u32, 0.0f32); 128];
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let (node_idx, node_t) = stack[sp];
            if node_t > best_t {
                continue;
            }
            let node = &self.nodes[node_idx as usize];
            if node.is_leaf() {
                let first = node.left_or_first as usize;
                let end = first + node.count as usize;
                for &aid in &self.leaf_actors[first..end] {
                    if let Some(t) = self.actor_aabbs[aid as usize].intersect_ray(ray, 0.0, best_t) {
                        if t < best_t || (t == best_t && aid < best_actor) {
                            best_t = t;
                            best_actor = aid;
                        }
                    }
                }
            } else {
                let left = node.left_or_first;
                let right = left + 1;
                let tl = self.nodes[left as usize].aabb().intersect_ray(ray, 0.0, best_t);
                let tr = self.nodes[right as usize].aabb().intersect_ray(ray, 0.0, best_t);

                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        // Push farther child first so nearer child pops first
                        if dl <= dr {
                            stack[sp] = (right, dr);
                            stack[sp + 1] = (left, dl);
                        } else {
                            stack[sp] = (left, dl);
                            stack[sp + 1] = (right, dr);
                        }
                        sp += 2;
                    }
                    (Some(dl), None) => {
                        stack[sp] = (left, dl);
                        sp += 1;
                    }
                    (None, Some(dr)) => {
                        stack[sp] = (right, dr);
                        sp += 1;
                    }
                    (None, None) => {}
                }
            }
        }

        if best_actor != u32::MAX {
            Some(RayHit {
                actor_id: best_actor,
                t: best_t,
            })
        } else {
            None
        }
    }

    /// Zero-alloc 3D sphere overlap query. Appends overlapping actor IDs into `out`.
    pub fn query_sphere(&self, center: Vec3, radius: f32, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() || radius < 0.0 {
            return;
        }
        let r2 = radius * radius;
        let mut stack = [0u32; 128];
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if !node.aabb().overlaps_sphere(center, r2) {
                continue;
            }
            if node.is_leaf() {
                let first = node.left_or_first as usize;
                let end = first + node.count as usize;
                for &aid in &self.leaf_actors[first..end] {
                    if self.actor_aabbs[aid as usize].overlaps_sphere(center, r2) {
                        out.push(aid);
                    }
                }
            } else {
                let left = node.left_or_first;
                stack[sp] = left + 1;
                stack[sp + 1] = left;
                sp += 2;
            }
        }
    }

    /// Zero-alloc 3D AABB overlap query. Appends overlapping actor IDs into `out`.
    pub fn query_aabb(&self, query: Aabb, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [0u32; 128];
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if !node.aabb().overlaps_aabb(query) {
                continue;
            }
            if node.is_leaf() {
                let first = node.left_or_first as usize;
                let end = first + node.count as usize;
                for &aid in &self.leaf_actors[first..end] {
                    if self.actor_aabbs[aid as usize].overlaps_aabb(query) {
                        out.push(aid);
                    }
                }
            } else {
                let left = node.left_or_first;
                stack[sp] = left + 1;
                stack[sp + 1] = left;
                sp += 2;
            }
        }
    }
}

#[inline(always)]
fn axis_component(v: Vec3, axis: usize) -> f32 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// Evaluate binned SAH across all 3 spatial axes (X, Y, Z) with zero 2D bias.
#[inline]
fn find_best_3d_sah_split(
    actor_ids: &[u32],
    fat_aabbs: &[Aabb],
    centroids: &[Vec3],
    c_bounds: Aabb,
) -> (usize, f32, bool) {
    let mut best_cost = f32::INFINITY;
    let mut best_axis = 0usize;
    let mut best_pos = 0.0f32;
    let mut found = false;

    for axis in 0..3usize {
        let c_min = axis_component(c_bounds.min, axis);
        let c_max = axis_component(c_bounds.max, axis);
        let extent = c_max - c_min;
        if extent <= 1e-6 {
            continue;
        }

        let scale = (SAH_BINS as f32) / extent;
        let mut bin_bounds = [Aabb::EMPTY; SAH_BINS];
        let mut bin_counts = [0u32; SAH_BINS];

        for &aid in actor_ids {
            let idx = aid as usize;
            let c = axis_component(centroids[idx], axis);
            let b = (((c - c_min) * scale) as usize).min(SAH_BINS - 1);
            bin_counts[b] += 1;
            bin_bounds[b] = bin_bounds[b].union(fat_aabbs[idx]);
        }

        // Prefix/suffix sweeps over SAH_BINS - 1 split planes
        let mut left_area = [0.0f32; SAH_BINS - 1];
        let mut left_count = [0u32; SAH_BINS - 1];
        let mut l_box = Aabb::EMPTY;
        let mut l_sum = 0u32;
        for i in 0..(SAH_BINS - 1) {
            l_sum += bin_counts[i];
            if bin_counts[i] > 0 {
                l_box = l_box.union(bin_bounds[i]);
            }
            left_count[i] = l_sum;
            left_area[i] = l_box.surface_area();
        }

        let mut r_box = Aabb::EMPTY;
        let mut r_sum = 0u32;
        for i in (0..(SAH_BINS - 1)).rev() {
            r_sum += bin_counts[i + 1];
            if bin_counts[i + 1] > 0 {
                r_box = r_box.union(bin_bounds[i + 1]);
            }
            if left_count[i] == 0 || r_sum == 0 {
                continue;
            }
            let cost = (left_count[i] as f32) * left_area[i] + (r_sum as f32) * r_box.surface_area();
            if cost < best_cost {
                best_cost = cost;
                best_axis = axis;
                best_pos = c_min + ((i + 1) as f32) * (extent / (SAH_BINS as f32));
                found = true;
            }
        }
    }

    (best_axis, best_pos, found)
}

// ---------------------------------------------------------------------------
// Brute-force reference oracles for 100% exact parity verification
// ---------------------------------------------------------------------------

pub fn brute_force_frustum(aabbs: &[Aabb], frustum: &Frustum, out: &mut Vec<u32>) {
    out.clear();
    for (i, &b) in aabbs.iter().enumerate() {
        if frustum.intersects_aabb(b) {
            out.push(i as u32);
        }
    }
}

pub fn brute_force_raycast(aabbs: &[Aabb], ray: &Ray) -> Option<RayHit> {
    let mut best_t = ray.max_t;
    let mut best_actor = u32::MAX;
    for (i, &b) in aabbs.iter().enumerate() {
        if let Some(t) = b.intersect_ray(ray, 0.0, best_t) {
            let aid = i as u32;
            if t < best_t || (t == best_t && aid < best_actor) {
                best_t = t;
                best_actor = aid;
            }
        }
    }
    if best_actor != u32::MAX {
        Some(RayHit {
            actor_id: best_actor,
            t: best_t,
        })
    } else {
        None
    }
}

pub fn brute_force_sphere(aabbs: &[Aabb], center: Vec3, radius: f32, out: &mut Vec<u32>) {
    out.clear();
    let r2 = radius * radius;
    for (i, &b) in aabbs.iter().enumerate() {
        if b.overlaps_sphere(center, r2) {
            out.push(i as u32);
        }
    }
}

pub fn brute_force_aabb(aabbs: &[Aabb], query: Aabb, out: &mut Vec<u32>) {
    out.clear();
    for (i, &b) in aabbs.iter().enumerate() {
        if b.overlaps_aabb(query) {
            out.push(i as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::FastRng;
    use std::time::Instant;

    fn assert_same_set(mut actual: Vec<u32>, mut expected: Vec<u32>, label: &str) {
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{label}: BVH result diverged from brute-force oracle");
    }

    fn verify_all_queries_exact(
        bvh: &SpatialBvh,
        aabbs: &[Aabb],
        frustums: &[Frustum],
        rays: &[Ray],
        spheres: &[(Vec3, f32)],
        boxes: &[Aabb],
        label: &str,
    ) {
        let mut bvh_out = Vec::new();
        let mut ref_out = Vec::new();

        for (i, f) in frustums.iter().enumerate() {
            bvh.query_frustum(f, &mut bvh_out);
            brute_force_frustum(aabbs, f, &mut ref_out);
            assert_same_set(bvh_out.clone(), ref_out.clone(), &format!("{label} frustum[{i}]"));
        }
        for (i, r) in rays.iter().enumerate() {
            let actual = bvh.raycast_closest(r);
            let expected = brute_force_raycast(aabbs, r);
            assert_eq!(actual, expected, "{label} ray[{i}] mismatch");
        }
        for (i, &(c, rad)) in spheres.iter().enumerate() {
            bvh.query_sphere(c, rad, &mut bvh_out);
            brute_force_sphere(aabbs, c, rad, &mut ref_out);
            assert_same_set(bvh_out.clone(), ref_out.clone(), &format!("{label} sphere[{i}]"));
        }
        for (i, &q) in boxes.iter().enumerate() {
            bvh.query_aabb(q, &mut bvh_out);
            brute_force_aabb(aabbs, q, &mut ref_out);
            assert_same_set(bvh_out.clone(), ref_out.clone(), &format!("{label} aabb[{i}]"));
        }
    }

    #[test]
    fn spatial_3d_biomes_island_aberration_caves_deep_ocean_zerog_space() {
        assert_eq!(std::mem::size_of::<BvhNode>(), 32);
        let mut rng = FastRng::new(0x3D_B103);

        // 1) Outdoor Island (wide XY terrain + flying dinos)
        let mut island = Vec::with_capacity(2_000);
        for _ in 0..2_000 {
            let c = Vec3::new(
                rng.range_f32(-50_000.0, 50_000.0),
                rng.range_f32(-50_000.0, 50_000.0),
                rng.range_f32(-200.0, 4_000.0),
            );
            let ext = Vec3::new(
                rng.range_f32(30.0, 250.0),
                rng.range_f32(30.0, 250.0),
                rng.range_f32(30.0, 400.0),
            );
            island.push(Aabb::from_center_extents(c, ext));
        }
        let island_bvh = SpatialBvh::build(&island, 50.0);
        let island_frustums = vec![Frustum::from_camera(
            Vec3::new(0.0, 0.0, 1200.0),
            Vec3::new(1.0, 0.4, -0.1),
            Vec3::new(0.0, 0.0, 1.0),
            70.0f32.to_radians(),
            16.0 / 9.0,
            10.0,
            30_000.0,
        )];
        let island_rays: Vec<Ray> = (0..100)
            .map(|_| {
                Ray::new(
                    Vec3::new(
                        rng.range_f32(-20_000.0, 20_000.0),
                        rng.range_f32(-20_000.0, 20_000.0),
                        3_000.0,
                    ),
                    Vec3::new(
                        rng.range_f32(-1.0, 1.0),
                        rng.range_f32(-1.0, 1.0),
                        rng.range_f32(-1.0, 0.1),
                    )
                    .normalize(),
                    60_000.0,
                )
            })
            .collect();
        let island_spheres = vec![(Vec3::new(0.0, 0.0, 500.0), 5_000.0)];
        let island_boxes = vec![Aabb::from_center_extents(
            Vec3::new(1000.0, -2000.0, 400.0),
            Vec3::new(3000.0, 3000.0, 1500.0),
        )];
        verify_all_queries_exact(
            &island_bvh,
            &island,
            &island_frustums,
            &island_rays,
            &island_spheres,
            &island_boxes,
            "Island",
        );

        // 2) Multi-layer Aberration Caves: 6 vertically stacked cavern decks directly overlapping in (X, Y)
        let mut caves = Vec::with_capacity(2_400);
        for deck in 0..6 {
            let z_deck = -6_000.0 + (deck as f32) * 2_000.0;
            for _ in 0..400 {
                let c = Vec3::new(
                    rng.range_f32(-2_000.0, 2_000.0),
                    rng.range_f32(-2_000.0, 2_000.0),
                    z_deck + rng.range_f32(-150.0, 150.0),
                );
                let ext = Vec3::new(
                    rng.range_f32(25.0, 120.0),
                    rng.range_f32(25.0, 120.0),
                    rng.range_f32(25.0, 100.0),
                );
                caves.push(Aabb::from_center_extents(c, ext));
            }
        }
        let caves_bvh = SpatialBvh::build(&caves, 30.0);
        // Vertical ray straight down through all 6 stacked decks + horizontal deck-only sphere
        let mut cave_rays = vec![
            Ray::new(Vec3::new(0.0, 0.0, 8_000.0), Vec3::new(0.0, 0.0, -1.0), 20_000.0),
            Ray::new(Vec3::new(0.0, 0.0, -8_000.0), Vec3::new(0.0, 0.0, 1.0), 20_000.0),
        ];
        for _ in 0..80 {
            cave_rays.push(Ray::new(
                Vec3::new(rng.range_f32(-1500.0, 1500.0), rng.range_f32(-1500.0, 1500.0), 7000.0),
                Vec3::new(0.0, 0.0, -1.0),
                20_000.0,
            ));
        }
        // Sphere centered strictly on deck 2 (Z = -2000, radius 400) must return ZERO actors from decks 0,1,3,4,5
        let mut deck2_hits = Vec::new();
        caves_bvh.query_sphere(Vec3::new(0.0, 0.0, -2_000.0), 400.0, &mut deck2_hits);
        for &aid in &deck2_hits {
            assert!(
                (800..1200).contains(&aid),
                "Aberration cave 3D isolation failed: actor {aid} from another Z deck leaked into deck 2!"
            );
        }
        let cave_frustums = vec![Frustum::from_camera(
            Vec3::new(0.0, 0.0, -2_000.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            60.0f32.to_radians(),
            16.0 / 9.0,
            10.0,
            3_000.0,
        )];
        verify_all_queries_exact(
            &caves_bvh,
            &caves,
            &cave_frustums,
            &cave_rays,
            &[
                (Vec3::new(0.0, 0.0, -2_000.0), 400.0),
                (Vec3::new(500.0, -500.0, 2_000.0), 700.0),
            ],
            &[Aabb::from_center_extents(
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(1800.0, 1800.0, 350.0),
            )],
            "AberrationCaves",
        );

        // 3) Deep Ocean Z-Column: narrow XY trench (300x300) spanning 25,000 units deep in Z
        let mut ocean = Vec::with_capacity(1_500);
        for _ in 0..1_500 {
            let c = Vec3::new(
                rng.range_f32(-150.0, 150.0),
                rng.range_f32(-150.0, 150.0),
                rng.range_f32(-25_000.0, 0.0),
            );
            let ext = Vec3::new(
                rng.range_f32(10.0, 60.0),
                rng.range_f32(10.0, 60.0),
                rng.range_f32(10.0, 80.0),
            );
            ocean.push(Aabb::from_center_extents(c, ext));
        }
        let ocean_bvh = SpatialBvh::build(&ocean, 20.0);
        // Camera looking straight down the Z-column
        let ocean_frustums = vec![Frustum::from_camera(
            Vec3::new(0.0, 0.0, 500.0),
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(0.0, 1.0, 0.0),
            50.0f32.to_radians(),
            1.0,
            10.0,
            12_000.0,
        )];
        let ocean_rays: Vec<Ray> = (0..60)
            .map(|_| {
                Ray::new(
                    Vec3::new(rng.range_f32(-140.0, 140.0), rng.range_f32(-140.0, 140.0), 200.0),
                    Vec3::new(0.0, 0.0, -1.0),
                    30_000.0,
                )
            })
            .collect();
        verify_all_queries_exact(
            &ocean_bvh,
            &ocean,
            &ocean_frustums,
            &ocean_rays,
            &[(Vec3::new(0.0, 0.0, -12_500.0), 1_500.0)],
            &[Aabb::from_center_extents(
                Vec3::new(0.0, 0.0, -18_000.0),
                Vec3::new(200.0, 200.0, 2_000.0),
            )],
            "DeepOceanZColumn",
        );

        // 4) Zero-G Space Asteroids: full 3D spherical distribution + arbitrary pitched/rolled frustums
        let mut space = Vec::with_capacity(2_500);
        for _ in 0..2_500 {
            let dir = Vec3::new(
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
            )
            .normalize();
            let dist = rng.range_f32(200.0, 30_000.0);
            let c = dir.scale(dist);
            let ext = Vec3::new(
                rng.range_f32(50.0, 500.0),
                rng.range_f32(50.0, 500.0),
                rng.range_f32(50.0, 500.0),
            );
            space.push(Aabb::from_center_extents(c, ext));
        }
        let mut space_bvh = SpatialBvh::build(&space, 100.0);
        let space_frustums = vec![
            // Straight UP (+Z) Zero-G view
            Frustum::from_camera(
                Vec3::ZERO,
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(1.0, 0.0, 0.0),
                80.0f32.to_radians(),
                16.0 / 9.0,
                50.0,
                25_000.0,
            ),
            // Diagonal rolled 3D view
            Frustum::from_camera(
                Vec3::new(-5000.0, 3000.0, -4000.0),
                Vec3::new(0.6, -0.5, 0.62).normalize(),
                Vec3::new(-0.3, 0.8, 0.5).normalize(),
                75.0f32.to_radians(),
                16.0 / 9.0,
                50.0,
                35_000.0,
            ),
        ];
        let space_rays: Vec<Ray> = (0..100)
            .map(|_| {
                let d = Vec3::new(
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                )
                .normalize();
                Ray::new(Vec3::ZERO, d, 40_000.0)
            })
            .collect();
        let space_spheres = vec![(Vec3::new(4000.0, -4000.0, 4000.0), 6000.0)];
        let space_boxes = vec![Aabb::from_center_extents(Vec3::ZERO, Vec3::new(8000.0, 8000.0, 8000.0))];
        verify_all_queries_exact(
            &space_bvh,
            &space,
            &space_frustums,
            &space_rays,
            &space_spheres,
            &space_boxes,
            "ZeroGSpace",
        );

        // Now incrementally move 600 asteroids (including massive 3D teleports) and re-prove 100% exact parity!
        let mut moves = Vec::with_capacity(600);
        for i in 0..600u32 {
            let new_c = Vec3::new(
                rng.range_f32(-30_000.0, 30_000.0),
                rng.range_f32(-30_000.0, 30_000.0),
                rng.range_f32(-30_000.0, 30_000.0),
            );
            let ext = Vec3::new(
                rng.range_f32(50.0, 450.0),
                rng.range_f32(50.0, 450.0),
                rng.range_f32(50.0, 450.0),
            );
            let b = Aabb::from_center_extents(new_c, ext);
            space[i as usize] = b;
            moves.push((i, b));
        }
        let ustats = space_bvh.batch_update_actors(&moves);
        assert_eq!(ustats.total_updates, 600);
        verify_all_queries_exact(
            &space_bvh,
            &space,
            &space_frustums,
            &space_rays,
            &space_spheres,
            &space_boxes,
            "ZeroGSpacePostMove",
        );
    }

    #[test]
    fn spatial_bench_100k_actors_and_exact_parity() {
        const N: usize = 100_000;
        let mut rng = FastRng::new(0x100_000_3D);
        let mut aabbs = Vec::with_capacity(N);
        // Mixed 3D world: 70% island terrain/foliage, 15% multi-layer caves, 15% sky/ocean/space Z spread
        for i in 0..N {
            let (x, y, z) = if i < 70_000 {
                (
                    rng.range_f32(-100_000.0, 100_000.0),
                    rng.range_f32(-100_000.0, 100_000.0),
                    rng.range_f32(-500.0, 4_000.0),
                )
            } else if i < 85_000 {
                let deck = (i % 5) as f32;
                (
                    rng.range_f32(-20_000.0, 20_000.0),
                    rng.range_f32(-20_000.0, 20_000.0),
                    -12_000.0 + deck * 2_000.0 + rng.range_f32(-150.0, 150.0),
                )
            } else {
                (
                    rng.range_f32(-60_000.0, 60_000.0),
                    rng.range_f32(-60_000.0, 60_000.0),
                    rng.range_f32(-20_000.0, 25_000.0),
                )
            };
            let ext = Vec3::new(
                rng.range_f32(25.0, 220.0),
                rng.range_f32(25.0, 220.0),
                rng.range_f32(25.0, 320.0),
            );
            aabbs.push(Aabb::from_center_extents(Vec3::new(x, y, z), ext));
        }

        let t_build = Instant::now();
        let mut bvh = SpatialBvh::build(&aabbs, 120.0);
        let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

        let frustum = Frustum::from_camera(
            Vec3::new(0.0, 0.0, 1_500.0),
            Vec3::new(0.85, 0.52, -0.08).normalize(),
            Vec3::new(0.0, 0.0, 1.0),
            75.0f32.to_radians(),
            16.0 / 9.0,
            20.0,
            45_000.0,
        );

        let rays: Vec<Ray> = (0..1_000)
            .map(|_| {
                let o = Vec3::new(
                    rng.range_f32(-60_000.0, 60_000.0),
                    rng.range_f32(-60_000.0, 60_000.0),
                    rng.range_f32(-5_000.0, 5_000.0),
                );
                let d = Vec3::new(
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                    rng.range_f32(-1.0, 1.0),
                )
                .normalize();
                Ray::new(o, d, 50_000.0)
            })
            .collect();

        let spheres: Vec<(Vec3, f32)> = (0..1_000)
            .map(|_| {
                let c = Vec3::new(
                    rng.range_f32(-80_000.0, 80_000.0),
                    rng.range_f32(-80_000.0, 80_000.0),
                    rng.range_f32(-10_000.0, 5_000.0),
                );
                (c, rng.range_f32(300.0, 1_200.0))
            })
            .collect();

        // 1) Frustum cull exact parity + timing
        let mut bvh_vis = Vec::with_capacity(32_768);
        let mut ref_vis = Vec::with_capacity(32_768);
        bvh.query_frustum(&frustum, &mut bvh_vis);
        brute_force_frustum(&aabbs, &frustum, &mut ref_vis);
        assert_same_set(bvh_vis.clone(), ref_vis.clone(), "100k frustum");

        let frustum_iters = 50;
        let t_f = Instant::now();
        for _ in 0..frustum_iters {
            bvh.query_frustum(&frustum, &mut bvh_vis);
        }
        let frustum_ms = t_f.elapsed().as_secs_f64() * 1000.0 / frustum_iters as f64;

        // 2) 1,000 raycasts exact parity + timing
        let mut ray_hits = 0usize;
        let t_r = Instant::now();
        let mut bvh_hits = Vec::with_capacity(1_000);
        for r in &rays {
            let h = bvh.raycast_closest(r);
            if h.is_some() {
                ray_hits += 1;
            }
            bvh_hits.push(h);
        }
        let ray_ms = t_r.elapsed().as_secs_f64() * 1000.0;
        for (i, r) in rays.iter().enumerate() {
            assert_eq!(bvh_hits[i], brute_force_raycast(&aabbs, r), "100k ray[{i}] parity");
        }

        // 3) 1,000 proximity sphere overlaps exact parity + timing
        let mut ov_out = Vec::with_capacity(256);
        let mut total_overlaps = 0usize;
        let t_s = Instant::now();
        for &(c, rad) in &spheres {
            bvh.query_sphere(c, rad, &mut ov_out);
            total_overlaps += ov_out.len();
        }
        let sphere_ms = t_s.elapsed().as_secs_f64() * 1000.0;
        // Verify exact parity on a 100-query slice (10M checks) + edge cases
        let mut ref_ov = Vec::new();
        for (i, &(c, rad)) in spheres.iter().take(100).enumerate() {
            bvh.query_sphere(c, rad, &mut ov_out);
            brute_force_sphere(&aabbs, c, rad, &mut ref_ov);
            assert_same_set(ov_out.clone(), ref_ov.clone(), &format!("100k sphere[{i}]"));
        }

        // 4) 2,000 moving dino incremental updates (realistic delta + occasional big moves) + post-move exact parity
        let mut dino_moves = Vec::with_capacity(2_000);
        for d in 0..2_000u32 {
            let cur = aabbs[d as usize];
            // 70% moderate dino stride (~180 units escaping 120 fat margin), 30% small idle move absorbed by fat AABB
            let delta = if d % 10 < 7 {
                Vec3::new(
                    rng.range_f32(-220.0, 220.0),
                    rng.range_f32(-220.0, 220.0),
                    rng.range_f32(-80.0, 80.0),
                )
            } else {
                Vec3::new(
                    rng.range_f32(-40.0, 40.0),
                    rng.range_f32(-40.0, 40.0),
                    rng.range_f32(-20.0, 20.0),
                )
            };
            let moved = Aabb::new(cur.min.add(delta), cur.max.add(delta));
            aabbs[d as usize] = moved;
            dino_moves.push((d, moved));
        }

        let t_u = Instant::now();
        let ustats = bvh.batch_update_actors(&dino_moves);
        let update_ms = t_u.elapsed().as_secs_f64() * 1000.0;

        // Post-update exact parity check against brute-force
        bvh.query_frustum(&frustum, &mut bvh_vis);
        brute_force_frustum(&aabbs, &frustum, &mut ref_vis);
        assert_same_set(bvh_vis.clone(), ref_vis.clone(), "100k post-move frustum");
        for (i, r) in rays.iter().take(100).enumerate() {
            assert_eq!(
                bvh.raycast_closest(r),
                brute_force_raycast(&aabbs, r),
                "100k post-move ray[{i}]"
            );
        }

        eprintln!(
            "[BENCH spatial] 100k actors: build={:.2} ms | frustum_cull={:.3} ms ({} vis, {:.1} ns/actor) | 1k_rays={:.3} ms ({} hits, {:.0} ns/ray) | 1k_overlaps={:.3} ms ({} ov, {:.0} ns/q) | 2k_moves={:.3} ms ({} absorbed, {} refit, {:.0} ns/move)",
            build_ms,
            frustum_ms,
            bvh_vis.len(),
            frustum_ms * 1e6 / N as f64,
            ray_ms,
            ray_hits,
            ray_ms * 1e6 / 1_000.0,
            sphere_ms,
            total_overlaps,
            sphere_ms * 1e6 / 1_000.0,
            update_ms,
            ustats.absorbed_by_fat_aabb,
            ustats.refitted_leaves,
            update_ms * 1e6 / 2_000.0,
        );
    }
}
