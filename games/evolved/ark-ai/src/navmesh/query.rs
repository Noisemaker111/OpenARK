//! Detour navigation mesh queries: BVTree nearest-polygon lookup, A* polygon corridor search,
//! funnel string-pulling (`find_path` / `find_straight_path`), area-weighted random point
//! sampling (`find_random_point_around_circle`), and 2D polygon raycasting (`navmesh_raycast`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::math::{
    DetRng, Vec3, dt_closest_height_point_triangle, dt_closest_pt_point_triangle,
    dt_distance_pt_poly_edges_sq, dt_intersect_segment_poly_2d, dt_tri_area_2d, dt_vdist,
    dt_vdist_2d, dt_vdist_sq, dt_vequal_2d, dt_vlerp,
};

use super::format::{
    DT_MAX_AREAS, DT_NULL_LINK, DT_POLYTYPE_GROUND, DT_POLYTYPE_OFFMESH_POINT,
    DT_VERTS_PER_POLYGON, DtPoly, NavMesh, NavTile, PolyRef,
};

/// Polygon filter controlling traversable flags, per-area cost multipliers, fixed area-entering
/// costs, and A* heuristic scale (`dtQueryFilter` in `dtNavMeshQuery::findPath` @ `0x14213c350`).
#[derive(Clone, Debug)]
pub struct QueryFilter {
    pub include_flags: u16,
    pub exclude_flags: u16,
    pub area_cost: [f32; DT_MAX_AREAS],
    /// Fixed entering cost paid once when transitioning into an area different from the current
    /// polygon's area (`dtQueryFilterData::m_areaFixedCost`). Values `>= f32::MAX` block entry.
    pub area_fixed_cost: [f32; DT_MAX_AREAS],
    /// A* heuristic multiplier (`dtQueryFilterData::heuristicScale`, UE4 default `0.999`).
    pub heuristic_scale: f32,
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self {
            include_flags: 0xFFFF,
            exclude_flags: 0,
            area_cost: [1.0; DT_MAX_AREAS],
            area_fixed_cost: [0.0; DT_MAX_AREAS],
            heuristic_scale: 0.999,
        }
    }
}

impl QueryFilter {
    /// Matches `dtQueryFilter::passInlineFilter` (`0x14213c350` / `0x14213edb0`): requires flag
    /// overlap, zero excluded flags, and finite (`< f32::MAX`) area traversal + fixed costs.
    #[inline]
    pub fn pass_filter(&self, poly: &DtPoly) -> bool {
        if (poly.flags & self.include_flags) == 0 || (poly.flags & self.exclude_flags) != 0 {
            return false;
        }
        let area = (poly.area() as usize) % DT_MAX_AREAS;
        self.area_cost[area] < f32::MAX && self.area_fixed_cost[area] < f32::MAX
    }

    #[inline]
    pub fn get_cost(&self, pa: [f32; 3], pb: [f32; 3], area: u8) -> f32 {
        let mult = self.area_cost[(area as usize) % DT_MAX_AREAS];
        dt_vdist(pa, pb) * mult
    }

    /// Returns `m_areaFixedCost[next_area]` iff transitioning between two distinct areas
    /// (`dtNavMeshQuery::findPath` @ `0x14213c350`).
    #[inline]
    pub fn get_area_entering_cost(&self, cur_area: u8, next_area: u8) -> f32 {
        if (cur_area & 0x3F) == (next_area & 0x3F) {
            0.0
        } else {
            self.area_fixed_cost[(next_area as usize) % DT_MAX_AREAS]
        }
    }
}

/// Point projected onto the navigation mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavPoint {
    pub poly_ref: PolyRef,
    /// Point in UE4 world space (`X, Y, Z`).
    pub pos: Vec3,
    /// Same point in Recast space (`rx, ry, rz`).
    pub recast_pos: [f32; 3],
}

/// Waypoint classification emitted by the funnel string-puller (`dtStraightPathFlags`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StraightPathFlag {
    Start,
    Waypoint,
    OffMeshConnection,
    End,
}

/// One waypoint along a funnel-pulled straight path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StraightPathPoint {
    pub pos: Vec3,
    pub recast_pos: [f32; 3],
    pub poly_ref: PolyRef,
    pub flag: StraightPathFlag,
}

/// Full result of [`NavQuery::find_path`].
#[derive(Clone, Debug, PartialEq)]
pub struct NavPathResult {
    pub corridor: Vec<PolyRef>,
    pub waypoints: Vec<StraightPathPoint>,
    pub partial: bool,
    pub total_cost: f32,
}

/// Result of [`NavQuery::navmesh_raycast`].
#[derive(Clone, Debug, PartialEq)]
pub struct RaycastHit {
    /// Parametric hit time along `start -> end` in `[0.0, 1.0]`. `>= 1.0` means unobstructed.
    pub t: f32,
    /// Hit point in UE4 world space (equals `end` when unobstructed).
    pub hit_pos: Vec3,
    /// Outward wall normal in UE4 world space (`Vec3::ZERO` when unobstructed).
    pub hit_normal: Vec3,
    /// Polygon corridor traversed by the ray.
    pub path: Vec<PolyRef>,
}

/// Stateless query handle borrowing a [`NavMesh`].
pub struct NavQuery<'a> {
    mesh: &'a NavMesh,
}

impl<'a> NavQuery<'a> {
    pub const fn new(mesh: &'a NavMesh) -> Self {
        Self { mesh }
    }

    /// Finds the nearest walkable polygon to UE4 point `center` within `half_extents`.
    pub fn find_nearest_poly(
        &self,
        center: Vec3,
        half_extents: Vec3,
        filter: &QueryFilter,
    ) -> Option<NavPoint> {
        let rc_center = center.to_recast();
        let rc_ext = half_extents.extents_to_recast();
        let (poly_ref, recast_pos) = self.find_nearest_poly_recast(rc_center, rc_ext, filter)?;
        Some(NavPoint {
            poly_ref,
            pos: Vec3::from_recast(recast_pos),
            recast_pos,
        })
    }

    /// Finds the nearest walkable polygon in Recast coordinates using BVTree acceleration.
    pub fn find_nearest_poly_recast(
        &self,
        center: [f32; 3],
        half_extents: [f32; 3],
        filter: &QueryFilter,
    ) -> Option<(PolyRef, [f32; 3])> {
        let bmin = [
            center[0] - half_extents[0],
            center[1] - half_extents[1],
            center[2] - half_extents[2],
        ];
        let bmax = [
            center[0] + half_extents[0],
            center[1] + half_extents[1],
            center[2] + half_extents[2],
        ];

        let mut best_ref = PolyRef::INVALID;
        let mut best_dist_sq = f32::INFINITY;
        let mut best_pt = center;

        let mut candidates = Vec::with_capacity(32);
        self.query_polygons_recast(bmin, bmax, filter, &mut candidates);

        for poly_ref in candidates {
            if let Some((closest, _over)) = self.closest_point_on_poly_recast(poly_ref, center) {
                let d2 = dt_vdist_sq(center, closest);
                // Matches `dtNavMeshQuery::findNearestPoly` (@ 0x14213b650): reject polygons whose
                // closest vertical distance exceeds `half_extents[1]` (Recast Y = UE Z).
                if d2 < best_dist_sq && (center[1] - closest[1]).abs() < half_extents[1] {
                    best_dist_sq = d2;
                    best_ref = poly_ref;
                    best_pt = closest;
                }
            }
        }

        if best_ref.is_valid() {
            Some((best_ref, best_pt))
        } else {
            None
        }
    }

    /// Collects all polygons intersecting Recast AABB `[bmin, bmax]`, using each tile's quantized
    /// `DtBVNode` tree when present.
    pub fn query_polygons_recast(
        &self,
        bmin: [f32; 3],
        bmax: [f32; 3],
        filter: &QueryFilter,
        out: &mut Vec<PolyRef>,
    ) {
        let (min_x, min_y) = self.mesh.calc_tile_loc(bmin);
        let (max_x, max_y) = self.mesh.calc_tile_loc(bmax);

        if self.mesh.params.tile_width > 0.0 && self.mesh.params.tile_height > 0.0 {
            for ty in min_y..=max_y {
                for tx in min_x..=max_x {
                    if let Some(indices) = self.mesh.tile_grid.get(&(tx, ty)) {
                        for &tile_idx in indices {
                            self.query_tile_polys(tile_idx, bmin, bmax, filter, out);
                        }
                    }
                }
            }
        } else {
            for tile_idx in 0..self.mesh.tiles.len() {
                self.query_tile_polys(tile_idx, bmin, bmax, filter, out);
            }
        }
    }

    fn query_tile_polys(
        &self,
        tile_idx: usize,
        bmin: [f32; 3],
        bmax: [f32; 3],
        filter: &QueryFilter,
        out: &mut Vec<PolyRef>,
    ) {
        let tile = &self.mesh.tiles[tile_idx];
        let hdr = &tile.header;
        if bmax[0] < hdr.bmin[0]
            || bmin[0] > hdr.bmax[0]
            || bmax[1] < hdr.bmin[1]
            || bmin[1] > hdr.bmax[1]
            || bmax[2] < hdr.bmin[2]
            || bmin[2] > hdr.bmax[2]
        {
            return;
        }

        if !tile.bv_nodes.is_empty() && hdr.bv_quant_factor > 0.0 {
            let quant = |v: f32, lo: f32, hi: f32| -> u16 {
                let c = v.clamp(lo, hi);
                ((c - lo) * hdr.bv_quant_factor).clamp(0.0, 65535.0) as u16
            };
            let qmin = [
                quant(bmin[0], hdr.bmin[0], hdr.bmax[0]),
                quant(bmin[1], hdr.bmin[1], hdr.bmax[1]),
                quant(bmin[2], hdr.bmin[2], hdr.bmax[2]),
            ];
            let qmax = [
                quant(bmax[0], hdr.bmin[0], hdr.bmax[0]),
                quant(bmax[1], hdr.bmin[1], hdr.bmax[1]),
                quant(bmax[2], hdr.bmin[2], hdr.bmax[2]),
            ];

            let mut i = 0usize;
            let end = tile.bv_nodes.len();
            while i < end {
                let node = &tile.bv_nodes[i];
                let overlap = qmin[0] <= node.bmax[0]
                    && qmax[0] >= node.bmin[0]
                    && qmin[1] <= node.bmax[1]
                    && qmax[1] >= node.bmin[1]
                    && qmin[2] <= node.bmax[2]
                    && qmax[2] >= node.bmin[2];
                let is_leaf = node.i >= 0;
                if is_leaf && overlap {
                    let pi = node.i as usize;
                    if let Some(poly) = tile.polys.get(pi)
                        && poly.poly_type() == DT_POLYTYPE_GROUND
                        && filter.pass_filter(poly)
                    {
                        out.push(PolyRef::new(tile_idx as u32, pi as u32));
                    }
                }
                if overlap || is_leaf {
                    i += 1;
                } else {
                    let escape = (-node.i).max(1) as usize;
                    i += escape;
                }
            }
        } else {
            for (pi, poly) in tile.polys.iter().enumerate() {
                if poly.poly_type() != DT_POLYTYPE_GROUND || !filter.pass_filter(poly) {
                    continue;
                }
                let nv = poly.vert_count as usize;
                let mut mn = [f32::INFINITY; 3];
                let mut mx = [f32::NEG_INFINITY; 3];
                for k in 0..nv {
                    let v = tile.verts[poly.verts[k] as usize];
                    for a in 0..3 {
                        mn[a] = mn[a].min(v[a]);
                        mx[a] = mx[a].max(v[a]);
                    }
                }
                if bmin[0] <= mx[0]
                    && bmax[0] >= mn[0]
                    && bmin[1] <= mx[1]
                    && bmax[1] >= mn[1]
                    && bmin[2] <= mx[2]
                    && bmax[2] >= mn[2]
                {
                    out.push(PolyRef::new(tile_idx as u32, pi as u32));
                }
            }
        }
    }

    /// Computes the closest point on `poly_ref` to Recast point `pos`, returning `(closest, pos_over_poly)`.
    pub fn closest_point_on_poly_recast(
        &self,
        poly_ref: PolyRef,
        pos: [f32; 3],
    ) -> Option<([f32; 3], bool)> {
        let (tile, poly) = self.mesh.get_tile_and_poly(poly_ref)?;
        let nv = poly.vert_count as usize;
        if nv < 3 {
            let v0 = tile.verts.get(poly.verts[0] as usize).copied()?;
            return Some((v0, false));
        }

        let mut verts = [[0.0_f32; 3]; DT_VERTS_PER_POLYGON];
        for (slot, &vi) in verts.iter_mut().zip(&poly.verts[..nv]) {
            *slot = tile.verts[vi as usize];
        }
        let mut edged = [0.0_f32; DT_VERTS_PER_POLYGON];
        let mut edget = [0.0_f32; DT_VERTS_PER_POLYGON];
        let inside = dt_distance_pt_poly_edges_sq(pos, &verts[..nv], &mut edged[..nv], &mut edget[..nv]);

        let mut closest = if inside {
            pos
        } else {
            let mut dmin = edged[0];
            let mut imin = 0usize;
            for (k, &d) in edged.iter().enumerate().take(nv).skip(1) {
                if d < dmin {
                    dmin = d;
                    imin = k;
                }
            }
            dt_vlerp(verts[imin], verts[(imin + 1) % nv], edget[imin])
        };

        // Refine height using the polygon's detail mesh if available.
        let pi = poly_ref.poly_index();
        if let Some(h) = poly_height_from_detail(tile, poly, pi, closest) {
            closest[1] = h;
        } else if inside {
            // Fall back to polygon fan height interpolation.
            for k in 1..(nv - 1) {
                if let Some(h) = dt_closest_height_point_triangle(closest, verts[0], verts[k], verts[k + 1]) {
                    closest[1] = h;
                    break;
                }
            }
        }

        Some((closest, inside))
    }

    /// High-level UE4 world-space pathfinding: projects `start` and `end`, runs Detour A*
    /// polygon corridor search, and tightens the path with the Detour funnel string-puller.
    pub fn find_path(
        &self,
        start: Vec3,
        end: Vec3,
        half_extents: Vec3,
        filter: &QueryFilter,
    ) -> Option<NavPathResult> {
        let start_pt = self.find_nearest_poly(start, half_extents, filter)?;
        let end_pt = self.find_nearest_poly(end, half_extents, filter)?;
        let (corridor, partial, total_cost) = self.find_poly_corridor(
            start_pt.poly_ref,
            end_pt.poly_ref,
            start_pt.recast_pos,
            end_pt.recast_pos,
            filter,
        )?;
        let actual_end = if partial {
            let last = *corridor.last().unwrap_or(&start_pt.poly_ref);
            self.closest_point_on_poly_recast(last, end_pt.recast_pos)
                .map_or(end_pt.recast_pos, |(p, _)| p)
        } else {
            end_pt.recast_pos
        };
        let waypoints = self.find_straight_path_recast(
            start_pt.recast_pos,
            actual_end,
            &corridor,
        );
        Some(NavPathResult { corridor, waypoints, partial, total_cost })
    }

    /// Exact Detour A* search over the polygon adjacency graph (`dtNavMeshQuery::findPath`).
    /// Returns `(corridor, is_partial, total_cost)`.
    pub fn find_poly_corridor(
        &self,
        start_ref: PolyRef,
        end_ref: PolyRef,
        start_pos: [f32; 3],
        end_pos: [f32; 3],
        filter: &QueryFilter,
    ) -> Option<(Vec<PolyRef>, bool, f32)> {
        if !start_ref.is_valid() || !end_ref.is_valid() {
            return None;
        }
        let (_, sp) = self.mesh.get_tile_and_poly(start_ref)?;
        let (_, ep) = self.mesh.get_tile_and_poly(end_ref)?;
        if !filter.pass_filter(sp) || !filter.pass_filter(ep) {
            return None;
        }
        if start_ref == end_ref {
            return Some((vec![start_ref], false, dt_vdist(start_pos, end_pos)));
        }

        let h_scale = filter.heuristic_scale;

        #[derive(Clone)]
        struct Node {
            poly_ref: PolyRef,
            pos: [f32; 3],
            parent: Option<usize>,
            cost: f32,
            total: f32,
            closed: bool,
        }

        #[derive(Clone, Copy)]
        struct HeapEntry {
            total: f32,
            node_idx: usize,
        }
        impl PartialEq for HeapEntry {
            fn eq(&self, other: &Self) -> bool {
                self.node_idx == other.node_idx && self.total.to_bits() == other.total.to_bits()
            }
        }
        impl Eq for HeapEntry {}
        impl PartialOrd for HeapEntry {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for HeapEntry {
            fn cmp(&self, other: &Self) -> Ordering {
                // Reverse for min-heap; break ties deterministically by node_idx.
                other
                    .total
                    .total_cmp(&self.total)
                    .then_with(|| other.node_idx.cmp(&self.node_idx))
            }
        }

        let mut nodes: Vec<Node> = Vec::with_capacity(256);
        let mut ref_to_idx: HashMap<PolyRef, usize> = HashMap::with_capacity(256);
        let mut open = BinaryHeap::with_capacity(256);

        let h0 = dt_vdist(start_pos, end_pos) * h_scale;
        nodes.push(Node {
            poly_ref: start_ref,
            pos: start_pos,
            parent: None,
            cost: 0.0,
            total: h0,
            closed: false,
        });
        ref_to_idx.insert(start_ref, 0);
        open.push(HeapEntry { total: h0, node_idx: 0 });

        let mut best_idx = 0usize;
        let mut best_heur = h0;
        let mut reached = false;

        while let Some(top) = open.pop() {
            let cur_idx = top.node_idx;
            if nodes[cur_idx].closed {
                continue;
            }
            nodes[cur_idx].closed = true;

            let cur_ref = nodes[cur_idx].poly_ref;
            let cur_pos = nodes[cur_idx].pos;
            let cur_cost = nodes[cur_idx].cost;
            let parent_ref = nodes[cur_idx].parent.map(|pi| nodes[pi].poly_ref);

            if cur_ref == end_ref {
                best_idx = cur_idx;
                reached = true;
                break;
            }

            let Some((cur_tile, cur_poly)) = self.mesh.get_tile_and_poly(cur_ref) else {
                continue;
            };

            let mut link_idx = cur_poly.first_link;
            while link_idx != DT_NULL_LINK {
                let link = cur_tile.links[link_idx as usize];
                link_idx = link.next;

                let nei_ref = link.target_ref;
                if !nei_ref.is_valid() || Some(nei_ref) == parent_ref {
                    continue;
                }
                let Some((nei_tile, nei_poly)) = self.mesh.get_tile_and_poly(nei_ref) else {
                    continue;
                };
                if !filter.pass_filter(nei_poly) {
                    continue;
                }

                // Exact `dtNavMeshQuery::findPath` (@ 0x14213c350): always compute edge midpoint;
                // include fixed area-entering cost on area transitions, and for `end_ref` add both
                // `cur_pos -> edge_mid` (cur area) and `edge_mid -> end_pos` (end area).
                let edge_mid =
                    self.get_edge_midpoint(cur_ref, cur_tile, cur_poly, nei_ref, nei_tile, nei_poly, link);
                let enter_fixed = filter.get_area_entering_cost(cur_poly.area(), nei_poly.area());
                let cur_to_mid = filter.get_cost(cur_pos, edge_mid, cur_poly.area()) + enter_fixed;
                let (g, h) = if nei_ref == end_ref {
                    let mid_to_end = filter.get_cost(edge_mid, end_pos, nei_poly.area());
                    (cur_cost + cur_to_mid + mid_to_end, 0.0)
                } else {
                    (cur_cost + cur_to_mid, dt_vdist(edge_mid, end_pos) * h_scale)
                };
                let f = g + h;

                if let Some(&existing_idx) = ref_to_idx.get(&nei_ref) {
                    // Stock Detour compares total `f` (not just `g`) when relaxing open/closed nodes.
                    if f < nodes[existing_idx].total {
                        nodes[existing_idx].cost = g;
                        nodes[existing_idx].total = f;
                        nodes[existing_idx].pos = edge_mid;
                        nodes[existing_idx].parent = Some(cur_idx);
                        nodes[existing_idx].closed = false;
                        open.push(HeapEntry { total: f, node_idx: existing_idx });
                        if h < best_heur {
                            best_heur = h;
                            best_idx = existing_idx;
                        }
                    }
                } else {
                    let ni = nodes.len();
                    nodes.push(Node {
                        poly_ref: nei_ref,
                        pos: edge_mid,
                        parent: Some(cur_idx),
                        cost: g,
                        total: f,
                        closed: false,
                    });
                    ref_to_idx.insert(nei_ref, ni);
                    open.push(HeapEntry { total: f, node_idx: ni });
                    if h < best_heur {
                        best_heur = h;
                        best_idx = ni;
                    }
                }
            }
        }

        // Reconstruct corridor from best_idx back to start.
        let total_cost = nodes[best_idx].cost;
        let mut corridor = Vec::new();
        let mut cursor = Some(best_idx);
        while let Some(i) = cursor {
            corridor.push(nodes[i].poly_ref);
            cursor = nodes[i].parent;
        }
        corridor.reverse();
        Some((corridor, !reached, total_cost))
    }

    /// Exact Detour funnel / string-pulling algorithm (`dtNavMeshQuery::findStraightPath`).
    pub fn find_straight_path_recast(
        &self,
        start_pos: [f32; 3],
        end_pos: [f32; 3],
        corridor: &[PolyRef],
    ) -> Vec<StraightPathPoint> {
        if corridor.is_empty() {
            return Vec::new();
        }
        let start_clamped = self
            .closest_point_on_poly_recast(corridor[0], start_pos)
            .map_or(start_pos, |(p, _)| p);
        let end_clamped = self
            .closest_point_on_poly_recast(*corridor.last().unwrap(), end_pos)
            .map_or(end_pos, |(p, _)| p);

        let mut out = Vec::with_capacity(corridor.len() + 2);
        out.push(StraightPathPoint {
            pos: Vec3::from_recast(start_clamped),
            recast_pos: start_clamped,
            poly_ref: corridor[0],
            flag: StraightPathFlag::Start,
        });

        if corridor.len() == 1 {
            if !dt_vequal_2d(start_clamped, end_clamped) {
                out.push(StraightPathPoint {
                    pos: Vec3::from_recast(end_clamped),
                    recast_pos: end_clamped,
                    poly_ref: corridor[0],
                    flag: StraightPathFlag::End,
                });
            }
            return out;
        }

        let mut portal_apex = start_clamped;
        let mut portal_left = start_clamped;
        let mut portal_right = start_clamped;
        let mut left_index = 0usize;
        let mut right_index = 0usize;
        let mut left_poly_ref = corridor[0];
        let mut right_poly_ref = corridor[0];

        let mut i = 0usize;
        while i < corridor.len() {
            let (left, right, next_ref, is_offmesh) = if i + 1 < corridor.len() {
                let from_ref = corridor[i];
                let to_ref = corridor[i + 1];
                if let Some((l, r, om)) = self.get_portal_points(from_ref, to_ref) {
                    // Skip degenerate portal behind apex when starting off-mesh.
                    if i == 0 && dt_tri_area_2d(portal_apex, l, r).abs() < 1e-6 && dt_vequal_2d(l, r) && !om {
                        i += 1;
                        continue;
                    }
                    (l, r, to_ref, om)
                } else {
                    (end_clamped, end_clamped, to_ref, false)
                }
            } else {
                (end_clamped, end_clamped, corridor[i], false)
            };

            // Update right vertex of funnel.
            if dt_tri_area_2d(portal_apex, portal_right, right) <= 0.0 {
                if dt_vequal_2d(portal_apex, portal_right)
                    || dt_tri_area_2d(portal_apex, portal_left, right) > 0.0
                {
                    portal_right = right;
                    right_poly_ref = next_ref;
                    right_index = i;
                } else {
                    // Right crossed over left -> commit portal_left as a corner.
                    push_straight_point(&mut out, portal_left, left_poly_ref, is_offmesh);
                    portal_apex = portal_left;
                    let apex_index = left_index;
                    portal_left = portal_apex;
                    portal_right = portal_apex;
                    left_index = apex_index;
                    right_index = apex_index;
                    i = apex_index;
                    i += 1;
                    continue;
                }
            }

            // Update left vertex of funnel.
            if dt_tri_area_2d(portal_apex, portal_left, left) >= 0.0 {
                if dt_vequal_2d(portal_apex, portal_left)
                    || dt_tri_area_2d(portal_apex, portal_right, left) < 0.0
                {
                    portal_left = left;
                    left_poly_ref = next_ref;
                    left_index = i;
                } else {
                    // Left crossed over right -> commit portal_right as a corner.
                    push_straight_point(&mut out, portal_right, right_poly_ref, is_offmesh);
                    portal_apex = portal_right;
                    let apex_index = right_index;
                    portal_left = portal_apex;
                    portal_right = portal_apex;
                    left_index = apex_index;
                    right_index = apex_index;
                    i = apex_index;
                    i += 1;
                    continue;
                }
            }

            if is_offmesh && dt_vequal_2d(left, right) {
                push_straight_point(&mut out, left, next_ref, true);
                portal_apex = left;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = i;
                right_index = i;
            }

            i += 1;
        }

        // Always append final destination point.
        let last_ref = *corridor.last().unwrap();
        let append_end = out.last().is_none_or(|p| !dt_vequal_2d(p.recast_pos, end_clamped));
        if append_end {
            out.push(StraightPathPoint {
                pos: Vec3::from_recast(end_clamped),
                recast_pos: end_clamped,
                poly_ref: last_ref,
                flag: StraightPathFlag::End,
            });
        } else if let Some(last) = out.last_mut() {
            last.flag = StraightPathFlag::End;
        }

        out
    }

    /// Samples a uniformly distributed random walkable point within `max_radius` of `start`
    /// (`dtNavMeshQuery::findRandomPointAroundCircle`), deterministic with `rng`.
    pub fn find_random_point_around_circle(
        &self,
        start_ref: PolyRef,
        start_pos: Vec3,
        max_radius: f32,
        filter: &QueryFilter,
        rng: &mut DetRng,
    ) -> Option<NavPoint> {
        let rc_start = start_pos.to_recast();
        let (poly_ref, recast_pos) =
            self.find_random_point_around_circle_recast(start_ref, rc_start, max_radius, filter, rng)?;
        Some(NavPoint {
            poly_ref,
            pos: Vec3::from_recast(recast_pos),
            recast_pos,
        })
    }

    /// Recast-space `findRandomPointAroundCircle`: Dijkstra flood within `max_radius`,
    /// area-weighted reservoir sampling of polygons, then uniform triangle barycentric sampling.
    pub fn find_random_point_around_circle_recast(
        &self,
        start_ref: PolyRef,
        start_pos: [f32; 3],
        max_radius: f32,
        filter: &QueryFilter,
        rng: &mut DetRng,
    ) -> Option<(PolyRef, [f32; 3])> {
        let (_, sp) = self.mesh.get_tile_and_poly(start_ref)?;
        if !filter.pass_filter(sp) {
            return None;
        }

        #[derive(Clone, Copy)]
        struct Entry {
            dist: f32,
            poly_ref: PolyRef,
            pos: [f32; 3],
        }
        impl PartialEq for Entry {
            fn eq(&self, other: &Self) -> bool {
                self.poly_ref == other.poly_ref
            }
        }
        impl Eq for Entry {}
        impl PartialOrd for Entry {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for Entry {
            fn cmp(&self, other: &Self) -> Ordering {
                other
                    .dist
                    .total_cmp(&self.dist)
                    .then_with(|| other.poly_ref.cmp(&self.poly_ref))
            }
        }

        let mut open = BinaryHeap::new();
        let mut best_dist: HashMap<PolyRef, f32> = HashMap::new();
        open.push(Entry { dist: 0.0, poly_ref: start_ref, pos: start_pos });
        best_dist.insert(start_ref, 0.0);

        let mut area_sum = 0.0_f32;
        let mut chosen_ref = start_ref;

        while let Some(cur) = open.pop() {
            if best_dist.get(&cur.poly_ref).is_some_and(|&d| cur.dist > d + 1e-4) {
                continue;
            }
            let Some((tile, poly)) = self.mesh.get_tile_and_poly(cur.poly_ref) else {
                continue;
            };

            if poly.poly_type() == DT_POLYTYPE_GROUND {
                let area = poly_area_2d(tile, poly);
                if area > 0.0 {
                    area_sum += area;
                    let u = rng.next_f32();
                    if u * area_sum <= area {
                        chosen_ref = cur.poly_ref;
                    }
                }
            }

            let mut link_idx = poly.first_link;
            while link_idx != DT_NULL_LINK {
                let link = tile.links[link_idx as usize];
                link_idx = link.next;
                let nei_ref = link.target_ref;
                if !nei_ref.is_valid() {
                    continue;
                }
                let Some((nei_tile, nei_poly)) = self.mesh.get_tile_and_poly(nei_ref) else {
                    continue;
                };
                if !filter.pass_filter(nei_poly) {
                    continue;
                }
                let mid = self.get_edge_midpoint(cur.poly_ref, tile, poly, nei_ref, nei_tile, nei_poly, link);
                if dt_vdist_2d(start_pos, mid) > max_radius {
                    continue;
                }
                let nd = cur.dist + dt_vdist(cur.pos, mid);
                if best_dist.get(&nei_ref).is_none_or(|&old| nd < old) {
                    best_dist.insert(nei_ref, nd);
                    open.push(Entry { dist: nd, poly_ref: nei_ref, pos: mid });
                }
            }
        }

        let (tile, poly) = self.mesh.get_tile_and_poly(chosen_ref)?;
        let pt = random_point_in_poly(tile, poly, rng);
        Some((chosen_ref, pt))
    }

    /// Casts a 2D ray along the navmesh surface from `start` to `end` (`dtNavMeshQuery::raycast`).
    pub fn navmesh_raycast(
        &self,
        start_ref: PolyRef,
        start: Vec3,
        end: Vec3,
        filter: &QueryFilter,
    ) -> Option<RaycastHit> {
        let rc_start = start.to_recast();
        let rc_end = end.to_recast();
        let (t, rc_normal, path) = self.raycast_recast(start_ref, rc_start, rc_end, filter)?;
        let hit_pos = if t >= 1.0 { end } else { start.lerp(end, t) };
        let hit_normal = if t >= 1.0 { Vec3::ZERO } else { Vec3::from_recast(rc_normal) };
        Some(RaycastHit { t, hit_pos, hit_normal, path })
    }

    /// Recast-space polygon-by-polygon raycast returning `(t, normal, visited_polys)`.
    pub fn raycast_recast(
        &self,
        start_ref: PolyRef,
        start_pos: [f32; 3],
        end_pos: [f32; 3],
        filter: &QueryFilter,
    ) -> Option<(f32, [f32; 3], Vec<PolyRef>)> {
        let (_, sp) = self.mesh.get_tile_and_poly(start_ref)?;
        if !filter.pass_filter(sp) {
            return None;
        }

        let mut path = Vec::with_capacity(32);
        let mut cur_ref = start_ref;
        let mut prev_ref = PolyRef::INVALID;
        const MAX_STEPS: usize = 2048;

        for _ in 0..MAX_STEPS {
            let (tile, poly) = self.mesh.get_tile_and_poly(cur_ref)?;
            path.push(cur_ref);

            let nv = poly.vert_count as usize;
            let mut verts = [[0.0_f32; 3]; DT_VERTS_PER_POLYGON];
            for (slot, &vi) in verts.iter_mut().zip(&poly.verts[..nv]) {
                *slot = tile.verts[vi as usize];
            }

            let Some((_tmin, tmax, _seg_min, seg_max)) =
                dt_intersect_segment_poly_2d(start_pos, end_pos, &verts[..nv])
            else {
                return Some((0.0, [0.0, 0.0, 0.0], path));
            };

            if seg_max < 0 {
                // Endpoint is inside this polygon -> unobstructed!
                return Some((f32::MAX, [0.0, 0.0, 0.0], path));
            }

            // Look for a traversable neighbor across exit edge `seg_max`.
            let exit_edge = seg_max as u8;
            let mut next_ref = PolyRef::INVALID;
            let mut link_idx = poly.first_link;
            while link_idx != DT_NULL_LINK {
                let link = tile.links[link_idx as usize];
                link_idx = link.next;
                if link.edge != exit_edge || link.target_ref == prev_ref {
                    continue;
                }
                if let Some((_, nei_poly)) = self.mesh.get_tile_and_poly(link.target_ref)
                    && nei_poly.poly_type() == DT_POLYTYPE_GROUND
                    && filter.pass_filter(nei_poly)
                {
                    // For external links with partial portals, verify the hit point lies within [bmin, bmax].
                    if link.side == 0xFF || (link.bmin == 0 && link.bmax == 255) {
                        next_ref = link.target_ref;
                        break;
                    }
                    let va = verts[exit_edge as usize];
                    let vb = verts[((exit_edge as usize) + 1) % nv];
                    let hit = dt_vlerp(start_pos, end_pos, tmax);
                    let (_d2, et) = crate::math::dt_dist_pt_seg_sq_2d(hit, va, vb);
                    let tmin_p = link.bmin as f32 / 255.0;
                    let tmax_p = link.bmax as f32 / 255.0;
                    if et >= tmin_p - 1e-3 && et <= tmax_p + 1e-3 {
                        next_ref = link.target_ref;
                        break;
                    }
                }
            }

            if !next_ref.is_valid() {
                // Hit a navmesh wall edge -> compute inward/outward normal in XZ.
                let a = exit_edge as usize;
                let b = (a + 1) % nv;
                let ex = verts[b][0] - verts[a][0];
                let ez = verts[b][2] - verts[a][2];
                let len = (ex * ex + ez * ez).sqrt();
                let normal = if len > 1e-6 { [ez / len, 0.0, -ex / len] } else { [0.0, 0.0, 0.0] };
                return Some((tmax.clamp(0.0, 1.0), normal, path));
            }

            prev_ref = cur_ref;
            cur_ref = next_ref;
        }

        Some((1.0, [0.0, 0.0, 0.0], path))
    }

    #[allow(clippy::too_many_arguments)]
    fn get_edge_midpoint(
        &self,
        from_ref: PolyRef,
        from_tile: &NavTile,
        from_poly: &DtPoly,
        to_ref: PolyRef,
        to_tile: &NavTile,
        to_poly: &DtPoly,
        link: super::format::DtLink,
    ) -> [f32; 3] {
        if let Some((left, right, _)) =
            self.get_portal_points_inner(from_ref, from_tile, from_poly, to_ref, to_tile, to_poly, Some(link))
        {
            dt_vlerp(left, right, 0.5)
        } else {
            poly_centroid(to_tile, to_poly)
        }
    }

    fn get_portal_points(&self, from_ref: PolyRef, to_ref: PolyRef) -> Option<([f32; 3], [f32; 3], bool)> {
        let (from_tile, from_poly) = self.mesh.get_tile_and_poly(from_ref)?;
        let (to_tile, to_poly) = self.mesh.get_tile_and_poly(to_ref)?;
        self.get_portal_points_inner(from_ref, from_tile, from_poly, to_ref, to_tile, to_poly, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn get_portal_points_inner(
        &self,
        _from_ref: PolyRef,
        from_tile: &NavTile,
        from_poly: &DtPoly,
        to_ref: PolyRef,
        to_tile: &NavTile,
        to_poly: &DtPoly,
        known_link: Option<super::format::DtLink>,
    ) -> Option<([f32; 3], [f32; 3], bool)> {
        let link = if let Some(l) = known_link {
            l
        } else {
            let mut found = None;
            let mut li = from_poly.first_link;
            while li != DT_NULL_LINK {
                let l = from_tile.links[li as usize];
                if l.target_ref == to_ref {
                    found = Some(l);
                    break;
                }
                li = l.next;
            }
            found?
        };

        // Handle off-mesh connection traversal.
        if from_poly.poly_type() == DT_POLYTYPE_OFFMESH_POINT {
            let v = from_tile.verts[from_poly.verts[link.edge.min(1) as usize] as usize];
            return Some((v, v, true));
        }
        if to_poly.poly_type() == DT_POLYTYPE_OFFMESH_POINT {
            // Find the end of the off-mesh connection closest to `from_poly` centroid.
            let v0 = to_tile.verts[to_poly.verts[0] as usize];
            let v1 = to_tile.verts[to_poly.verts[1] as usize];
            let c = poly_centroid(from_tile, from_poly);
            let p = if dt_vdist_sq(c, v0) <= dt_vdist_sq(c, v1) { v0 } else { v1 };
            return Some((p, p, true));
        }

        let nv = from_poly.vert_count as usize;
        let edge = link.edge as usize;
        if edge >= nv {
            let c = poly_centroid(to_tile, to_poly);
            return Some((c, c, false));
        }
        let mut left = from_tile.verts[from_poly.verts[edge] as usize];
        let mut right = from_tile.verts[from_poly.verts[(edge + 1) % nv] as usize];

        if link.side != 0xFF && (link.bmin != 0 || link.bmax != 255) {
            let smin = link.bmin as f32 / 255.0;
            let smax = link.bmax as f32 / 255.0;
            let orig_l = left;
            let orig_r = right;
            // bmin/bmax are measured along the sorted slab axis; interpolate cleanly.
            let forward = if link.side == 0 || link.side == 4 {
                orig_l[2] <= orig_r[2]
            } else {
                orig_l[0] <= orig_r[0]
            };
            if forward {
                left = dt_vlerp(orig_l, orig_r, smin);
                right = dt_vlerp(orig_l, orig_r, smax);
            } else {
                left = dt_vlerp(orig_r, orig_l, smax);
                right = dt_vlerp(orig_r, orig_l, smin);
            }
        }
        Some((left, right, false))
    }
}

fn push_straight_point(
    out: &mut Vec<StraightPathPoint>,
    recast_pos: [f32; 3],
    poly_ref: PolyRef,
    is_offmesh: bool,
) {
    if out.last().is_some_and(|p| dt_vequal_2d(p.recast_pos, recast_pos)) {
        return;
    }
    out.push(StraightPathPoint {
        pos: Vec3::from_recast(recast_pos),
        recast_pos,
        poly_ref,
        flag: if is_offmesh { StraightPathFlag::OffMeshConnection } else { StraightPathFlag::Waypoint },
    });
}

fn poly_centroid(tile: &NavTile, poly: &DtPoly) -> [f32; 3] {
    let nv = poly.vert_count as usize;
    if nv == 0 {
        return [0.0; 3];
    }
    let mut sum = [0.0_f32; 3];
    for k in 0..nv {
        let v = tile.verts[poly.verts[k] as usize];
        sum[0] += v[0];
        sum[1] += v[1];
        sum[2] += v[2];
    }
    let inv = 1.0 / nv as f32;
    [sum[0] * inv, sum[1] * inv, sum[2] * inv]
}

fn poly_area_2d(tile: &NavTile, poly: &DtPoly) -> f32 {
    let nv = poly.vert_count as usize;
    if nv < 3 {
        return 0.0;
    }
    let v0 = tile.verts[poly.verts[0] as usize];
    let mut area = 0.0_f32;
    for k in 1..(nv - 1) {
        let v1 = tile.verts[poly.verts[k] as usize];
        let v2 = tile.verts[poly.verts[k + 1] as usize];
        area += dt_tri_area_2d(v0, v1, v2).abs() * 0.5;
    }
    area
}

fn random_point_in_poly(tile: &NavTile, poly: &DtPoly, rng: &mut DetRng) -> [f32; 3] {
    let nv = poly.vert_count as usize;
    if nv < 3 {
        return poly_centroid(tile, poly);
    }
    let v0 = tile.verts[poly.verts[0] as usize];
    let mut areas = [0.0_f32; DT_VERTS_PER_POLYGON];
    let mut area_sum = 0.0_f32;
    for (k, slot) in areas.iter_mut().enumerate().take(nv).skip(2) {
        let a = dt_tri_area_2d(v0, tile.verts[poly.verts[k - 1] as usize], tile.verts[poly.verts[k] as usize]).abs();
        area_sum += a;
        *slot = area_sum;
    }
    if area_sum <= 1e-6 {
        return poly_centroid(tile, poly);
    }
    let target = rng.next_f32() * area_sum;
    let mut tri = nv - 1;
    for (k, &a) in areas.iter().enumerate().take(nv).skip(2) {
        if target <= a {
            tri = k;
            break;
        }
    }
    let va = v0;
    let vb = tile.verts[poly.verts[tri - 1] as usize];
    let vc = tile.verts[poly.verts[tri] as usize];
    let s = rng.next_f32().sqrt();
    let t = rng.next_f32();
    let a = 1.0 - s;
    let b = s * (1.0 - t);
    let c = s * t;
    [
        va[0] * a + vb[0] * b + vc[0] * c,
        va[1] * a + vb[1] * b + vc[1] * c,
        va[2] * a + vb[2] * b + vc[2] * c,
    ]
}

fn poly_height_from_detail(tile: &NavTile, poly: &DtPoly, poly_idx: usize, pos: [f32; 3]) -> Option<f32> {
    let dm = tile.detail_meshes.get(poly_idx)?;
    let nv = poly.vert_count as usize;
    let vert_of = |vi: u8| -> [f32; 3] {
        let idx = vi as usize;
        if idx < nv {
            tile.verts[poly.verts[idx] as usize]
        } else {
            tile.detail_verts[dm.vert_base as usize + (idx - nv)]
        }
    };

    let mut best_y = None;
    let mut best_d2 = f32::INFINITY;
    for ti in 0..(dm.tri_count as usize) {
        let t = tile.detail_tris[dm.tri_base as usize + ti];
        let va = vert_of(t[0]);
        let vb = vert_of(t[1]);
        let vc = vert_of(t[2]);
        if let Some(h) = dt_closest_height_point_triangle(pos, va, vb, vc) {
            return Some(h);
        }
        let cp = dt_closest_pt_point_triangle(pos, va, vb, vc);
        let d2 = dt_vdist_sq(pos, cp);
        if d2 < best_d2 {
            best_d2 = d2;
            best_y = Some(cp[1]);
        }
    }
    best_y
}
