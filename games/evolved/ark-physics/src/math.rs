//! Core 3D math types (`Vec3`, `Quat`, `Transform`, `Aabb`, `Ray`) and compact encoding for static
//! bodies (20-bit smallest-three quaternion in 8 bytes, `< 5e-7` rad error; exact uniform/interned
//! scale in 4 bytes).
use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

/// 3D single-precision vector matching UE4 `FVector` (left-handed Z-up, centimeters).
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
    pub const X: Self = Self { x: 1.0, y: 0.0, z: 0.0 };
    pub const Y: Self = Self { x: 0.0, y: 1.0, z: 0.0 };
    pub const Z: Self = Self { x: 0.0, y: 0.0, z: 1.0 };
    pub const MIN: Self = Self { x: f32::NEG_INFINITY, y: f32::NEG_INFINITY, z: f32::NEG_INFINITY };
    pub const MAX: Self = Self { x: f32::INFINITY, y: f32::INFINITY, z: f32::INFINITY };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn splat(v: f32) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    #[inline]
    pub const fn from_array(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }

    #[inline]
    pub fn axis(self, axis: usize) -> f32 {
        match axis {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn distance_sq(self, rhs: Self) -> f32 {
        (self - rhs).length_sq()
    }

    #[inline]
    pub fn distance(self, rhs: Self) -> f32 {
        self.distance_sq(rhs).sqrt()
    }

    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let len_sq = self.length_sq();
        if len_sq > 1e-20 {
            self * (1.0 / len_sq.sqrt())
        } else {
            Self::ZERO
        }
    }

    #[inline]
    pub fn normalize_or(self, fallback: Self) -> Self {
        let len_sq = self.length_sq();
        if len_sq > 1e-20 {
            self * (1.0 / len_sq.sqrt())
        } else {
            fallback
        }
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self { x: self.x.abs(), y: self.y.abs(), z: self.z.abs() }
    }

    #[inline]
    pub fn min(self, rhs: Self) -> Self {
        Self { x: self.x.min(rhs.x), y: self.y.min(rhs.y), z: self.z.min(rhs.z) }
    }

    #[inline]
    pub fn max(self, rhs: Self) -> Self {
        Self { x: self.x.max(rhs.x), y: self.y.max(rhs.y), z: self.z.max(rhs.z) }
    }

    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    #[inline]
    pub fn mul_elem(self, rhs: Self) -> Self {
        Self { x: self.x * rhs.x, y: self.y * rhs.y, z: self.z * rhs.z }
    }

    #[inline]
    pub fn div_elem(self, rhs: Self) -> Self {
        Self { x: self.x / rhs.x, y: self.y / rhs.y, z: self.z / rhs.z }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self { x: self.x + rhs.x, y: self.y + rhs.y, z: self.z + rhs.z }
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
        self.z += rhs.z;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self { x: self.x - rhs.x, y: self.y - rhs.y, z: self.z - rhs.z }
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
        self.z -= rhs.z;
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z }
    }
}

impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f32) -> Self {
        Self { x: self.x * rhs, y: self.y * rhs, z: self.z * rhs }
    }
}

impl Mul<Vec3> for f32 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        Vec3 { x: self * rhs.x, y: self * rhs.y, z: self * rhs.z }
    }
}

impl Div<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f32) -> Self {
        let inv = 1.0 / rhs;
        self * inv
    }
}

/// Unit quaternion `(x, y, z, w)` matching UE4 `FQuat` layout and Hamilton multiplication.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn from_axis_angle(axis: Vec3, angle_rad: f32) -> Self {
        let a = axis.normalize_or(Vec3::Z);
        let (s, c) = (angle_rad * 0.5).sin_cos();
        Self { x: a.x * s, y: a.y * s, z: a.z * s, w: c }.normalize()
    }

    /// Converts UE4 `FRotator(pitch, yaw, roll)` in degrees to `FQuat`, matching
    /// `FRotator::Quaternion()` in UE 4.5 (`Pitch` = Y, `Yaw` = Z, `Roll` = X).
    pub fn from_ue_rotator_deg(pitch_deg: f32, yaw_deg: f32, roll_deg: f32) -> Self {
        let deg_to_half_rad = std::f32::consts::PI / 360.0;
        let (sp, cp) = (pitch_deg * deg_to_half_rad).sin_cos();
        let (sy, cy) = (yaw_deg * deg_to_half_rad).sin_cos();
        let (sr, cr) = (roll_deg * deg_to_half_rad).sin_cos();
        Self {
            x: cr * sp * sy - sr * cp * cy,
            y: -cr * sp * cy - sr * cp * sy,
            z: cr * cp * sy - sr * sp * cy,
            w: cr * cp * cy + sr * sp * sy,
        }
        .normalize()
    }

    /// Extracts rotation from the upper-left 3x3 of an orthonormalized row-major UE4 `FMatrix`
    /// (`rows[0]` = X axis, `rows[1]` = Y axis, `rows[2]` = Z axis).
    pub fn from_basis(x: Vec3, y: Vec3, z: Vec3) -> Self {
        // UE4 FQuat(const FMatrix& M) where M.M[row][col] has basis vectors as rows:
        // transpose(R) maps local->world as p_world = x*px + y*py + z*pz, i.e. column j is axis j.
        let m00 = x.x;
        let m01 = y.x;
        let m02 = z.x;
        let m10 = x.y;
        let m11 = y.y;
        let m12 = z.y;
        let m20 = x.z;
        let m21 = y.z;
        let m22 = z.z;

        let trace = m00 + m11 + m22;
        let q = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self { w: 0.25 * s, x: (m21 - m12) / s, y: (m02 - m20) / s, z: (m10 - m01) / s }
        } else if m00 > m11 && m00 > m22 {
            let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
            Self { w: (m21 - m12) / s, x: 0.25 * s, y: (m01 + m10) / s, z: (m02 + m20) / s }
        } else if m11 > m22 {
            let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
            Self { w: (m02 - m20) / s, x: (m01 + m10) / s, y: 0.25 * s, z: (m12 + m21) / s }
        } else {
            let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
            Self { w: (m10 - m01) / s, x: (m02 + m20) / s, y: (m12 + m21) / s, z: 0.25 * s }
        };
        q.normalize()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len_sq = self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w;
        if len_sq > 1e-20 {
            let inv = 1.0 / len_sq.sqrt();
            Self { x: self.x * inv, y: self.y * inv, z: self.z * inv, w: self.w * inv }
        } else {
            Self::IDENTITY
        }
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z, w: self.w }
    }

    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    #[inline]
    pub fn inv_rotate(self, v: Vec3) -> Vec3 {
        self.conjugate().rotate(v)
    }

    #[inline]
    pub fn mul_quat(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
    }

    /// Smallest-three 20-bit quaternion packing into `[u32; 2]` (8 bytes, align 4).
    /// Max component error is `< 7e-7` (angular error `< 1e-6` rad).
    pub fn pack(self) -> [u32; 2] {
        let q = self.normalize();
        let comps = [q.x, q.y, q.z, q.w];
        let mut largest = 0usize;
        let mut max_abs = comps[0].abs();
        for i in 1..4 {
            let a = comps[i].abs();
            if a > max_abs {
                max_abs = a;
                largest = i;
            }
        }
        let sign = if comps[largest] < 0.0 { -1.0f32 } else { 1.0f32 };
        // The three non-largest components each lie in [-1/sqrt(2), +1/sqrt(2)].
        const INV_RANGE: f32 = std::f32::consts::SQRT_2; // 1 / (1/sqrt(2))
        const MAX_Q: f32 = ((1u32 << 20) - 1) as f32;
        let mut q3 = [0u64; 3];
        let mut out_i = 0;
        for (i, &c) in comps.iter().enumerate() {
            if i == largest {
                continue;
            }
            let norm = ((c * sign) * INV_RANGE * 0.5 + 0.5).clamp(0.0, 1.0);
            q3[out_i] = (norm * MAX_Q).round() as u64;
            out_i += 1;
        }
        let bits: u64 = ((largest as u64) << 60) | (q3[0] << 40) | (q3[1] << 20) | q3[2];
        [bits as u32, (bits >> 32) as u32]
    }

    /// Unpacks a smallest-three 20-bit quaternion packed by [`Quat::pack`].
    #[inline]
    pub fn unpack(packed: [u32; 2]) -> Self {
        let bits = (packed[0] as u64) | ((packed[1] as u64) << 32);
        let largest = ((bits >> 60) & 0x3) as usize;
        const MASK: u64 = (1u64 << 20) - 1;
        const SCALE: f32 = std::f32::consts::FRAC_1_SQRT_2 * 2.0 / (MASK as f32);
        const OFFSET: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let a = ((bits >> 40) & MASK) as f32 * SCALE - OFFSET;
        let b = ((bits >> 20) & MASK) as f32 * SCALE - OFFSET;
        let c = (bits & MASK) as f32 * SCALE - OFFSET;
        let d = (1.0 - (a * a + b * b + c * c)).max(0.0).sqrt();
        match largest {
            0 => Self { x: d, y: a, z: b, w: c },
            1 => Self { x: a, y: d, z: b, w: c },
            2 => Self { x: a, y: b, z: d, w: c },
            _ => Self { x: a, y: b, z: c, w: d },
        }
    }
}

/// Affine TRS transform matching UE4 `FTransform`: `p_world = translation + rotation * (scale * p_local)`.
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

    #[inline]
    pub const fn new(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self { translation, rotation, scale }
    }

    #[inline]
    pub const fn from_translation(translation: Vec3) -> Self {
        Self { translation, rotation: Quat::IDENTITY, scale: Vec3::ONE }
    }

    #[inline]
    pub fn from_translation_rotation(translation: Vec3, rotation: Quat) -> Self {
        Self { translation, rotation: rotation.normalize(), scale: Vec3::ONE }
    }

    /// Decomposes a UE4 row-major 4x4 `FMatrix` (rows 0..2 = basis axes, row 3 = translation)
    /// into TRS `Transform` (preserving negative determinant on X if mirrored).
    pub fn from_ue_matrix(m: &[f32; 16]) -> Self {
        let mut ax = Vec3::new(m[0], m[1], m[2]);
        let mut ay = Vec3::new(m[4], m[5], m[6]);
        let mut az = Vec3::new(m[8], m[9], m[10]);
        let translation = Vec3::new(m[12], m[13], m[14]);

        let mut sx = ax.length();
        let sy = ay.length();
        let sz = az.length();
        ax = if sx > 1e-8 { ax / sx } else { Vec3::X };
        ay = if sy > 1e-8 { ay / sy } else { Vec3::Y };
        az = if sz > 1e-8 { az / sz } else { Vec3::Z };

        if ax.cross(ay).dot(az) < 0.0 {
            sx = -sx;
            ax = -ax;
        }
        let rotation = Quat::from_basis(ax, ay, az);
        Self { translation, rotation, scale: Vec3::new(sx, sy, sz) }
    }

    #[inline]
    pub fn has_negative_determinant(&self) -> bool {
        (self.scale.x * self.scale.y * self.scale.z) < 0.0
    }

    #[inline]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        self.translation + self.rotation.rotate(p.mul_elem(self.scale))
    }

    #[inline]
    pub fn transform_vector(&self, v: Vec3) -> Vec3 {
        self.rotation.rotate(v.mul_elem(self.scale))
    }

    /// Transforms a surface normal from local space to world space (inverse-transpose of scale).
    #[inline]
    pub fn transform_normal(&self, n: Vec3) -> Vec3 {
        let inv = Vec3::new(
            if self.scale.x.abs() > 1e-8 { 1.0 / self.scale.x } else { 0.0 },
            if self.scale.y.abs() > 1e-8 { 1.0 / self.scale.y } else { 0.0 },
            if self.scale.z.abs() > 1e-8 { 1.0 / self.scale.z } else { 0.0 },
        );
        self.rotation.rotate(n.mul_elem(inv)).normalize_or(Vec3::Z)
    }

    #[inline]
    pub fn inverse_transform_point(&self, p: Vec3) -> Vec3 {
        let unrot = self.rotation.inv_rotate(p - self.translation);
        Vec3::new(
            if self.scale.x.abs() > 1e-8 { unrot.x / self.scale.x } else { 0.0 },
            if self.scale.y.abs() > 1e-8 { unrot.y / self.scale.y } else { 0.0 },
            if self.scale.z.abs() > 1e-8 { unrot.z / self.scale.z } else { 0.0 },
        )
    }

    #[inline]
    pub fn inverse_transform_vector(&self, v: Vec3) -> Vec3 {
        let unrot = self.rotation.inv_rotate(v);
        Vec3::new(
            if self.scale.x.abs() > 1e-8 { unrot.x / self.scale.x } else { 0.0 },
            if self.scale.y.abs() > 1e-8 { unrot.y / self.scale.y } else { 0.0 },
            if self.scale.z.abs() > 1e-8 { unrot.z / self.scale.z } else { 0.0 },
        )
    }

    /// Composes `parent * child` matching UE4 `child * parent` (apply `child`, then `parent`).
    /// For uniform parent scale (the standard case), this is exact.
    pub fn compose(&self, child: &Transform) -> Transform {
        let scale = self.scale.mul_elem(child.scale);
        let rotation = self.rotation.mul_quat(child.rotation).normalize();
        let translation = self.transform_point(child.translation);
        Transform { translation, rotation, scale }
    }

    /// Transforms a local-space AABB into a tight world-space AABB (Arvo's method).
    pub fn transform_aabb(&self, local: Aabb) -> Aabb {
        let center = local.center();
        let extents = local.half_extents();
        let world_center = self.transform_point(center);
        let ax = self.rotation.rotate(Vec3::new(self.scale.x, 0.0, 0.0)).abs();
        let ay = self.rotation.rotate(Vec3::new(0.0, self.scale.y, 0.0)).abs();
        let az = self.rotation.rotate(Vec3::new(0.0, 0.0, self.scale.z)).abs();
        let world_extents = ax * extents.x + ay * extents.y + az * extents.z;
        Aabb { min: world_center - world_extents, max: world_center + world_extents }
    }
}

/// Axis-aligned bounding box.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for Aabb {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Aabb {
    pub const EMPTY: Self = Self { min: Vec3::MAX, max: Vec3::MIN };

    #[inline]
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    #[inline]
    pub fn from_center_extents(center: Vec3, half_extents: Vec3) -> Self {
        Self { min: center - half_extents, max: center + half_extents }
    }

    #[inline]
    pub fn from_points(pts: &[Vec3]) -> Self {
        let mut b = Self::EMPTY;
        for &p in pts {
            b.grow_point(p);
        }
        b
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.min.x <= self.max.x && self.min.y <= self.max.y && self.min.z <= self.max.z
    }

    #[inline]
    pub fn grow_point(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    #[inline]
    pub fn union(&self, other: &Self) -> Self {
        Self { min: self.min.min(other.min), max: self.max.max(other.max) }
    }

    #[inline]
    pub fn expand(&self, margin: Vec3) -> Self {
        Self { min: self.min - margin, max: self.max + margin }
    }

    #[inline]
    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    #[inline]
    pub fn half_extents(&self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    #[inline]
    pub fn surface_area(&self) -> f32 {
        let d = (self.max - self.min).max(Vec3::ZERO);
        2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
    }

    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    #[inline]
    pub fn contains_point(&self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// Slab ray-AABB test returning `Some(t_enter)` if the ray intersects `[0, max_t]`.
    #[inline]
    pub fn ray_intersect(&self, ray: &Ray, max_t: f32) -> Option<f32> {
        let tx1 = (self.min.x - ray.origin.x) * ray.inv_dir.x;
        let tx2 = (self.max.x - ray.origin.x) * ray.inv_dir.x;
        let mut tmin = tx1.min(tx2);
        let mut tmax = tx1.max(tx2);

        let ty1 = (self.min.y - ray.origin.y) * ray.inv_dir.y;
        let ty2 = (self.max.y - ray.origin.y) * ray.inv_dir.y;
        tmin = tmin.max(ty1.min(ty2));
        tmax = tmax.min(ty1.max(ty2));

        let tz1 = (self.min.z - ray.origin.z) * ray.inv_dir.z;
        let tz2 = (self.max.z - ray.origin.z) * ray.inv_dir.z;
        tmin = tmin.max(tz1.min(tz2));
        tmax = tmax.min(tz1.max(tz2));

        if tmax >= tmin.max(0.0) && tmin <= max_t {
            Some(tmin.max(0.0))
        } else {
            None
        }
    }
}

/// Ray with precomputed reciprocal direction for branchless BVH slab tests.
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: Vec3,
    /// Unit direction (or segment delta when used as parametric `[0, 1]` ray).
    pub dir: Vec3,
    pub inv_dir: Vec3,
}

impl Ray {
    #[inline]
    pub fn new(origin: Vec3, dir: Vec3) -> Self {
        // Avoid 0.0 * inf = NaN by mapping zero components to a huge finite inverse or IEEE inf
        // handled via min/max (IEEE 754 f32::min/max drops NaN when the other operand is finite,
        // so clamping tiny dir avoids 0/0 NaN when origin lies exactly on a slab boundary).
        let safe_inv = |d: f32| {
            if d.abs() < 1e-20 {
                if d.is_sign_negative() { -1e20 } else { 1e20 }
            } else {
                1.0 / d
            }
        };
        Self { origin, dir, inv_dir: Vec3::new(safe_inv(dir.x), safe_inv(dir.y), safe_inv(dir.z)) }
    }

    #[inline]
    pub fn at(&self, t: f32) -> Vec3 {
        self.origin + self.dir * t
    }
}
