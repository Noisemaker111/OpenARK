//! Compact 32-byte-per-node binned SAH BVH used both for the world static scene (`<=64 B/body`
//! total including 48-byte `StaticBody`) and for shared read-only `TriangleMesh` midphases.
//!
//! Primitives are reordered in-place to leaf order during build so there is zero indirection table
//! overhead and leaf loops stream sequentially through L1 cache.

use crate::math::{Aabb, Vec3, ray_inv_dir};

/// Compact 32-byte BVH node (2 nodes per 64-byte cache line).
///
/// When `count == 0`, this is an internal node whose left child is at `left_or_first` and right
/// child is at `left_or_first + 1`. When `count > 0`, this is a leaf covering
/// `primitives[left_or_first .. left_or_first + count]`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct BvhNode {
    pub min: [f32; 3],
    pub left_or_first: u32,
    pub max: [f32; 3],
    pub count: u32,
}

const _: () = assert!(size_of::<BvhNode>() == 32);

impl BvhNode {
    #[inline]
    pub fn aabb(&self) -> Aabb {
        Aabb::new(Vec3::from_array(self.min), Vec3::from_array(self.max))
    }

    #[inline]
    pub const fn is_leaf(&self) -> bool {
        self.count > 0
    }
}

/// Flat binary SAH BVH.
#[derive(Clone, Debug, Default)]
pub struct Bvh {
    pub nodes: Vec<BvhNode>,
}

const NUM_BINS: usize = 12;

#[derive(Clone, Copy)]
struct Bin {
    bounds: Aabb,
    count: u32,
}

impl Default for Bin {
    fn default() -> Self {
        Self { bounds: Aabb::EMPTY, count: 0 }
    }
}

impl Bvh {
    /// Builds a binned-SAH BVH over `items` (given each item's AABB), reordering `items` in-place
    /// into leaf order so no extra index indirection array is needed.
    pub fn build<T>(items: &mut [T], mut bounds: Vec<Aabb>, max_leaf_size: usize) -> Self {
        assert_eq!(items.len(), bounds.len());
        let n = items.len();
        if n == 0 {
            return Self { nodes: Vec::new() };
        }
        let max_leaf = max_leaf_size.max(1);
        let centroids: Vec<Vec3> = bounds.iter().map(|b| b.center()).collect();
        let mut centroids = centroids;

        let est_nodes = ((2 * n) / max_leaf.max(2)).max(4);
        let mut nodes = Vec::with_capacity(est_nodes);
        nodes.push(BvhNode { min: [0.0; 3], left_or_first: 0, max: [0.0; 3], count: n as u32 });

        // Iterative stack: (node_idx, start, count)
        let mut stack: Vec<(usize, usize, usize)> = Vec::with_capacity(64);
        stack.push((0, 0, n));

        while let Some((node_idx, start, count)) = stack.pop() {
            let mut node_aabb = Aabb::EMPTY;
            let mut cent_aabb = Aabb::EMPTY;
            for i in start..start + count {
                node_aabb.grow_aabb(bounds[i]);
                cent_aabb.grow_point(centroids[i]);
            }
            nodes[node_idx].min = node_aabb.min.to_array();
            nodes[node_idx].max = node_aabb.max.to_array();

            if count <= max_leaf {
                nodes[node_idx].left_or_first = start as u32;
                nodes[node_idx].count = count as u32;
                continue;
            }

            let parent_area = node_aabb.surface_area();
            let leaf_cost = count as f32;
            let mut best_cost = f32::INFINITY;
            let mut best_axis = 0usize;
            let mut best_split_pos = 0.0f32;

            let cent_ext = cent_aabb.max - cent_aabb.min;
            for axis in 0..3 {
                let extent = cent_ext.axis(axis);
                if extent < 1e-6 {
                    continue;
                }
                let mut bins = [Bin::default(); NUM_BINS];
                let scale = NUM_BINS as f32 / extent;
                let cmin = cent_aabb.min.axis(axis);
                for i in start..start + count {
                    let b = (((centroids[i].axis(axis) - cmin) * scale) as usize).min(NUM_BINS - 1);
                    bins[b].count += 1;
                    bins[b].bounds.grow_aabb(bounds[i]);
                }

                let mut left_area = [0.0f32; NUM_BINS - 1];
                let mut left_count = [0u32; NUM_BINS - 1];
                let mut acc_box = Aabb::EMPTY;
                let mut acc_cnt = 0u32;
                for i in 0..NUM_BINS - 1 {
                    acc_cnt += bins[i].count;
                    acc_box.grow_aabb(bins[i].bounds);
                    left_count[i] = acc_cnt;
                    left_area[i] = acc_box.surface_area();
                }

                let mut right_box = Aabb::EMPTY;
                let mut right_cnt = 0u32;
                for i in (0..NUM_BINS - 1).rev() {
                    right_cnt += bins[i + 1].count;
                    right_box.grow_aabb(bins[i + 1].bounds);
                    if left_count[i] == 0 || right_cnt == 0 {
                        continue;
                    }
                    let cost = 0.5
                        + (left_area[i] * left_count[i] as f32
                            + right_box.surface_area() * right_cnt as f32)
                            / parent_area.max(1e-12);
                    if cost < best_cost {
                        best_cost = cost;
                        best_axis = axis;
                        best_split_pos = cmin + (i + 1) as f32 * (extent / NUM_BINS as f32);
                    }
                }
            }

            // If SAH split isn't worthwhile AND count <= 2 * max_leaf, keep leaf; otherwise fall back to median.
            let mid = if best_cost < leaf_cost || count > max_leaf * 2 {
                let mut mid = if best_cost.is_finite() {
                    partition_range(items, &mut bounds, &mut centroids, start, count, best_axis, best_split_pos)
                } else {
                    start
                };
                if mid == start || mid == start + count {
                    // Fallback: split in half along longest centroid axis.
                    let axis = if cent_ext.x >= cent_ext.y && cent_ext.x >= cent_ext.z {
                        0
                    } else if cent_ext.y >= cent_ext.z {
                        1
                    } else {
                        2
                    };
                    let half = start + count / 2;
                    let mut idx: Vec<usize> = (start..start + count).collect();
                    idx.select_nth_unstable_by(count / 2, |&a, &b| {
                        centroids[a].axis(axis).total_cmp(&centroids[b].axis(axis))
                    });
                    // Apply permutation in place via temporary pivot on centroid value, or fallback mid.
                    let pivot = centroids[idx[count / 2]].axis(axis);
                    mid = partition_range(items, &mut bounds, &mut centroids, start, count, axis, pivot);
                    if mid == start || mid == start + count {
                        mid = half;
                    }
                }
                mid
            } else {
                nodes[node_idx].left_or_first = start as u32;
                nodes[node_idx].count = count as u32;
                continue;
            };

            let left_idx = nodes.len();
            nodes.push(BvhNode { min: [0.0; 3], left_or_first: 0, max: [0.0; 3], count: 0 });
            nodes.push(BvhNode { min: [0.0; 3], left_or_first: 0, max: [0.0; 3], count: 0 });
            nodes[node_idx].left_or_first = left_idx as u32;
            nodes[node_idx].count = 0;

            let left_cnt = mid - start;
            let right_cnt = start + count - mid;
            // Push larger child first so stack depth stays O(log N).
            if left_cnt > right_cnt {
                stack.push((left_idx, start, left_cnt));
                stack.push((left_idx + 1, mid, right_cnt));
            } else {
                stack.push((left_idx + 1, mid, right_cnt));
                stack.push((left_idx, start, left_cnt));
            }
        }

        nodes.shrink_to_fit();
        Self { nodes }
    }

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.nodes.len() * size_of::<BvhNode>()
    }

    #[inline]
    pub fn root_bounds(&self) -> Aabb {
        self.nodes.first().map(|n| n.aabb()).unwrap_or(Aabb::EMPTY)
    }

    /// Front-to-back ordered ray traversal (`origin + t * dir`, `t in [0, t_max]`).
    /// The callback receives `(first_prim, count, &mut current_t_max)` and may tighten `t_max`
    /// whenever a closer blocking hit is found (crucial for sub-microsecond single-hit traces!).
    #[inline]
    pub fn traverse_ray(&self, origin: Vec3, dir: Vec3, mut t_max: f32, mut visit_leaf: impl FnMut(usize, usize, &mut f32)) {
        if self.nodes.is_empty() {
            return;
        }
        let inv_dir = ray_inv_dir(dir);
        if self.nodes[0].aabb().intersect_ray(origin, inv_dir, t_max).is_none() {
            return;
        }

        let mut stack = [(0u32, 0.0f32); 64];
        let mut sp = 0usize;
        let mut cur = 0u32;

        loop {
            let node = &self.nodes[cur as usize];
            if node.is_leaf() {
                visit_leaf(node.left_or_first as usize, node.count as usize, &mut t_max);
                loop {
                    if sp == 0 {
                        return;
                    }
                    sp -= 1;
                    let (next_idx, next_t) = stack[sp];
                    if next_t <= t_max {
                        cur = next_idx;
                        break;
                    }
                }
            } else {
                let left = node.left_or_first;
                let right = left + 1;
                let tl = self.nodes[left as usize].aabb().intersect_ray(origin, inv_dir, t_max);
                let tr = self.nodes[right as usize].aabb().intersect_ray(origin, inv_dir, t_max);
                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        let (near, far, dfar) = if dl <= dr {
                            (left, right, dr)
                        } else {
                            (right, left, dl)
                        };
                        if sp < stack.len() {
                            stack[sp] = (far, dfar);
                            sp += 1;
                        }
                        cur = near;
                    }
                    (Some(_), None) => cur = left,
                    (None, Some(_)) => cur = right,
                    (None, None) => loop {
                        if sp == 0 {
                            return;
                        }
                        sp -= 1;
                        let (next_idx, next_t) = stack[sp];
                        if next_t <= t_max {
                            cur = next_idx;
                            break;
                        }
                    },
                }
            }
        }
    }

    /// Front-to-back expanded-AABB sweep traversal: expands every node AABB by `half_extents`
    /// and raycasts the center segment `origin + t * dir`, `t in [0, t_max]`.
    #[inline]
    pub fn traverse_swept_aabb(
        &self,
        origin: Vec3,
        dir: Vec3,
        half_extents: Vec3,
        mut t_max: f32,
        mut visit_leaf: impl FnMut(usize, usize, &mut f32),
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let inv_dir = ray_inv_dir(dir);
        if self.nodes[0].aabb().expand_vec(half_extents).intersect_ray(origin, inv_dir, t_max).is_none() {
            return;
        }

        let mut stack = [(0u32, 0.0f32); 64];
        let mut sp = 0usize;
        let mut cur = 0u32;

        loop {
            let node = &self.nodes[cur as usize];
            if node.is_leaf() {
                visit_leaf(node.left_or_first as usize, node.count as usize, &mut t_max);
                loop {
                    if sp == 0 {
                        return;
                    }
                    sp -= 1;
                    let (next_idx, next_t) = stack[sp];
                    if next_t <= t_max {
                        cur = next_idx;
                        break;
                    }
                }
            } else {
                let left = node.left_or_first;
                let right = left + 1;
                let tl = self.nodes[left as usize]
                    .aabb()
                    .expand_vec(half_extents)
                    .intersect_ray(origin, inv_dir, t_max);
                let tr = self.nodes[right as usize]
                    .aabb()
                    .expand_vec(half_extents)
                    .intersect_ray(origin, inv_dir, t_max);
                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        let (near, far, dfar) = if dl <= dr {
                            (left, right, dr)
                        } else {
                            (right, left, dl)
                        };
                        if sp < stack.len() {
                            stack[sp] = (far, dfar);
                            sp += 1;
                        }
                        cur = near;
                    }
                    (Some(_), None) => cur = left,
                    (None, Some(_)) => cur = right,
                    (None, None) => loop {
                        if sp == 0 {
                            return;
                        }
                        sp -= 1;
                        let (next_idx, next_t) = stack[sp];
                        if next_t <= t_max {
                            cur = next_idx;
                            break;
                        }
                    },
                }
            }
        }
    }

    /// Visits every leaf whose AABB overlaps `query_aabb`.
    #[inline]
    pub fn traverse_aabb(&self, query_aabb: Aabb, mut visit_leaf: impl FnMut(usize, usize)) {
        if self.nodes.is_empty() || !self.nodes[0].aabb().overlaps(query_aabb) {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        stack[0] = 0;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.is_leaf() {
                visit_leaf(node.left_or_first as usize, node.count as usize);
            } else {
                let left = node.left_or_first;
                let right = left + 1;
                if self.nodes[right as usize].aabb().overlaps(query_aabb) && sp < stack.len() {
                    stack[sp] = right;
                    sp += 1;
                }
                if self.nodes[left as usize].aabb().overlaps(query_aabb) && sp < stack.len() {
                    stack[sp] = left;
                    sp += 1;
                }
            }
        }
    }
}

fn partition_range<T>(
    items: &mut [T],
    bounds: &mut [Aabb],
    centroids: &mut [Vec3],
    start: usize,
    count: usize,
    axis: usize,
    split: f32,
) -> usize {
    let mut i = start;
    let mut j = start + count;
    while i < j {
        if centroids[i].axis(axis) < split {
            i += 1;
        } else {
            j -= 1;
            items.swap(i, j);
            bounds.swap(i, j);
            centroids.swap(i, j);
        }
    }
    i
}
