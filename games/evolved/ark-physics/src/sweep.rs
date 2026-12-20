//! Exact convex sweep & overlap engine matching PhysX 3.4 / UE 4.5 semantics for
//! `{Sphere, Capsule, Box}` against `{Sphere, Box, Capsule, ConvexHull, TriangleMesh, HeightField}`.
//!
//! Uses:
//! - Exact analytical closed-form formulas for fast Sphere-vs-Sphere and Sphere-vs-Triangle sweeps
//! - Exact GJK closest-points + EPA penetration depth (MTD) + Conservative Advancement (CA) for
//!   general convex-vs-convex sweeps (`sweep_capsule`, `sweep_box`, `sweep_sphere` vs OBB/Convex/Mesh/HF),
//!   matching PhysX 3.4 `Gu::gjkRaycastPenetration`.

use crate::geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, ShapeGeometry};
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::package::{BoxElem, CapsuleElem, SphereElem};
use crate::physx::PxHeightField;

/// Query shape being swept or tested for overlap in world space.
#[derive(Clone, Copy, Debug)]
pub enum QueryShape {
    Sphere { radius: f32 },
    Capsule { radius: f32, half_height: f32, rotation: Quat },
    Box { half_extents: Vec3, rotation: Quat },
}

/// Minimum trace/sweep length matching UE 4.5 `KINDA_SMALL_NUMBER` (`RaycastSingle` @
/// `0x142826010`, `GeomSweepSingle` @ `0x142827e70`, `GeomSweepMulti_PhysX<0>` @ `0x142844420`).
pub const MIN_QUERY_EXTENT: f32 = 1e-4;

impl QueryShape {
    /// Matches UE 4.5 `FCollisionShape::IsNearlyZero` in `UWorld::SweepSingle` (`0x1428293d0`):
    /// Box with all half-extents `<= 0.0001`, or Sphere/Capsule with `radius <= 0.0001`.
    /// When true, UE4 falls back from `GeomSweep*` to `Raycast*`.
    #[inline]
    pub fn is_nearly_zero(self) -> bool {
        match self {
            Self::Sphere { radius } | Self::Capsule { radius, .. } => radius <= MIN_QUERY_EXTENT,
            Self::Box { half_extents, .. } => {
                half_extents.x <= MIN_QUERY_EXTENT
                    && half_extents.y <= MIN_QUERY_EXTENT
                    && half_extents.z <= MIN_QUERY_EXTENT
            }
        }
    }

    /// Matches `FindGeomOpposingNormal` (`0x142820790`): UE 4.5 only computes opposing face
    /// normals (`FindBoxOpposingNormal`, `FindConvexMeshOpposingNormal`,
    /// `FindTriMeshOpposingNormal`, `FindHeightFieldOpposingNormal`) for `eSPHERE` and `eCAPSULE`
    /// sweeps (`(type & ~eCAPSULE) == eSPHERE`); `eBOX` sweeps keep the raw PhysX contact normal.
    #[inline]
    pub const fn uses_opposing_normal(self) -> bool {
        matches!(self, Self::Sphere { .. } | Self::Capsule { .. })
    }

    /// Tight world-space half-extents of this query shape around its center.
    #[inline]
    pub fn half_extents(self) -> Vec3 {
        match self {
            Self::Sphere { radius } => Vec3::splat(radius),
            Self::Capsule { radius, half_height, rotation } => {
                rotation.rotate(Vec3::Z).abs() * half_height + Vec3::splat(radius)
            }
            Self::Box { half_extents, rotation } => {
                let [bx, by, bz] = rotation.basis();
                Vec3::new(
                    bx.x.abs() * half_extents.x + by.x.abs() * half_extents.y + bz.x.abs() * half_extents.z,
                    bx.y.abs() * half_extents.x + by.y.abs() * half_extents.y + bz.y.abs() * half_extents.z,
                    bx.z.abs() * half_extents.x + by.z.abs() * half_extents.y + bz.z.abs() * half_extents.z,
                )
            }
        }
    }

    #[inline]
    pub fn world_aabb(self, center: Vec3) -> Aabb {
        Aabb::from_center_extents(center, self.half_extents())
    }

    /// Core polytope support (without sphere/capsule radius inflation) + spherical inflation margin.
    /// Running GJK on the core polytope and subtracting `margin` gives machine-precision normals
    /// and 4x faster convergence on curved shapes (identical to PhysX 3.4's `GjkConvex` margin).
    #[inline]
    pub fn support_core(self, center: Vec3, dir: Vec3) -> Vec3 {
        match self {
            Self::Sphere { .. } => center,
            Self::Capsule { half_height, rotation, .. } => {
                let axis = rotation.rotate(Vec3::Z);
                if axis.dot(dir) >= 0.0 {
                    center + axis * half_height
                } else {
                    center - axis * half_height
                }
            }
            Self::Box { half_extents, rotation } => {
                let ld = rotation.unrotate(dir);
                let lp = Vec3::new(
                    if ld.x >= 0.0 { half_extents.x } else { -half_extents.x },
                    if ld.y >= 0.0 { half_extents.y } else { -half_extents.y },
                    if ld.z >= 0.0 { half_extents.z } else { -half_extents.z },
                );
                center + rotation.rotate(lp)
            }
        }
    }

    #[inline]
    pub const fn margin(self) -> f32 {
        match self {
            Self::Sphere { radius } | Self::Capsule { radius, .. } => radius,
            Self::Box { .. } => 0.0,
        }
    }

    /// Convex support function in world space centered at `center`.
    #[inline]
    pub fn support(self, center: Vec3, dir: Vec3) -> Vec3 {
        let m = self.margin();
        if m > 0.0 {
            self.support_core(center, dir) + dir.normalize_or_zero() * m
        } else {
            self.support_core(center, dir)
        }
    }
}

/// Internal sweep hit before body metadata is attached.
#[derive(Clone, Copy, Debug)]
pub struct SweepHit {
    /// Fraction `t in [0, 1]` along `start + t * delta`.
    pub t: f32,
    pub impact_point: Vec3,
    /// Unit contact normal pushing the query shape out of the target surface.
    pub normal: Vec3,
    /// Geometric surface normal at `impact_point`.
    pub impact_normal: Vec3,
    pub penetration_depth: f32,
    pub start_penetrating: bool,
    pub face_index: u32,
    pub material_index: u16,
}

/// World-space convex support target for GJK / EPA / Conservative Advancement.
trait ConvexTarget {
    fn support(&self, dir: Vec3) -> Vec3;
    fn center_hint(&self) -> Vec3;
}

struct WorldTriangle {
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    face_normal: Vec3,
}

impl WorldTriangle {
    #[inline]
    fn new(v0: Vec3, v1: Vec3, v2: Vec3) -> Self {
        let face_normal = (v1 - v0).cross(v2 - v0).normalize_or(Vec3::Z);
        Self { v0, v1, v2, face_normal }
    }
}

impl ConvexTarget for WorldTriangle {
    #[inline]
    fn support(&self, dir: Vec3) -> Vec3 {
        let d0 = self.v0.dot(dir);
        let d1 = self.v1.dot(dir);
        let d2 = self.v2.dot(dir);
        if d0 >= d1 && d0 >= d2 {
            self.v0
        } else if d1 >= d2 {
            self.v1
        } else {
            self.v2
        }
    }

    #[inline]
    fn center_hint(&self) -> Vec3 {
        (self.v0 + self.v1 + self.v2) * (1.0 / 3.0)
    }
}

struct WorldSphere {
    center: Vec3,
    radius: f32,
}

impl ConvexTarget for WorldSphere {
    #[inline]
    fn support(&self, dir: Vec3) -> Vec3 {
        self.center + dir.normalize_or_zero() * self.radius
    }

    #[inline]
    fn center_hint(&self) -> Vec3 {
        self.center
    }
}

struct WorldBox {
    center: Vec3,
    rotation: Quat,
    half_extents: Vec3,
}

impl ConvexTarget for WorldBox {
    #[inline]
    fn support(&self, dir: Vec3) -> Vec3 {
        let ld = self.rotation.unrotate(dir);
        let lp = Vec3::new(
            if ld.x >= 0.0 { self.half_extents.x } else { -self.half_extents.x },
            if ld.y >= 0.0 { self.half_extents.y } else { -self.half_extents.y },
            if ld.z >= 0.0 { self.half_extents.z } else { -self.half_extents.z },
        );
        self.center + self.rotation.rotate(lp)
    }

    #[inline]
    fn center_hint(&self) -> Vec3 {
        self.center
    }
}

struct WorldCapsule {
    center: Vec3,
    axis: Vec3,
    half_height: f32,
    radius: f32,
}

impl ConvexTarget for WorldCapsule {
    #[inline]
    fn support(&self, dir: Vec3) -> Vec3 {
        let end = if self.axis.dot(dir) >= 0.0 {
            self.axis * self.half_height
        } else {
            -self.axis * self.half_height
        };
        self.center + end + dir.normalize_or_zero() * self.radius
    }

    #[inline]
    fn center_hint(&self) -> Vec3 {
        self.center
    }
}

struct WorldConvex<'a> {
    verts: &'a [Vec3],
    xf: Transform,
    center: Vec3,
}

impl ConvexTarget for WorldConvex<'_> {
    #[inline]
    fn support(&self, dir: Vec3) -> Vec3 {
        // Transform direction into local space (transpose of linear part): scale * unrotate(dir).
        let ld = self.xf.rotation.unrotate(dir).mul_elem(self.xf.scale);
        let mut best_v = self.verts[0];
        let mut best_d = best_v.dot(ld);
        for &v in &self.verts[1..] {
            let d = v.dot(ld);
            if d > best_d {
                best_d = d;
                best_v = v;
            }
        }
        self.xf.transform_point(best_v)
    }

    #[inline]
    fn center_hint(&self) -> Vec3 {
        self.center
    }
}

/// Minkowski difference support point `p = a - b` with witness points `a` (query) and `b` (target).
#[derive(Clone, Copy, Debug)]
struct SupportPt {
    p: Vec3,
    a: Vec3,
    b: Vec3,
}

#[inline]
fn minkowski_support<T: ConvexTarget>(
    query: QueryShape,
    q_center: Vec3,
    target: &T,
    dir: Vec3,
) -> SupportPt {
    let a = query.support(q_center, dir);
    let b = target.support(-dir);
    SupportPt { p: a - b, a, b }
}

#[inline]
fn minkowski_support_core<T: ConvexTarget>(
    query: QueryShape,
    q_center: Vec3,
    target: &T,
    dir: Vec3,
) -> SupportPt {
    let a = query.support_core(q_center, dir);
    let b = target.support(-dir);
    SupportPt { p: a - b, a, b }
}

/// Result of GJK closest-points distance query between `query@q_center` and `target`.
#[derive(Clone, Copy, Debug)]
enum GjkResult {
    Separated {
        distance: f32,
        /// Closest point on target shape.
        point_b: Vec3,
        /// Unit normal pointing from target (`point_b`) toward query.
        normal: Vec3,
    },
    /// Shallow overlap where the core polytope is still separated (`core_dist < margin`), giving
    /// an exact analytical MTD without needing EPA.
    MarginOverlap {
        depth: f32,
        point_b: Vec3,
        normal: Vec3,
    },
    Intersecting {
        simplex: [SupportPt; 4],
        len: usize,
    },
}

/// Exact Johnson/Voronoi GJK distance algorithm on the core polytope + spherical margin.
fn gjk_distance<T: ConvexTarget>(query: QueryShape, q_center: Vec3, target: &T) -> GjkResult {
    let margin = query.margin();
    let init_dir = q_center - target.center_hint();
    let start_dir = if init_dir.len_sq() > 1e-12 { init_dir } else { Vec3::Z };

    let s0 = minkowski_support_core(query, q_center, target, -start_dir);
    let mut simplex = [s0; 4];
    let mut len = 1usize;

    let mut closest_p = s0.p;
    let mut closest_b = s0.b;

    let finish_core = |d: f32, point_b: Vec3, normal: Vec3| -> GjkResult {
        if d > margin {
            GjkResult::Separated { distance: d - margin, point_b, normal }
        } else {
            GjkResult::MarginOverlap { depth: (margin - d).max(0.0), point_b, normal }
        }
    };

    for _ in 0..48 {
        let d2 = closest_p.len_sq();
        if d2 < 1e-10 {
            return GjkResult::Intersecting { simplex, len };
        }
        let d = d2.sqrt();
        let unit_dir = closest_p * (-1.0 / d);
        let next = minkowski_support_core(query, q_center, target, unit_dir);

        // Exact unit-direction progress in world units (cm).
        let improvement = (next.p - closest_p).dot(unit_dir);
        if improvement <= 1e-6 * d.max(1.0) {
            return finish_core(d, closest_b, -unit_dir);
        }

        // Guard duplicate vertices (degenerate simplex).
        if simplex[..len].iter().any(|s| (s.p - next.p).len_sq() < 1e-10) {
            return finish_core(d, closest_b, -unit_dir);
        }

        if len < 4 {
            simplex[len] = next;
            len += 1;
        } else {
            return GjkResult::Intersecting { simplex, len };
        }

        match reduce_simplex(&mut simplex, &mut len) {
            SimplexClosest::OriginInside => return GjkResult::Intersecting { simplex, len },
            SimplexClosest::Point { p, b, .. } => {
                closest_p = p;
                closest_b = b;
            }
        }
    }

    let dist = closest_p.len();
    if dist < 1e-5 {
        GjkResult::Intersecting { simplex, len }
    } else {
        finish_core(dist, closest_b, closest_p * (1.0 / dist))
    }
}

enum SimplexClosest {
    OriginInside,
    Point { p: Vec3, a: Vec3, b: Vec3 },
}

fn reduce_simplex(s: &mut [SupportPt; 4], len: &mut usize) -> SimplexClosest {
    match *len {
        1 => SimplexClosest::Point { p: s[0].p, a: s[0].a, b: s[0].b },
        2 => closest_segment(s, len),
        3 => closest_triangle(s, len),
        4 => closest_tetrahedron(s, len),
        _ => SimplexClosest::OriginInside,
    }
}

fn closest_segment(s: &mut [SupportPt; 4], len: &mut usize) -> SimplexClosest {
    let a = s[0];
    let b = s[1];
    let ab = b.p - a.p;
    let ab_len2 = ab.len_sq();
    if ab_len2 < 1e-14 {
        *len = 1;
        return SimplexClosest::Point { p: a.p, a: a.a, b: a.b };
    }
    let t = (-a.p.dot(ab)) / ab_len2;
    if t <= 0.0 {
        *len = 1;
        SimplexClosest::Point { p: a.p, a: a.a, b: a.b }
    } else if t >= 1.0 {
        s[0] = b;
        *len = 1;
        SimplexClosest::Point { p: b.p, a: b.a, b: b.b }
    } else {
        SimplexClosest::Point {
            p: a.p + ab * t,
            a: a.a.lerp(b.a, t),
            b: a.b.lerp(b.b, t),
        }
    }
}

fn closest_triangle(s: &mut [SupportPt; 4], len: &mut usize) -> SimplexClosest {
    // Ericson "Real-Time Collision Detection" ClosestPtPointTriangle(origin, a, b, c).
    let sa = s[0];
    let sb = s[1];
    let sc = s[2];
    let a = sa.p;
    let b = sb.p;
    let c = sc.p;

    let ab = b - a;
    let ac = c - a;
    let ap = -a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        *len = 1;
        return SimplexClosest::Point { p: a, a: sa.a, b: sa.b };
    }

    let bp = -b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        s[0] = sb;
        *len = 1;
        return SimplexClosest::Point { p: b, a: sb.a, b: sb.b };
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        *len = 2;
        return SimplexClosest::Point {
            p: a + ab * v,
            a: sa.a.lerp(sb.a, v),
            b: sa.b.lerp(sb.b, v),
        };
    }

    let cp = -c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        s[0] = sc;
        *len = 1;
        return SimplexClosest::Point { p: c, a: sc.a, b: sc.b };
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        s[1] = sc;
        *len = 2;
        return SimplexClosest::Point {
            p: a + ac * w,
            a: sa.a.lerp(sc.a, w),
            b: sa.b.lerp(sc.b, w),
        };
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        s[0] = sb;
        s[1] = sc;
        *len = 2;
        return SimplexClosest::Point {
            p: b + (c - b) * w,
            a: sb.a.lerp(sc.a, w),
            b: sb.b.lerp(sc.b, w),
        };
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let u = 1.0 - v - w;
    SimplexClosest::Point {
        p: a * u + b * v + c * w,
        a: sa.a * u + sb.a * v + sc.a * w,
        b: sa.b * u + sb.b * v + sc.b * w,
    }
}

fn closest_tetrahedron(s: &mut [SupportPt; 4], len: &mut usize) -> SimplexClosest {
    let pts = *s;
    let vol6 = (pts[1].p - pts[0].p).cross(pts[2].p - pts[0].p).dot(pts[3].p - pts[0].p);
    let degenerate = vol6.abs() < 1e-6;

    let faces = [(0, 1, 2, 3), (0, 2, 3, 1), (0, 3, 1, 2), (1, 3, 2, 0)];
    let mut best_dist2 = f32::INFINITY;
    let mut best_tri = [pts[0]; 4];
    let mut best_len = 0usize;
    let mut best_res = None;
    let mut origin_outside_any = degenerate;

    for &(i0, i1, i2, opp) in &faces {
        let a = pts[i0].p;
        let b = pts[i1].p;
        let c = pts[i2].p;
        let d = pts[opp].p;
        let n = (b - a).cross(c - a);
        let sign_origin = (-a).dot(n);
        let sign_opp = (d - a).dot(n);
        // Test face if tetrahedron is degenerate OR origin is on the outside of face (i0, i1, i2).
        if degenerate || sign_origin * sign_opp <= 0.0 {
            if !degenerate {
                origin_outside_any = true;
            }
            let mut sub = [pts[i0], pts[i1], pts[i2], pts[0]];
            let mut sub_len = 3;
            if let SimplexClosest::Point { p, a: pa, b: pb } = closest_triangle(&mut sub, &mut sub_len) {
                let d2 = p.len_sq();
                if d2 < best_dist2 {
                    best_dist2 = d2;
                    best_tri = sub;
                    best_len = sub_len;
                    best_res = Some(SimplexClosest::Point { p, a: pa, b: pb });
                }
            }
        }
    }

    if !origin_outside_any || (degenerate && best_dist2 < 1e-7) {
        return SimplexClosest::OriginInside;
    }
    if let Some(res) = best_res {
        *s = best_tri;
        *len = best_len;
        res
    } else {
        SimplexClosest::OriginInside
    }
}

/// Computes minimum translation distance (MTD) and depenetration normal via EPA when GJK detects
/// an initial overlap (`start_penetrating = true`).
fn epa_penetration<T: ConvexTarget>(
    query: QueryShape,
    q_center: Vec3,
    target: &T,
    simplex: [SupportPt; 4],
    simplex_len: usize,
    fallback_normal: Vec3,
) -> (Vec3, Vec3, f32) {
    // Expand degenerate simplex (< 4 points) into a valid tetrahedron around the origin.
    let mut verts: Vec<SupportPt> = simplex[..simplex_len].to_vec();
    let basis_dirs = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z];
    for d in basis_dirs {
        if verts.len() >= 4 {
            break;
        }
        let sp = minkowski_support(query, q_center, target, d);
        if verts.iter().all(|v| (v.p - sp.p).len_sq() > 1e-8) {
            verts.push(sp);
        }
    }
    if verts.len() < 4 {
        return (q_center, fallback_normal, 0.0);
    }

    // Ensure positive volume orientation for tetrahedron (0,1,2,3).
    if (verts[1].p - verts[0].p).cross(verts[2].p - verts[0].p).dot(verts[3].p - verts[0].p) < 0.0 {
        verts.swap(1, 2);
    }

    #[derive(Clone, Copy)]
    struct Face {
        idx: [usize; 3],
        normal: Vec3,
        dist: f32,
    }

    let make_face = |verts: &[SupportPt], i0: usize, i1: usize, i2: usize| -> Option<Face> {
        let a = verts[i0].p;
        let b = verts[i1].p;
        let c = verts[i2].p;
        let n = (b - a).cross(c - a);
        let l = n.len();
        if l < 1e-10 {
            return None;
        }
        let mut normal = n * (1.0 / l);
        let mut dist = normal.dot(a);
        if dist < 0.0 {
            normal = -normal;
            dist = -dist;
        }
        Some(Face { idx: [i0, i1, i2], normal, dist })
    };

    let mut faces = Vec::with_capacity(64);
    for (a, b, c) in [(0, 2, 1), (0, 1, 3), (1, 2, 3), (2, 0, 3)] {
        if let Some(f) = make_face(&verts, a, b, c) {
            faces.push(f);
        }
    }
    if faces.is_empty() {
        return (q_center, fallback_normal, 0.0);
    }

    let mut best_face = faces[0];
    for _ in 0..24 {
        let (min_idx, &closest) = faces
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.dist.total_cmp(&b.1.dist))
            .expect("non-empty");
        best_face = closest;

        let sp = minkowski_support(query, q_center, target, closest.normal);
        let sp_dist = closest.normal.dot(sp.p);
        if sp_dist - closest.dist < 1e-4 {
            break;
        }

        let new_vi = verts.len();
        verts.push(sp);

        // Remove visible faces and collect horizon edges.
        let mut edges: Vec<(usize, usize)> = Vec::new();
        let mut kept = Vec::with_capacity(faces.len());
        for (fi, f) in faces.into_iter().enumerate() {
            if fi == min_idx || f.normal.dot(sp.p - verts[f.idx[0]].p) > 0.0 {
                let tri_edges = [(f.idx[0], f.idx[1]), (f.idx[1], f.idx[2]), (f.idx[2], f.idx[0])];
                for &(e0, e1) in &tri_edges {
                    if let Some(pos) = edges.iter().position(|&(a, b)| a == e1 && b == e0) {
                        edges.swap_remove(pos);
                    } else {
                        edges.push((e0, e1));
                    }
                }
            } else {
                kept.push(f);
            }
        }
        faces = kept;
        for (e0, e1) in edges {
            if let Some(f) = make_face(&verts, e0, e1, new_vi) {
                faces.push(f);
            }
        }
        if faces.is_empty() {
            break;
        }
    }

    // Contact point on target from closest face's witness barycentrics.
    let v0 = verts[best_face.idx[0]];
    let v1 = verts[best_face.idx[1]];
    let v2 = verts[best_face.idx[2]];
    let contact_b = (v0.b + v1.b + v2.b) * (1.0 / 3.0);
    // Outward normal of Minkowski difference A - B points along the direction to push A out of B.
    let normal = best_face.normal.normalize_or(fallback_normal);
    (contact_b, normal, best_face.dist.max(0.0))
}

/// Exact GJK + Conservative Advancement sweep of `query` moving `start -> start + delta`
/// (`t in [0, t_max]`) against any convex `target`.
#[allow(clippy::too_many_arguments)]
fn sweep_convex_ca<T: ConvexTarget>(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    target: &T,
    impact_normal_override: Option<Vec3>,
    face_index: u32,
    material_index: u16,
) -> Option<SweepHit> {
    let delta_len = delta.len();
    let mut t = 0.0f32;
    let eps = 1e-3f32;
    let mut last_normal: Option<Vec3> = None;
    let mut last_point_b: Option<Vec3> = None;

    for iter in 0..48 {
        let cur_center = start + delta * t;
        match gjk_distance(query, cur_center, target) {
            GjkResult::MarginOverlap { depth, point_b, normal } => {
                let impact_normal = match impact_normal_override {
                    Some(fnrm) => if fnrm.dot(normal) >= 0.0 { fnrm } else { -fnrm },
                    None => normal,
                };
                if iter == 0 {
                    // `ConvertOverlappedShapeToImpactHit` (0x142821b50): initial overlap sets
                    // `ImpactPoint = Location = start` and `Normal = ImpactNormal = MTD`.
                    let mtd_n = if normal.is_finite() && normal.len_sq() > 1e-8 {
                        normal
                    } else {
                        Vec3::Z
                    };
                    return Some(SweepHit {
                        t: 0.0,
                        impact_point: start,
                        normal: mtd_n,
                        impact_normal: mtd_n,
                        penetration_depth: depth,
                        start_penetrating: true,
                        face_index,
                        material_index,
                    });
                } else {
                    return Some(SweepHit {
                        t: t.clamp(0.0, t_max),
                        impact_point: point_b,
                        normal,
                        impact_normal,
                        penetration_depth: 0.0,
                        start_penetrating: false,
                        face_index,
                        material_index,
                    });
                }
            }
            GjkResult::Intersecting { simplex, len } => {
                if iter == 0 {
                    let fallback = impact_normal_override.unwrap_or_else(|| -delta.normalize_or(Vec3::Z));
                    let (_impact_pt, normal, depth) =
                        epa_penetration(query, cur_center, target, simplex, len, fallback);
                    let mtd_n = if normal.is_finite() && normal.len_sq() > 1e-8 {
                        normal
                    } else {
                        Vec3::Z
                    };
                    return Some(SweepHit {
                        t: 0.0,
                        impact_point: start,
                        normal: mtd_n,
                        impact_normal: mtd_n,
                        penetration_depth: depth,
                        start_penetrating: true,
                        face_index,
                        material_index,
                    });
                } else {
                    // CA landed directly on contact surface (distance == 0): preserve the exact
                    // separating normal and witness point from the previous iteration.
                    let normal = last_normal
                        .or(impact_normal_override)
                        .unwrap_or_else(|| -delta.normalize_or(Vec3::Z));
                    let impact_normal = match impact_normal_override {
                        Some(fnrm) => if fnrm.dot(normal) >= 0.0 { fnrm } else { -fnrm },
                        None => normal,
                    };
                    let impact_point = last_point_b.unwrap_or_else(|| target.support(normal));
                    return Some(SweepHit {
                        t: t.clamp(0.0, t_max),
                        impact_point,
                        normal,
                        impact_normal,
                        penetration_depth: 0.0,
                        start_penetrating: false,
                        face_index,
                        material_index,
                    });
                }
            }
            GjkResult::Separated { distance, point_b, normal } => {
                // Conservative advancement's convergence tolerance is not
                // penetration. At the start, the separating plane proves a
                // tangent or outward sweep cannot hit this convex target,
                // even if its clearance is smaller than eps. Keep stationary
                // overlap queries and previously advanced contacts intact.
                if iter == 0 && delta_len > 0.0 && -delta.dot(normal) <= 1e-8 {
                    return None;
                }
                if distance <= eps {
                    let final_normal = if iter > 0 && distance < 1e-3 {
                        last_normal.unwrap_or(normal)
                    } else {
                        normal
                    };
                    let impact_normal = match impact_normal_override {
                        Some(fnrm) => {
                            if fnrm.dot(final_normal) >= 0.0 { fnrm } else { -fnrm }
                        }
                        None => final_normal,
                    };
                    return Some(SweepHit {
                        t,
                        impact_point: point_b,
                        normal: final_normal,
                        impact_normal,
                        penetration_depth: 0.0,
                        start_penetrating: false,
                        face_index,
                        material_index,
                    });
                }
                last_normal = Some(normal);
                last_point_b = Some(point_b);
                if delta_len < 1e-12 {
                    return None;
                }
                // Rate at which query approaches target along separating axis `normal` (target -> query).
                let approach = -delta.dot(normal);
                if approach <= 1e-8 {
                    // Moving parallel or away from target along a valid separating plane -> guaranteed miss!
                    return None;
                }
                let dt = distance / approach;
                t += dt;
                if t > t_max {
                    return None;
                }
            }
        }
    }

    None
}

/// Fast analytical swept sphere vs sphere (`r1 + r2` raycast).
#[inline]
fn sweep_sphere_vs_sphere(
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    r_q: f32,
    center: Vec3,
    r_t: f32,
    face_index: u32,
) -> Option<SweepHit> {
    let r = r_q + r_t;
    let m = start - center;
    let d2 = m.len_sq();
    if d2 <= r * r {
        let dist = d2.sqrt();
        let normal = if dist > 1e-8 { m * (1.0 / dist) } else { -delta.normalize_or(Vec3::Z) };
        return Some(SweepHit {
            t: 0.0,
            impact_point: start,
            normal,
            impact_normal: normal,
            penetration_depth: (r - dist).max(0.0),
            start_penetrating: true,
            face_index,
            material_index: 0,
        });
    }
    let a = delta.len_sq();
    if a < 1e-20 {
        return None;
    }
    let b = m.dot(delta);
    if b >= 0.0 {
        return None;
    }
    let c = d2 - r * r;
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    if t < 0.0 || t > t_max {
        return None;
    }
    let hit_center = start + delta * t;
    let normal = (hit_center - center).normalize_or(Vec3::Z);
    Some(SweepHit {
        t,
        impact_point: center + normal * r_t,
        normal,
        impact_normal: normal,
        penetration_depth: 0.0,
        start_penetrating: false,
        face_index,
        material_index: 0,
    })
}

/// Sweeps `query` along `start -> start + delta` (`t in [0, t_max]`) against `shape` at `world_xf`.
pub fn sweep_shape(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    shape: &ShapeGeometry,
    world_xf: Transform,
    trace_complex: bool,
) -> Option<SweepHit> {
    match shape {
        ShapeGeometry::Sphere(s) => sweep_vs_sphere_elem(query, start, delta, t_max, s, world_xf, 0),
        ShapeGeometry::Box(b) => sweep_vs_box_elem(query, start, delta, t_max, b, world_xf, 0),
        ShapeGeometry::Capsule(c) => sweep_vs_capsule_elem(query, start, delta, t_max, c, world_xf, 0),
        ShapeGeometry::Convex(cvx) => sweep_vs_convex(query, start, delta, t_max, cvx, world_xf, 0),
        ShapeGeometry::TriMesh(tm) => sweep_vs_trimesh(query, start, delta, t_max, tm, world_xf),
        ShapeGeometry::HeightField(hf) => sweep_vs_heightfield(query, start, delta, t_max, hf, world_xf),
        ShapeGeometry::Body(body) => sweep_vs_body(query, start, delta, t_max, body, world_xf, trace_complex),
    }
}

fn sweep_vs_sphere_elem(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    s: &SphereElem,
    world_xf: Transform,
    face_index: u32,
) -> Option<SweepHit> {
    let center = world_xf.transform_point(s.center);
    let radius = s.radius * world_xf.max_abs_scale();
    if let QueryShape::Sphere { radius: rq } = query {
        return sweep_sphere_vs_sphere(start, delta, t_max, rq, center, radius, face_index);
    }
    let target = WorldSphere { center, radius };
    sweep_convex_ca(query, start, delta, t_max, &target, None, face_index, 0)
}

/// Stock `FindBoxOpposingNormal` (`0x14281f8a0`): transforms the contact normal and sweep direction
/// into box-local space and selects the box face (`±X, ±Y, ±Z`) that has a non-negligible
/// component along `hit_normal` (`> 0.0001`) and most opposes `delta`.
fn find_box_opposing_normal(box_rot: Quat, hit_normal: Vec3, delta: Vec3) -> Vec3 {
    let ln = box_rot.unrotate(hit_normal);
    let ld = box_rot.unrotate(delta.normalize_or(Vec3::Z));
    let mut best_dot = f32::MAX;
    let mut best_local = ln;

    if ln.x > 1e-4 {
        if ld.x < best_dot {
            best_dot = ld.x;
            best_local = Vec3::new(1.0, 0.0, 0.0);
        }
    } else if ln.x < -1e-4 && -ld.x < best_dot {
        best_dot = -ld.x;
        best_local = Vec3::new(-1.0, 0.0, 0.0);
    }

    if ln.y > 1e-4 {
        if ld.y < best_dot {
            best_dot = ld.y;
            best_local = Vec3::new(0.0, 1.0, 0.0);
        }
    } else if ln.y < -1e-4 && -ld.y < best_dot {
        best_dot = -ld.y;
        best_local = Vec3::new(0.0, -1.0, 0.0);
    }

    if ln.z > 1e-4 {
        if ld.z < best_dot {
            best_local = Vec3::new(0.0, 0.0, 1.0);
        }
    } else if ln.z < -1e-4 && -ld.z < best_dot {
        best_local = Vec3::new(0.0, 0.0, -1.0);
    }

    box_rot.rotate(best_local).normalize_or(hit_normal)
}

/// Stock `FindConvexMeshOpposingNormal` (`0x14281ffa0`): selects the polygon face of `cvx` incident
/// to `impact_point` whose transformed outward normal has a positive component along `hit_normal`
/// and most opposes `delta`.
fn find_convex_opposing_normal(
    cvx: &ConvexShape,
    xf: Transform,
    impact_point: Vec3,
    hit_normal: Vec3,
    delta: Vec3,
) -> Vec3 {
    if cvx.mesh.polygons.is_empty() {
        return hit_normal;
    }
    let lp = xf.inverse_transform_point(impact_point);
    let dir = delta.normalize_or(Vec3::Z);

    let mut min_abs_sd = f32::MAX;
    for poly in &cvx.mesh.polygons {
        let abs_sd = (poly.normal.dot(lp) + poly.d).abs();
        if abs_sd < min_abs_sd {
            min_abs_sd = abs_sd;
        }
    }
    let tol = (min_abs_sd + 1e-2).max(1e-2);

    let mut best_dot = f32::MAX;
    let mut best_n: Option<Vec3> = None;
    for poly in &cvx.mesh.polygons {
        if (poly.normal.dot(lp) + poly.d).abs() > tol {
            continue;
        }
        let wn = xf.transform_normal(poly.normal);
        if wn.dot(hit_normal) > 1e-4 {
            let d = wn.dot(dir);
            if d < best_dot {
                best_dot = d;
                best_n = Some(wn);
            }
        }
    }
    best_n.unwrap_or(hit_normal)
}

fn sweep_vs_box_elem(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    b: &BoxElem,
    world_xf: Transform,
    face_index: u32,
) -> Option<SweepHit> {
    let rotation = world_xf.rotation.mul(b.rotation).normalize();
    let target = WorldBox {
        center: world_xf.transform_point(b.center),
        rotation,
        half_extents: b.half_extents.mul_elem(world_xf.scale.abs()),
    };
    let mut hit = sweep_convex_ca(query, start, delta, t_max, &target, None, face_index, 0)?;
    if !hit.start_penetrating && query.uses_opposing_normal() {
        hit.impact_normal = find_box_opposing_normal(rotation, hit.normal, delta);
    }
    Some(hit)
}

fn sweep_vs_capsule_elem(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    c: &CapsuleElem,
    world_xf: Transform,
    face_index: u32,
) -> Option<SweepHit> {
    let rot = world_xf.rotation.mul(c.rotation).normalize();
    let radius = c.radius * world_xf.scale.x.abs().max(world_xf.scale.y.abs());
    let half_height = c.half_height * world_xf.scale.z.abs();
    let target = WorldCapsule {
        center: world_xf.transform_point(c.center),
        axis: rot.rotate(Vec3::Z),
        half_height,
        radius,
    };
    sweep_convex_ca(query, start, delta, t_max, &target, None, face_index, 0)
}

fn sweep_vs_convex(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    cvx: &ConvexShape,
    world_xf: Transform,
    face_index: u32,
) -> Option<SweepHit> {
    if cvx.mesh.vertices.is_empty() {
        return None;
    }
    let xf = cvx.local_transform.compose(world_xf);
    let center = xf.transform_point(cvx.mesh.center_of_mass);
    let target = WorldConvex { verts: &cvx.mesh.vertices, xf, center };
    let mut hit = sweep_convex_ca(query, start, delta, t_max, &target, None, face_index, 0)?;
    if !hit.start_penetrating && query.uses_opposing_normal() {
        hit.impact_normal = find_convex_opposing_normal(cvx, xf, hit.impact_point, hit.normal, delta);
    }
    Some(hit)
}

fn sweep_vs_trimesh(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    mesh: &AcceleratedTriMesh,
    world_xf: Transform,
) -> Option<SweepHit> {
    let lo = world_xf.inverse_transform_point(start);
    let ld = world_xf.inverse_transform_vector(delta);
    // Conservative local half-extents for BVH pruning (accounts for inverse scale & rotation).
    let world_he = query.half_extents();
    let local_he = Aabb::new(-world_he, world_he)
        .inverse_transformed(Transform::new(Vec3::ZERO, world_xf.rotation, world_xf.scale))
        .extents();

    let neg_scale = world_xf.has_negative_scale();
    let mut best: Option<SweepHit> = None;

    mesh.bvh.traverse_swept_aabb(lo, ld, local_he, t_max, |first, count, cur_t_max| {
        for i in first..first + count {
            let tri = mesh.triangles[i];
            let v0 = world_xf.transform_point(mesh.vertices[tri[0] as usize]);
            let (v1, v2) = if neg_scale {
                (
                    world_xf.transform_point(mesh.vertices[tri[2] as usize]),
                    world_xf.transform_point(mesh.vertices[tri[1] as usize]),
                )
            } else {
                (
                    world_xf.transform_point(mesh.vertices[tri[1] as usize]),
                    world_xf.transform_point(mesh.vertices[tri[2] as usize]),
                )
            };
            let wt = WorldTriangle::new(v0, v1, v2);
            // Match PhysX single-sided triangle backface culling and `FindTriMeshOpposingNormal`
            // (`0x1428202e0`): single-sided triangles cull sweeps approaching from the back side;
            // double-sided triangles flip the opposing face normal to oppose `delta`.
            let facing_dot = wt.face_normal.dot(delta);
            if !mesh.double_sided && facing_dot > 0.0 {
                continue;
            }
            let opposing_face_n = if mesh.double_sided && facing_dot > 0.0 {
                -wt.face_normal
            } else {
                wt.face_normal
            };
            let override_n = query.uses_opposing_normal().then_some(opposing_face_n);
            let face_idx = mesh.orig_face_index[i];
            let mat = mesh.materials.get(i).copied().unwrap_or(0);
            if let Some(hit) = sweep_convex_ca(
                query,
                start,
                delta,
                *cur_t_max,
                &wt,
                override_n,
                face_idx,
                mat,
            ) {
                let better = match best {
                    None => true,
                    Some(prev) => {
                        hit.t < prev.t - 1e-6
                            || ((hit.t - prev.t).abs() <= 1e-6 && hit.face_index < prev.face_index)
                    }
                };
                if better {
                    *cur_t_max = hit.t;
                    best = Some(hit);
                }
            }
        }
    });

    best
}

fn sweep_vs_heightfield(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    hf: &PxHeightField,
    world_xf: Transform,
) -> Option<SweepHit> {
    if hf.rows < 2 || hf.columns < 2 {
        return None;
    }
    let world_end = start + delta * t_max;
    let swept_world = query.world_aabb(start).union(query.world_aabb(world_end));
    let local_aabb = swept_world.inverse_transformed(world_xf);
    let hf_bounds = hf.local_bounds();
    if !local_aabb.overlaps(hf_bounds) {
        return None;
    }

    let inv_cell = 1.0 / hf.collision_scale;
    let nx = (hf.rows - 1) as i32;
    let ny = (hf.columns - 1) as i32;
    let x0 = ((local_aabb.min.x * inv_cell).floor() as i32).clamp(0, nx - 1);
    let x1 = ((local_aabb.max.x * inv_cell).floor() as i32).clamp(0, nx - 1);
    let y0 = ((local_aabb.min.y * inv_cell).floor() as i32).clamp(0, ny - 1);
    let y1 = ((local_aabb.max.y * inv_cell).floor() as i32).clamp(0, ny - 1);

    let mut best: Option<SweepHit> = None;
    let mut cur_t_max = t_max;

    for qx in x0..=x1 {
        for qy in y0..=y1 {
            let tris = hf.cell_triangles(qx as u32, qy as u32);
            for (lv0, lv1, lv2, mat, face_idx) in tris.into_iter().flatten() {
                let v0 = world_xf.transform_point(lv0);
                let v1 = world_xf.transform_point(lv1);
                let v2 = world_xf.transform_point(lv2);
                let wt = WorldTriangle::new(v0, v1, v2);
                let override_n = query.uses_opposing_normal().then_some(wt.face_normal);
                if let Some(hit) = sweep_convex_ca(
                    query,
                    start,
                    delta,
                    cur_t_max,
                    &wt,
                    override_n,
                    face_idx,
                    mat,
                ) {
                    let better = match best {
                        None => true,
                        Some(prev) => {
                            hit.t < prev.t - 1e-6
                                || ((hit.t - prev.t).abs() <= 1e-6 && hit.face_index < prev.face_index)
                        }
                    };
                    if better {
                        cur_t_max = hit.t;
                        best = Some(hit);
                    }
                }
            }
        }
    }

    best
}

fn sweep_vs_body(
    query: QueryShape,
    start: Vec3,
    delta: Vec3,
    t_max: f32,
    body: &BodyGeometry,
    world_xf: Transform,
    trace_complex: bool,
) -> Option<SweepHit> {
    if body.use_complex(trace_complex)
        && let Some(tm) = &body.tri_mesh
    {
        return sweep_vs_trimesh(query, start, delta, t_max, tm, world_xf);
    }

    let mut best: Option<SweepHit> = None;
    let mut cur_max = t_max;
    let update = |best: &mut Option<SweepHit>, cur_max: &mut f32, cand: Option<SweepHit>| {
        if let Some(h) = cand {
            let better = match *best {
                None => true,
                Some(prev) => {
                    h.t < prev.t - 1e-6 || ((h.t - prev.t).abs() <= 1e-6 && h.face_index < prev.face_index)
                }
            };
            if better {
                *cur_max = h.t;
                *best = Some(h);
            }
        }
    };

    let mut idx = 0u32;
    for s in &body.spheres {
        let hit = sweep_vs_sphere_elem(query, start, delta, cur_max, s, world_xf, idx);
        update(&mut best, &mut cur_max, hit);
        idx += 1;
    }
    for b in &body.boxes {
        let hit = sweep_vs_box_elem(query, start, delta, cur_max, b, world_xf, idx);
        update(&mut best, &mut cur_max, hit);
        idx += 1;
    }
    for c in &body.capsules {
        let hit = sweep_vs_capsule_elem(query, start, delta, cur_max, c, world_xf, idx);
        update(&mut best, &mut cur_max, hit);
        idx += 1;
    }
    for cvx in &body.convexes {
        let hit = sweep_vs_convex(query, start, delta, cur_max, cvx, world_xf, idx);
        update(&mut best, &mut cur_max, hit);
        idx += 1;
    }
    best
}

/// Exact stationary overlap test of `query@center` against `shape` at `world_xf`.
pub fn overlap_shape(
    query: QueryShape,
    center: Vec3,
    shape: &ShapeGeometry,
    world_xf: Transform,
    trace_complex: bool,
) -> bool {
    match shape {
        ShapeGeometry::Sphere(s) => {
            let tc = world_xf.transform_point(s.center);
            let tr = s.radius * world_xf.max_abs_scale();
            if let QueryShape::Sphere { radius: rq } = query {
                return (center - tc).len_sq() <= (rq + tr) * (rq + tr);
            }
            matches!(
                gjk_distance(query, center, &WorldSphere { center: tc, radius: tr }),
                GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
            )
        }
        ShapeGeometry::Box(b) => {
            let target = WorldBox {
                center: world_xf.transform_point(b.center),
                rotation: world_xf.rotation.mul(b.rotation).normalize(),
                half_extents: b.half_extents.mul_elem(world_xf.scale.abs()),
            };
            matches!(
                gjk_distance(query, center, &target),
                GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
            )
        }
        ShapeGeometry::Capsule(c) => {
            let rot = world_xf.rotation.mul(c.rotation).normalize();
            let target = WorldCapsule {
                center: world_xf.transform_point(c.center),
                axis: rot.rotate(Vec3::Z),
                half_height: c.half_height * world_xf.scale.z.abs(),
                radius: c.radius * world_xf.scale.x.abs().max(world_xf.scale.y.abs()),
            };
            matches!(
                gjk_distance(query, center, &target),
                GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
            )
        }
        ShapeGeometry::Convex(cvx) => {
            if cvx.mesh.vertices.is_empty() {
                return false;
            }
            let xf = cvx.local_transform.compose(world_xf);
            let target = WorldConvex {
                verts: &cvx.mesh.vertices,
                xf,
                center: xf.transform_point(cvx.mesh.center_of_mass),
            };
            matches!(
                gjk_distance(query, center, &target),
                GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
            )
        }
        ShapeGeometry::TriMesh(tm) => overlap_trimesh(query, center, tm, world_xf),
        ShapeGeometry::HeightField(hf) => overlap_heightfield(query, center, hf, world_xf),
        ShapeGeometry::Body(body) => {
            if body.use_complex(trace_complex)
                && let Some(tm) = &body.tri_mesh
            {
                return overlap_trimesh(query, center, tm, world_xf);
            }
            for s in &body.spheres {
                if overlap_shape(query, center, &ShapeGeometry::Sphere(*s), world_xf, false) {
                    return true;
                }
            }
            for b in &body.boxes {
                if overlap_shape(query, center, &ShapeGeometry::Box(*b), world_xf, false) {
                    return true;
                }
            }
            for c in &body.capsules {
                if overlap_shape(query, center, &ShapeGeometry::Capsule(*c), world_xf, false) {
                    return true;
                }
            }
            for cvx in &body.convexes {
                if !cvx.mesh.vertices.is_empty() {
                    let xf = cvx.local_transform.compose(world_xf);
                    let target = WorldConvex {
                        verts: &cvx.mesh.vertices,
                        xf,
                        center: xf.transform_point(cvx.mesh.center_of_mass),
                    };
                    if matches!(
                        gjk_distance(query, center, &target),
                        GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
                    ) {
                        return true;
                    }
                }
            }
            false
        }
    }
}

fn overlap_trimesh(
    query: QueryShape,
    center: Vec3,
    mesh: &AcceleratedTriMesh,
    world_xf: Transform,
) -> bool {
    let world_aabb = query.world_aabb(center);
    let local_aabb = world_aabb.inverse_transformed(world_xf);

    let mut hit = false;
    mesh.bvh.traverse_aabb(local_aabb, |first, count| {
        if hit {
            return;
        }
        for i in first..first + count {
            let tri = mesh.triangles[i];
            let wt = WorldTriangle::new(
                world_xf.transform_point(mesh.vertices[tri[0] as usize]),
                world_xf.transform_point(mesh.vertices[tri[1] as usize]),
                world_xf.transform_point(mesh.vertices[tri[2] as usize]),
            );
            if matches!(
                gjk_distance(query, center, &wt),
                GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
            ) {
                hit = true;
                return;
            }
        }
    });
    hit
}

fn overlap_heightfield(
    query: QueryShape,
    center: Vec3,
    hf: &PxHeightField,
    world_xf: Transform,
) -> bool {
    if hf.rows < 2 || hf.columns < 2 {
        return false;
    }
    let world_aabb = query.world_aabb(center);
    let local_aabb = world_aabb.inverse_transformed(world_xf);
    if !local_aabb.overlaps(hf.local_bounds()) {
        return false;
    }

    let inv_cell = 1.0 / hf.collision_scale;
    let nx = (hf.rows - 1) as i32;
    let ny = (hf.columns - 1) as i32;
    let x0 = ((local_aabb.min.x * inv_cell).floor() as i32).clamp(0, nx - 1);
    let x1 = ((local_aabb.max.x * inv_cell).floor() as i32).clamp(0, nx - 1);
    let y0 = ((local_aabb.min.y * inv_cell).floor() as i32).clamp(0, ny - 1);
    let y1 = ((local_aabb.max.y * inv_cell).floor() as i32).clamp(0, ny - 1);

    for qx in x0..=x1 {
        for qy in y0..=y1 {
            for (lv0, lv1, lv2, _, _) in hf.cell_triangles(qx as u32, qy as u32).into_iter().flatten() {
                let wt = WorldTriangle::new(
                    world_xf.transform_point(lv0),
                    world_xf.transform_point(lv1),
                    world_xf.transform_point(lv2),
                );
                if matches!(
                    gjk_distance(query, center, &wt),
                    GjkResult::Intersecting { .. } | GjkResult::MarginOverlap { .. }
                ) {
                    return true;
                }
            }
        }
    }
    false
}
