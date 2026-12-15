//! Exact ray intersection routines against every UE 4.5 / PhysX 3.4 collision shape:
//! Sphere, OBB (Box), Capsule (Sphyl), `PxConvexMesh` (half-space clipping), Triangle
//! (Möller-Trumbore), `AcceleratedTriMesh` (internal SAH BVH), and `PxHeightField` (2D DDA).

use crate::geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, ShapeGeometry};
use crate::math::{Aabb, Quat, Transform, Vec3, ray_inv_dir};
use crate::package::{BoxElem, CapsuleElem};
use crate::physx::PxHeightField;

/// Internal ray hit in shape-local or world space before body metadata is attached.
#[derive(Clone, Copy, Debug)]
pub struct LocalHit {
    /// Fraction `t in [0, 1]` along `origin + t * delta`.
    pub t: f32,
    pub point: Vec3,
    pub normal: Vec3,
    pub face_index: u32,
    pub material_index: u16,
    pub start_penetrating: bool,
}

/// Exact ray vs sphere (`origin + t * delta`, `t in [0, t_max]`).
#[inline]
pub fn ray_sphere(origin: Vec3, delta: Vec3, t_max: f32, center: Vec3, radius: f32) -> Option<LocalHit> {
    let m = origin - center;
    let r2 = radius * radius;
    let c = m.len_sq() - r2;
    if c <= 0.0 {
        let normal = m.normalize_or(-delta.normalize_or(Vec3::Z));
        return Some(LocalHit {
            t: 0.0,
            point: origin,
            normal,
            face_index: 0,
            material_index: 0,
            start_penetrating: true,
        });
    }
    let a = delta.len_sq();
    if a < 1e-20 {
        return None;
    }
    let b = m.dot(delta);
    if b > 0.0 {
        return None;
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    if t < 0.0 || t > t_max {
        return None;
    }
    let point = origin + delta * t;
    let normal = (point - center).normalize_or(Vec3::Z);
    Some(LocalHit { t, point, normal, face_index: 0, material_index: 0, start_penetrating: false })
}

/// Exact ray vs axis-aligned box `[-half_extents, +half_extents]`.
pub fn ray_aabb_local(origin: Vec3, delta: Vec3, t_max: f32, half_extents: Vec3) -> Option<LocalHit> {
    // Check start inside box -> start_penetrating with nearest-face MTD normal.
    if origin.x.abs() <= half_extents.x
        && origin.y.abs() <= half_extents.y
        && origin.z.abs() <= half_extents.z
    {
        let dx = half_extents.x - origin.x.abs();
        let dy = half_extents.y - origin.y.abs();
        let dz = half_extents.z - origin.z.abs();
        let normal = if dx <= dy && dx <= dz {
            Vec3::new(if origin.x >= 0.0 { 1.0 } else { -1.0 }, 0.0, 0.0)
        } else if dy <= dz {
            Vec3::new(0.0, if origin.y >= 0.0 { 1.0 } else { -1.0 }, 0.0)
        } else {
            Vec3::new(0.0, 0.0, if origin.z >= 0.0 { 1.0 } else { -1.0 })
        };
        return Some(LocalHit {
            t: 0.0,
            point: origin,
            normal,
            face_index: 0,
            material_index: 0,
            start_penetrating: true,
        });
    }

    let mut tmin = 0.0f32;
    let mut tmax = t_max;
    let mut hit_axis = 0usize;
    let mut hit_sign = 1.0f32;

    for axis in 0..3 {
        let o = origin.axis(axis);
        let d = delta.axis(axis);
        let h = half_extents.axis(axis);
        if d.abs() < 1e-12 {
            if o < -h || o > h {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (-h - o) * inv;
            let mut t2 = (h - o) * inv;
            let mut s = -1.0f32;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
                s = 1.0;
            }
            if t1 > tmin {
                tmin = t1;
                hit_axis = axis;
                hit_sign = s;
            }
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }

    if tmin > t_max {
        return None;
    }
    let normal = match hit_axis {
        0 => Vec3::new(hit_sign, 0.0, 0.0),
        1 => Vec3::new(0.0, hit_sign, 0.0),
        _ => Vec3::new(0.0, 0.0, hit_sign),
    };
    Some(LocalHit {
        t: tmin,
        point: origin + delta * tmin,
        normal,
        face_index: 0,
        material_index: 0,
        start_penetrating: false,
    })
}

/// Exact ray vs oriented box (`BoxElem`).
pub fn ray_obb(origin: Vec3, delta: Vec3, t_max: f32, b: &BoxElem) -> Option<LocalHit> {
    let lo = b.rotation.unrotate(origin - b.center);
    let ld = b.rotation.unrotate(delta);
    let mut hit = ray_aabb_local(lo, ld, t_max, b.half_extents)?;
    hit.point = b.rotation.rotate(hit.point) + b.center;
    hit.normal = b.rotation.rotate(hit.normal).normalize_or(Vec3::Z);
    Some(hit)
}

/// Exact ray vs Z-aligned capsule centered at origin with segment `[(0,0,-hh), (0,0,+hh)]` and `radius`.
pub fn ray_capsule_local(
    origin: Vec3,
    delta: Vec3,
    t_max: f32,
    radius: f32,
    half_height: f32,
) -> Option<LocalHit> {
    // Check if origin starts inside capsule.
    let clamped_z = origin.z.clamp(-half_height, half_height);
    let diff = Vec3::new(origin.x, origin.y, origin.z - clamped_z);
    if diff.len_sq() <= radius * radius {
        let normal = diff.normalize_or(-delta.normalize_or(Vec3::Z));
        return Some(LocalHit {
            t: 0.0,
            point: origin,
            normal,
            face_index: 0,
            material_index: 0,
            start_penetrating: true,
        });
    }

    let mut best: Option<LocalHit> = None;
    let mut cur_max = t_max;

    // 1. Infinite cylinder x^2 + y^2 = r^2 clipped to z in [-half_height, +half_height].
    let a = delta.x * delta.x + delta.y * delta.y;
    let b = origin.x * delta.x + origin.y * delta.y;
    let c = origin.x * origin.x + origin.y * origin.y - radius * radius;
    if a > 1e-16 {
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let t = (-b - disc.sqrt()) / a;
            if t >= 0.0 && t <= cur_max {
                let p = origin + delta * t;
                if p.z >= -half_height && p.z <= half_height {
                    cur_max = t;
                    let normal = Vec3::new(p.x, p.y, 0.0).normalize_or(Vec3::X);
                    best = Some(LocalHit {
                        t,
                        point: p,
                        normal,
                        face_index: 0,
                        material_index: 0,
                        start_penetrating: false,
                    });
                }
            }
        }
    }

    // 2. Top & bottom hemispherical caps.
    for cap_z in [-half_height, half_height] {
        if let Some(h) = ray_sphere(origin, delta, cur_max, Vec3::new(0.0, 0.0, cap_z), radius)
            && !h.start_penetrating
        {
            cur_max = h.t;
            best = Some(h);
        }
    }

    best
}

/// Exact ray vs oriented capsule (`CapsuleElem`).
pub fn ray_capsule(origin: Vec3, delta: Vec3, t_max: f32, cap: &CapsuleElem) -> Option<LocalHit> {
    let lo = cap.rotation.unrotate(origin - cap.center);
    let ld = cap.rotation.unrotate(delta);
    let mut hit = ray_capsule_local(lo, ld, t_max, cap.radius, cap.half_height)?;
    hit.point = cap.rotation.rotate(hit.point) + cap.center;
    hit.normal = cap.rotation.rotate(hit.normal).normalize_or(Vec3::Z);
    Some(hit)
}

/// Exact ray vs cooked `PxConvexMesh` via half-space slab clipping (Cyrus-Beck).
pub fn ray_convex(origin: Vec3, delta: Vec3, t_max: f32, convex: &ConvexShape) -> Option<LocalHit> {
    let lo = convex.local_transform.inverse_transform_point(origin);
    let ld = convex.local_transform.inverse_transform_vector(delta);
    let mesh = &convex.mesh;
    if mesh.polygons.is_empty() {
        return None;
    }

    let mut t_enter = 0.0f32;
    let mut t_exit = t_max;
    let mut enter_normal = Vec3::Z;
    let mut enter_face = 0u32;
    let mut entered = false;
    let mut deepest_sd = f32::NEG_INFINITY;
    let mut deepest_normal = Vec3::Z;
    let mut deepest_face = 0u32;

    for (i, poly) in mesh.polygons.iter().enumerate() {
        let sd = poly.normal.dot(lo) + poly.d;
        let denom = poly.normal.dot(ld);
        if sd > deepest_sd {
            deepest_sd = sd;
            deepest_normal = poly.normal;
            deepest_face = i as u32;
        }
        if denom.abs() < 1e-12 {
            if sd > 1e-5 {
                return None;
            }
        } else {
            let t = -sd / denom;
            if denom < 0.0 {
                // Entering half-space.
                if t > t_enter {
                    t_enter = t;
                    enter_normal = poly.normal;
                    enter_face = i as u32;
                    entered = true;
                }
            } else {
                // Exiting half-space.
                if t < t_exit {
                    t_exit = t;
                }
            }
            if t_enter > t_exit {
                return None;
            }
        }
    }

    if !entered {
        // Ray origin is inside the convex hull.
        let world_n = convex.local_transform.transform_normal(deepest_normal);
        return Some(LocalHit {
            t: 0.0,
            point: origin,
            normal: world_n,
            face_index: deepest_face,
            material_index: 0,
            start_penetrating: true,
        });
    }

    if t_enter < 0.0 || t_enter > t_max {
        return None;
    }
    let local_pt = lo + ld * t_enter;
    Some(LocalHit {
        t: t_enter,
        point: convex.local_transform.transform_point(local_pt),
        normal: convex.local_transform.transform_normal(enter_normal),
        face_index: enter_face,
        material_index: 0,
        start_penetrating: false,
    })
}

/// Exact Möller-Trumbore ray vs triangle (`origin + t * delta`, `t in [0, t_max]`).
/// When `double_sided` is false, backfaces (`dot(delta, normal) > 0`) are culled (matching PhysX).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn ray_triangle(
    origin: Vec3,
    delta: Vec3,
    t_max: f32,
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    double_sided: bool,
    face_index: u32,
    material_index: u16,
) -> Option<LocalHit> {
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let p = delta.cross(e2);
    let det = e1.dot(p);

    if double_sided {
        if det.abs() < 1e-12 {
            return None;
        }
    } else if det < 1e-12 {
        return None;
    }

    let inv_det = 1.0 / det;
    let tvec = origin - v0;
    let u = tvec.dot(p) * inv_det;
    if !(-1e-6..=1.0 + 1e-6).contains(&u) {
        return None;
    }
    let q = tvec.cross(e1);
    let v = delta.dot(q) * inv_det;
    if v < -1e-6 || u + v > 1.0 + 1e-6 {
        return None;
    }
    let t = e2.dot(q) * inv_det;
    if t < 0.0 || t > t_max {
        return None;
    }

    let mut normal = e1.cross(e2).normalize_or(Vec3::Z);
    if double_sided && normal.dot(delta) > 0.0 {
        normal = -normal;
    }
    Some(LocalHit {
        t,
        point: origin + delta * t,
        normal,
        face_index,
        material_index,
        start_penetrating: false,
    })
}

/// Ray vs `AcceleratedTriMesh` in mesh-local space using its internal SAH BVH.
pub fn ray_trimesh_local(
    origin: Vec3,
    delta: Vec3,
    t_max: f32,
    mesh: &AcceleratedTriMesh,
) -> Option<LocalHit> {
    let mut best: Option<LocalHit> = None;
    mesh.bvh.traverse_ray(origin, delta, t_max, |first, count, cur_t_max| {
        for i in first..first + count {
            let tri = mesh.triangles[i];
            let v0 = mesh.vertices[tri[0] as usize];
            let v1 = mesh.vertices[tri[1] as usize];
            let v2 = mesh.vertices[tri[2] as usize];
            let face_idx = mesh.orig_face_index[i];
            let mat = mesh.materials.get(i).copied().unwrap_or(0);
            if let Some(hit) = ray_triangle(origin, delta, *cur_t_max, v0, v1, v2, mesh.double_sided, face_idx, mat) {
                let better = match best {
                    None => true,
                    Some(prev) => {
                        hit.t < prev.t - 1e-7
                            || ((hit.t - prev.t).abs() <= 1e-7 && hit.face_index < prev.face_index)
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

/// Exact ray vs `PxHeightField` in heightfield-local space using 2D Amanatides-Woo DDA grid traversal.
/// Tests only the grid cells crossed by the ray segment (`O(cells crossed)`, zero extra BVH RAM).
pub fn ray_heightfield_local(
    origin: Vec3,
    delta: Vec3,
    t_max: f32,
    hf: &PxHeightField,
) -> Option<LocalHit> {
    if hf.rows < 2 || hf.columns < 2 {
        return None;
    }
    let bounds = hf.local_bounds();
    let inv_dir = ray_inv_dir(delta);

    // Compute exact ray entry/exit interval [t_enter, t_exit] against heightfield local AABB.
    let tx1 = (bounds.min.x - origin.x) * inv_dir.x;
    let tx2 = (bounds.max.x - origin.x) * inv_dir.x;
    let ty1 = (bounds.min.y - origin.y) * inv_dir.y;
    let ty2 = (bounds.max.y - origin.y) * inv_dir.y;
    let tz1 = (bounds.min.z - origin.z) * inv_dir.z;
    let tz2 = (bounds.max.z - origin.z) * inv_dir.z;
    let t_enter = tx1.min(tx2).max(ty1.min(ty2)).max(tz1.min(tz2)).max(0.0);
    let t_exit = tx1.max(tx2).min(ty1.max(ty2)).min(tz1.max(tz2)).min(t_max);
    if t_enter > t_exit {
        return None;
    }

    let cell = hf.collision_scale;
    let inv_cell = 1.0 / cell;
    let nx = (hf.rows - 1) as i32;
    let ny = (hf.columns - 1) as i32;

    let p_start = origin + delta * t_enter;
    let mut qx = ((p_start.x * inv_cell).floor() as i32).clamp(0, nx - 1);
    let mut qy = ((p_start.y * inv_cell).floor() as i32).clamp(0, ny - 1);

    let step_x = if delta.x > 0.0 { 1 } else if delta.x < 0.0 { -1 } else { 0 };
    let step_y = if delta.y > 0.0 { 1 } else if delta.y < 0.0 { -1 } else { 0 };

    let t_delta_x = if step_x != 0 { (cell / delta.x).abs() } else { f32::INFINITY };
    let t_delta_y = if step_y != 0 { (cell / delta.y).abs() } else { f32::INFINITY };

    let mut t_next_x = if step_x > 0 {
        ((qx + 1) as f32 * cell - origin.x) / delta.x
    } else if step_x < 0 {
        (qx as f32 * cell - origin.x) / delta.x
    } else {
        f32::INFINITY
    };
    let mut t_next_y = if step_y > 0 {
        ((qy + 1) as f32 * cell - origin.y) / delta.y
    } else if step_y < 0 {
        (qy as f32 * cell - origin.y) / delta.y
    } else {
        f32::INFINITY
    };

    let mut best: Option<LocalHit> = None;
    let mut cur_t_max = t_exit;
    let max_steps = (nx + ny + 4) as usize;

    for _ in 0..max_steps {
        let tris = hf.cell_triangles(qx as u32, qy as u32);
        for maybe_tri in tris {
            if let Some((v0, v1, v2, mat, face_idx)) = maybe_tri
                && let Some(hit) = ray_triangle(origin, delta, cur_t_max, v0, v1, v2, true, face_idx, mat)
            {
                let better = match best {
                    None => true,
                    Some(prev) => {
                        hit.t < prev.t - 1e-7
                            || ((hit.t - prev.t).abs() <= 1e-7 && hit.face_index < prev.face_index)
                    }
                };
                if better {
                    cur_t_max = hit.t;
                    best = Some(hit);
                }
            }
        }

        // Advance DDA to next cell; early-exit once next cell boundary is past cur_t_max.
        let t_cell_exit = t_next_x.min(t_next_y);
        if t_cell_exit > cur_t_max + 1e-6 || t_cell_exit.is_infinite() {
            break;
        }
        if t_next_x <= t_next_y {
            qx += step_x;
            t_next_x += t_delta_x;
        } else {
            qy += step_y;
            t_next_y += t_delta_y;
        }
        if qx < 0 || qx >= nx || qy < 0 || qy >= ny {
            break;
        }
    }

    best
}

/// Raycasts a world-space ray against any [`ShapeGeometry`] placed at `world_xf`.
pub fn ray_shape(
    origin: Vec3,
    delta: Vec3,
    t_max: f32,
    shape: &ShapeGeometry,
    world_xf: Transform,
    trace_complex: bool,
) -> Option<LocalHit> {
    let lo = world_xf.inverse_transform_point(origin);
    let ld = world_xf.inverse_transform_vector(delta);

    let local_hit = match shape {
        ShapeGeometry::Sphere(s) => ray_sphere(lo, ld, t_max, s.center, s.radius),
        ShapeGeometry::Box(b) => ray_obb(lo, ld, t_max, b),
        ShapeGeometry::Capsule(c) => ray_capsule(lo, ld, t_max, c),
        ShapeGeometry::Convex(cvx) => ray_convex(lo, ld, t_max, cvx),
        ShapeGeometry::TriMesh(tm) => ray_trimesh_local(lo, ld, t_max, tm),
        ShapeGeometry::HeightField(hf) => ray_heightfield_local(lo, ld, t_max, hf),
        ShapeGeometry::Body(body) => ray_body_local(lo, ld, t_max, body, trace_complex),
    }?;

    Some(LocalHit {
        t: local_hit.t,
        point: world_xf.transform_point(local_hit.point),
        normal: world_xf.transform_normal(local_hit.normal),
        face_index: local_hit.face_index,
        material_index: local_hit.material_index,
        start_penetrating: local_hit.start_penetrating,
    })
}

fn ray_body_local(
    lo: Vec3,
    ld: Vec3,
    t_max: f32,
    body: &BodyGeometry,
    trace_complex: bool,
) -> Option<LocalHit> {
    if body.use_complex(trace_complex)
        && let Some(tm) = &body.tri_mesh
    {
        return ray_trimesh_local(lo, ld, t_max, tm);
    }

    let mut best: Option<LocalHit> = None;
    let mut cur_max = t_max;
    let update = |best: &mut Option<LocalHit>, cur_max: &mut f32, cand: Option<LocalHit>, elem_idx: u32| {
        if let Some(mut h) = cand {
            h.face_index = elem_idx;
            let better = match *best {
                None => true,
                Some(prev) => {
                    h.t < prev.t - 1e-7 || ((h.t - prev.t).abs() <= 1e-7 && h.face_index < prev.face_index)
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
        let hit = ray_sphere(lo, ld, cur_max, s.center, s.radius);
        update(&mut best, &mut cur_max, hit, idx);
        idx += 1;
    }
    for b in &body.boxes {
        let hit = ray_obb(lo, ld, cur_max, b);
        update(&mut best, &mut cur_max, hit, idx);
        idx += 1;
    }
    for c in &body.capsules {
        let hit = ray_capsule(lo, ld, cur_max, c);
        update(&mut best, &mut cur_max, hit, idx);
        idx += 1;
    }
    for cvx in &body.convexes {
        let hit = ray_convex(lo, ld, cur_max, cvx);
        update(&mut best, &mut cur_max, hit, idx);
        idx += 1;
    }
    best
}

/// Computes world-space half-extents of a query shape for BVH sweep expansion.
#[inline]
pub fn query_capsule_half_extents(radius: f32, half_height: f32, rotation: Quat) -> Vec3 {
    rotation.rotate(Vec3::Z).abs() * half_height + Vec3::splat(radius)
}

#[inline]
pub fn query_box_half_extents(half_extents: Vec3, rotation: Quat) -> Vec3 {
    let [bx, by, bz] = rotation.basis();
    Vec3::new(
        bx.x.abs() * half_extents.x + by.x.abs() * half_extents.y + bz.x.abs() * half_extents.z,
        bx.y.abs() * half_extents.x + by.y.abs() * half_extents.y + bz.y.abs() * half_extents.z,
        bx.z.abs() * half_extents.x + by.z.abs() * half_extents.y + bz.z.abs() * half_extents.z,
    )
}

/// Computes world-space AABB for a stationary query shape.
#[inline]
pub fn sphere_aabb(center: Vec3, radius: f32) -> Aabb {
    Aabb::from_center_extents(center, Vec3::splat(radius))
}
