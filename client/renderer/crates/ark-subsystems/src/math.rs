//! Shared SIMD-friendly, `#[repr(C)]` math primitives for ASA (UE 5.8.3) and ASE (UE 4.5)
//! drop-in DLL subsystems: `Vec3`, `Quat`, `Transform`, `Mat3x4`, `Aabb`, `Ray`, `Plane`, `Frustum`.

/// 3D single-precision vector (`#[repr(C)]`, 12 bytes, UE `FVector3f` / `FVector` compatible).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: Self = Self { x: 1.0, y: 1.0, z: 1.0 };
    pub const MIN: Self = Self {
        x: f32::NEG_INFINITY,
        y: f32::NEG_INFINITY,
        z: f32::NEG_INFINITY,
    };
    pub const MAX: Self = Self {
        x: f32::INFINITY,
        y: f32::INFINITY,
        z: f32::INFINITY,
    };

    #[inline(always)]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline(always)]
    pub const fn from_array(a: [f32; 3]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            z: a[2],
        }
    }

    #[inline(always)]
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    #[inline(always)]
    pub fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
            z: self.z + rhs.z,
        }
    }

    #[inline(always)]
    pub fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
            z: self.z - rhs.z,
        }
    }

    #[inline(always)]
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            x: self.x * rhs.x,
            y: self.y * rhs.y,
            z: self.z * rhs.z,
        }
    }

    #[inline(always)]
    pub fn scale(self, s: f32) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
            z: self.z * s,
        }
    }

    #[inline(always)]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline(always)]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline(always)]
    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline(always)]
    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }

    #[inline(always)]
    pub fn normalize(self) -> Self {
        let len_sq = self.length_sq();
        if len_sq > 1e-20 {
            let inv = len_sq.sqrt().recip();
            self.scale(inv)
        } else {
            Self::ZERO
        }
    }

    #[inline(always)]
    pub fn min(self, rhs: Self) -> Self {
        Self {
            x: self.x.min(rhs.x),
            y: self.y.min(rhs.y),
            z: self.z.min(rhs.z),
        }
    }

    #[inline(always)]
    pub fn max(self, rhs: Self) -> Self {
        Self {
            x: self.x.max(rhs.x),
            y: self.y.max(rhs.y),
            z: self.z.max(rhs.z),
        }
    }

    #[inline(always)]
    pub fn lerp(self, rhs: Self, t: f32) -> Self {
        Self {
            x: self.x + (rhs.x - self.x) * t,
            y: self.y + (rhs.y - self.y) * t,
            z: self.z + (rhs.z - self.z) * t,
        }
    }

    #[inline(always)]
    pub fn dist_sq(self, rhs: Self) -> f32 {
        self.sub(rhs).length_sq()
    }

    #[inline(always)]
    pub fn abs_diff_max(self, rhs: Self) -> f32 {
        (self.x - rhs.x)
            .abs()
            .max((self.y - rhs.y).abs())
            .max((self.z - rhs.z).abs())
    }
}

/// Unit quaternion (`#[repr(C)]`, 16 bytes, `(x, y, z, w)` matching UE `FQuat4f`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    #[inline(always)]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    #[inline(always)]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn from_axis_angle(axis: Vec3, angle_rad: f32) -> Self {
        let a = axis.normalize();
        let half = 0.5 * angle_rad;
        let (s, c) = half.sin_cos();
        Self {
            x: a.x * s,
            y: a.y * s,
            z: a.z * s,
            w: c,
        }
    }

    #[inline(always)]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w
    }

    #[inline(always)]
    pub fn normalize(self) -> Self {
        let len_sq = self.dot(self);
        if len_sq > 1e-20 {
            let inv = len_sq.sqrt().recip();
            Self {
                x: self.x * inv,
                y: self.y * inv,
                z: self.z * inv,
                w: self.w * inv,
            }
        } else {
            Self::IDENTITY
        }
    }

    /// Hamilton product `self * rhs`.
    #[inline(always)]
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
    }

    /// Rotate vector `v` by unit quaternion `self`.
    #[inline(always)]
    pub fn rotate_vec3(self, v: Vec3) -> Vec3 {
        let tx = 2.0 * (self.y * v.z - self.z * v.y);
        let ty = 2.0 * (self.z * v.x - self.x * v.z);
        let tz = 2.0 * (self.x * v.y - self.y * v.x);
        Vec3 {
            x: v.x + self.w * tx + (self.y * tz - self.z * ty),
            y: v.y + self.w * ty + (self.z * tx - self.x * tz),
            z: v.z + self.w * tz + (self.x * ty - self.y * tx),
        }
    }

    /// Shortest-path normalized linear interpolation.
    #[inline(always)]
    pub fn nlerp(self, rhs: Self, t: f32) -> Self {
        let sign = if self.dot(rhs) < 0.0 { -1.0 } else { 1.0 };
        let inv_t = 1.0 - t;
        let x = self.x * inv_t + rhs.x * sign * t;
        let y = self.y * inv_t + rhs.y * sign * t;
        let z = self.z * inv_t + rhs.z * sign * t;
        let w = self.w * inv_t + rhs.w * sign * t;
        Self { x, y, z, w }.normalize()
    }

    /// Shortest-path spherical linear interpolation.
    #[inline]
    pub fn slerp(self, rhs: Self, t: f32) -> Self {
        let mut dot = self.dot(rhs);
        let sign = if dot < 0.0 {
            dot = -dot;
            -1.0
        } else {
            1.0
        };
        if dot > 0.999995 {
            let inv_t = 1.0 - t;
            return Self {
                x: self.x * inv_t + rhs.x * sign * t,
                y: self.y * inv_t + rhs.y * sign * t,
                z: self.z * inv_t + rhs.z * sign * t,
                w: self.w * inv_t + rhs.w * sign * t,
            }
            .normalize();
        }
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin_theta = theta.sin();
        let w0 = ((1.0 - t) * theta).sin() / sin_theta;
        let w1 = (t * theta).sin() / sin_theta * sign;
        Self {
            x: self.x * w0 + rhs.x * w1,
            y: self.y * w0 + rhs.y * w1,
            z: self.z * w0 + rhs.z * w1,
            w: self.w * w0 + rhs.w * w1,
        }
        .normalize()
    }

    /// Numerically stable angular distance in radians between two unit quaternions (sign-invariant).
    /// Uses `2 * atan2(||q1 - s*q2||, ||q1 + s*q2||)` to avoid `acos(1 - eps)` cancellation.
    #[inline]
    pub fn angular_distance(self, rhs: Self) -> f32 {
        let s = if self.dot(rhs) < 0.0 { -1.0 } else { 1.0 };
        let dx = self.x - s * rhs.x;
        let dy = self.y - s * rhs.y;
        let dz = self.z - s * rhs.z;
        let dw = self.w - s * rhs.w;
        let sx = self.x + s * rhs.x;
        let sy = self.y + s * rhs.y;
        let sz = self.z + s * rhs.z;
        let sw = self.w + s * rhs.w;
        let diff_len = (dx * dx + dy * dy + dz * dz + dw * dw).sqrt();
        let sum_len = (sx * sx + sy * sy + sz * sz + sw * sw).sqrt();
        2.0 * diff_len.atan2(sum_len)
    }
}

/// Local or world TRS transform (`FTransform` layout semantics).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// Compose `parent * child` matching UE `FTransform::Multiply`.
    #[inline(always)]
    pub fn compose(parent: Self, child: Self) -> Self {
        let scaled_child_t = parent.scale.mul(child.translation);
        let translation = parent.translation.add(parent.rotation.rotate_vec3(scaled_child_t));
        let rotation = parent.rotation.mul(child.rotation);
        let scale = parent.scale.mul(child.scale);
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// Convert TRS transform to a row-major 3x4 affine skinning matrix.
    #[inline(always)]
    pub fn to_mat3x4(self) -> Mat3x4 {
        Mat3x4::from_trs(self.translation, self.rotation, self.scale)
    }
}

/// Row-major 3x4 affine matrix (`#[repr(C)]`, 48 bytes).
/// Rows are `[m00, m01, m02, tx]`, `[m10, m11, m12, ty]`, `[m20, m21, m22, tz]`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mat3x4 {
    pub rows: [[f32; 4]; 3],
}

impl Mat3x4 {
    pub const IDENTITY: Self = Self {
        rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
    };

    /// Build 3x4 affine matrix from translation, unit quaternion rotation, and scale.
    #[inline(always)]
    pub fn from_trs(t: Vec3, q: Quat, s: Vec3) -> Self {
        let x2 = q.x + q.x;
        let y2 = q.y + q.y;
        let z2 = q.z + q.z;

        let xx = q.x * x2;
        let xy = q.x * y2;
        let xz = q.x * z2;
        let yy = q.y * y2;
        let yz = q.y * z2;
        let zz = q.z * z2;
        let wx = q.w * x2;
        let wy = q.w * y2;
        let wz = q.w * z2;

        Self {
            rows: [
                [(1.0 - (yy + zz)) * s.x, (xy - wz) * s.y, (xz + wy) * s.z, t.x],
                [(xy + wz) * s.x, (1.0 - (xx + zz)) * s.y, (yz - wx) * s.z, t.y],
                [(xz - wy) * s.x, (yz + wx) * s.y, (1.0 - (xx + yy)) * s.z, t.z],
            ],
        }
    }

    /// Transform a 3D point by this 3x4 affine matrix.
    #[inline(always)]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        Vec3 {
            x: self.rows[0][0] * p.x + self.rows[0][1] * p.y + self.rows[0][2] * p.z + self.rows[0][3],
            y: self.rows[1][0] * p.x + self.rows[1][1] * p.y + self.rows[1][2] * p.z + self.rows[1][3],
            z: self.rows[2][0] * p.x + self.rows[2][1] * p.y + self.rows[2][2] * p.z + self.rows[2][3],
        }
    }

    /// Maximum absolute element-wise difference between two matrices.
    #[inline]
    pub fn max_abs_diff(&self, other: &Self) -> f32 {
        let mut max_err = 0.0f32;
        for r in 0..3 {
            for c in 0..4 {
                let d = (self.rows[r][c] - other.rows[r][c]).abs();
                if d > max_err {
                    max_err = d;
                }
            }
        }
        max_err
    }
}

/// 3D Axis-Aligned Bounding Box (`#[repr(C)]`, 24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: Vec3::MAX,
        max: Vec3::MIN,
    };

    #[inline(always)]
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    #[inline(always)]
    pub fn from_center_extents(center: Vec3, half_extents: Vec3) -> Self {
        Self {
            min: center.sub(half_extents),
            max: center.add(half_extents),
        }
    }

    #[inline(always)]
    pub fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    #[inline(always)]
    pub fn grow_point(self, p: Vec3) -> Self {
        Self {
            min: self.min.min(p),
            max: self.max.max(p),
        }
    }

    #[inline(always)]
    pub fn expand(self, margin: f32) -> Self {
        let m = Vec3::new(margin, margin, margin);
        Self {
            min: self.min.sub(m),
            max: self.max.add(m),
        }
    }

    #[inline(always)]
    pub fn contains_aabb(self, inner: Self) -> bool {
        inner.min.x >= self.min.x
            && inner.min.y >= self.min.y
            && inner.min.z >= self.min.z
            && inner.max.x <= self.max.x
            && inner.max.y <= self.max.y
            && inner.max.z <= self.max.z
    }

    #[inline(always)]
    pub fn center(self) -> Vec3 {
        Vec3 {
            x: 0.5 * (self.min.x + self.max.x),
            y: 0.5 * (self.min.y + self.max.y),
            z: 0.5 * (self.min.z + self.max.z),
        }
    }

    #[inline(always)]
    pub fn surface_area(self) -> f32 {
        let dx = (self.max.x - self.min.x).max(0.0);
        let dy = (self.max.y - self.min.y).max(0.0);
        let dz = (self.max.z - self.min.z).max(0.0);
        2.0 * (dx * dy + dy * dz + dz * dx)
    }

    #[inline(always)]
    pub fn overlaps_aabb(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    #[inline(always)]
    pub fn overlaps_sphere(self, center: Vec3, radius_sq: f32) -> bool {
        let cx = center.x.clamp(self.min.x, self.max.x) - center.x;
        let cy = center.y.clamp(self.min.y, self.max.y) - center.y;
        let cz = center.z.clamp(self.min.z, self.max.z) - center.z;
        cx * cx + cy * cy + cz * cz <= radius_sq
    }

    /// Exact branchless slab ray-AABB intersection, safe for axis-aligned rays (`dir == 0`).
    /// Returns `Some(t_enter)` in `[t_min, t_max]` if the ray intersects this box.
    #[inline(always)]
    pub fn intersect_ray(self, ray: &Ray, t_min: f32, t_max: f32) -> Option<f32> {
        let mut t0 = t_min;
        let mut t1 = t_max;

        // X slab
        if ray.dir.x != 0.0 {
            let a = (self.min.x - ray.origin.x) * ray.inv_dir.x;
            let b = (self.max.x - ray.origin.x) * ray.inv_dir.x;
            t0 = t0.max(a.min(b));
            t1 = t1.min(a.max(b));
        } else if ray.origin.x < self.min.x || ray.origin.x > self.max.x {
            return None;
        }

        // Y slab
        if ray.dir.y != 0.0 {
            let a = (self.min.y - ray.origin.y) * ray.inv_dir.y;
            let b = (self.max.y - ray.origin.y) * ray.inv_dir.y;
            t0 = t0.max(a.min(b));
            t1 = t1.min(a.max(b));
        } else if ray.origin.y < self.min.y || ray.origin.y > self.max.y {
            return None;
        }

        // Z slab
        if ray.dir.z != 0.0 {
            let a = (self.min.z - ray.origin.z) * ray.inv_dir.z;
            let b = (self.max.z - ray.origin.z) * ray.inv_dir.z;
            t0 = t0.max(a.min(b));
            t1 = t1.min(a.max(b));
        } else if ray.origin.z < self.min.z || ray.origin.z > self.max.z {
            return None;
        }

        if t1 >= t0 {
            Some(t0)
        } else {
            None
        }
    }
}

/// 3D Ray with precomputed reciprocal direction for fast slab tests.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
    pub inv_dir: Vec3,
    pub max_t: f32,
}

impl Ray {
    #[inline]
    pub fn new(origin: Vec3, dir: Vec3, max_t: f32) -> Self {
        let inv_dir = Vec3::new(
            if dir.x != 0.0 { 1.0 / dir.x } else { 0.0 },
            if dir.y != 0.0 { 1.0 / dir.y } else { 0.0 },
            if dir.z != 0.0 { 1.0 / dir.z } else { 0.0 },
        );
        Self {
            origin,
            dir,
            inv_dir,
            max_t,
        }
    }
}

/// Half-space plane `dot(normal, p) + d >= 0` is inside.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub normal: Vec3,
    pub d: f32,
}

impl Plane {
    #[inline]
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Self {
        let n = normal.normalize();
        Self {
            normal: n,
            d: -n.dot(point),
        }
    }

    #[inline(always)]
    pub fn signed_distance(self, p: Vec3) -> f32 {
        self.normal.dot(p) + self.d
    }
}

/// Frustum-vs-AABB classification for hierarchical culling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrustumTest {
    Outside,
    Intersecting,
    Inside,
}

/// 6-plane full-3D viewing frustum (supports arbitrary pitch/roll/Zero-G orientation).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    pub planes: [Plane; 6],
}

impl Frustum {
    /// Construct a perspective 3D frustum from camera basis (arbitrary 3D orientation).
    pub fn from_camera(
        eye: Vec3,
        forward: Vec3,
        up_hint: Vec3,
        fov_y_rad: f32,
        aspect: f32,
        near: f32,
        far: f32,
    ) -> Self {
        let f = forward.normalize();
        let r = f.cross(up_hint).normalize();
        let u = r.cross(f).normalize();

        let half_v = (0.5 * fov_y_rad).tan();
        let half_h = half_v * aspect;

        let near_center = eye.add(f.scale(near));
        let far_center = eye.add(f.scale(far));

        // Inward-pointing normals for all 6 planes
        let near_plane = Plane::from_point_normal(near_center, f);
        let far_plane = Plane::from_point_normal(far_center, f.scale(-1.0));

        // Right plane: normal points left-and-forward
        let right_normal = f.scale(half_h).sub(r).normalize();
        let left_normal = f.scale(half_h).add(r).normalize();
        let top_normal = f.scale(half_v).sub(u).normalize();
        let bottom_normal = f.scale(half_v).add(u).normalize();

        Self {
            planes: [
                near_plane,
                far_plane,
                Plane::from_point_normal(eye, left_normal),
                Plane::from_point_normal(eye, right_normal),
                Plane::from_point_normal(eye, top_normal),
                Plane::from_point_normal(eye, bottom_normal),
            ],
        }
    }

    /// Classify an AABB as `Outside`, `Intersecting`, or strictly `Inside`.
    #[inline(always)]
    pub fn classify_aabb(&self, aabb: Aabb) -> FrustumTest {
        let mut all_inside = true;
        for plane in &self.planes {
            let n = plane.normal;
            // Positive vertex (farthest along normal)
            let px = if n.x >= 0.0 { aabb.max.x } else { aabb.min.x };
            let py = if n.y >= 0.0 { aabb.max.y } else { aabb.min.y };
            let pz = if n.z >= 0.0 { aabb.max.z } else { aabb.min.z };
            if n.x * px + n.y * py + n.z * pz + plane.d < 0.0 {
                return FrustumTest::Outside;
            }
            // Negative vertex (closest along normal)
            let nx = if n.x >= 0.0 { aabb.min.x } else { aabb.max.x };
            let ny = if n.y >= 0.0 { aabb.min.y } else { aabb.max.y };
            let nz = if n.z >= 0.0 { aabb.min.z } else { aabb.max.z };
            if n.x * nx + n.y * ny + n.z * nz + plane.d < 0.0 {
                all_inside = false;
            }
        }
        if all_inside {
            FrustumTest::Inside
        } else {
            FrustumTest::Intersecting
        }
    }

    /// Fast boolean visibility test (`Outside` -> `false`, `Inside | Intersecting` -> `true`).
    #[inline(always)]
    pub fn intersects_aabb(&self, aabb: Aabb) -> bool {
        for plane in &self.planes {
            let n = plane.normal;
            let px = if n.x >= 0.0 { aabb.max.x } else { aabb.min.x };
            let py = if n.y >= 0.0 { aabb.max.y } else { aabb.min.y };
            let pz = if n.z >= 0.0 { aabb.max.z } else { aabb.min.z };
            if n.x * px + n.y * py + n.z * pz + plane.d < 0.0 {
                return false;
            }
        }
        true
    }
}

/// Deterministic fast PRNG (SplitMix64 + xoshiro128**) used across parity tests and benchmarks.
#[derive(Clone, Debug)]
pub struct FastRng {
    state: u64,
}

impl FastRng {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline(always)]
    pub fn next_f32(&mut self) -> f32 {
        // Uniform in [0, 1)
        ((self.next_u64() >> 40) as f32) * (1.0 / 16_777_216.0)
    }

    #[inline(always)]
    pub fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }

    #[inline]
    pub fn unit_quat(&mut self) -> Quat {
        // Shoemake uniform random unit quaternion
        let u1 = self.next_f32();
        let u2 = self.next_f32() * std::f32::consts::TAU;
        let u3 = self.next_f32() * std::f32::consts::TAU;
        let a = (1.0 - u1).sqrt();
        let b = u1.sqrt();
        let (s2, c2) = u2.sin_cos();
        let (s3, c3) = u3.sin_cos();
        Quat::new(a * s2, a * c2, b * s3, b * c3).normalize()
    }
}
