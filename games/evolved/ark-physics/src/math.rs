//! 3D math primitives matching UE 4.5 / PhysX 3.4 conventions (left-handed Z-up world coordinates,
//! f32 precision, column/row transform semantics matching `FTransform` and `FMatrix`).

use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

/// 3D f32 vector matching UE4 `FVector` / PhysX `PxVec3`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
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
    pub fn axis(self, i: usize) -> f32 {
        match i {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn cross(self, o: Self) -> Self {
        Self {
            x: self.y * o.z - self.z * o.y,
            y: self.z * o.x - self.x * o.z,
            z: self.x * o.y - self.y * o.x,
        }
    }

    #[inline]
    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline]
    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let l2 = self.len_sq();
        if l2 > 1e-16 {
            self * (1.0 / l2.sqrt())
        } else {
            Self::ZERO
        }
    }

    #[inline]
    pub fn normalize_or(self, fallback: Self) -> Self {
        let l2 = self.len_sq();
        if l2 > 1e-16 {
            self * (1.0 / l2.sqrt())
        } else {
            fallback
        }
    }

    #[inline]
    pub fn min(self, o: Self) -> Self {
        Self { x: self.x.min(o.x), y: self.y.min(o.y), z: self.z.min(o.z) }
    }

    #[inline]
    pub fn max(self, o: Self) -> Self {
        Self { x: self.x.max(o.x), y: self.y.max(o.y), z: self.z.max(o.z) }
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self { x: self.x.abs(), y: self.y.abs(), z: self.z.abs() }
    }

    #[inline]
    pub fn mul_elem(self, o: Self) -> Self {
        Self { x: self.x * o.x, y: self.y * o.y, z: self.z * o.z }
    }

    #[inline]
    pub fn div_elem(self, o: Self) -> Self {
        Self { x: self.x / o.x, y: self.y / o.y, z: self.z / o.z }
    }

    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        self + (o - self) * t
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self { x: self.x + o.x, y: self.y + o.y, z: self.z + o.z }
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, o: Self) {
        self.x += o.x;
        self.y += o.y;
        self.z += o.z;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self { x: self.x - o.x, y: self.y - o.y, z: self.z - o.z }
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, o: Self) {
        self.x -= o.x;
        self.y -= o.y;
        self.z -= o.z;
    }
}

impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self { x: self.x * s, y: self.y * s, z: self.z * s }
    }
}

impl Mul<Vec3> for f32 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        Vec3 { x: self * v.x, y: self * v.y, z: self * v.z }
    }
}

impl Div<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, s: f32) -> Self {
        let inv = 1.0 / s;
        Self { x: self.x * inv, y: self.y * inv, z: self.z * inv }
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z }
    }
}

/// Unit quaternion matching UE4 `FQuat` (`x, y, z, w`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    #[inline]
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
    pub fn normalize(self) -> Self {
        let l2 = self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w;
        if l2 > 1e-16 {
            let inv = 1.0 / l2.sqrt();
            Self { x: self.x * inv, y: self.y * inv, z: self.z * inv, w: self.w * inv }
        } else {
            Self::IDENTITY
        }
    }

    /// Canonicalizes so `w >= 0`, allowing exact 12-byte storage of `(x, y, z)` with zero loss.
    #[inline]
    pub fn canonical(self) -> Self {
        let q = self.normalize();
        if q.w < 0.0 {
            Self { x: -q.x, y: -q.y, z: -q.z, w: -q.w }
        } else {
            q
        }
    }

    #[inline]
    pub fn pack_xyz(self) -> [f32; 3] {
        let q = self.canonical();
        [q.x, q.y, q.z]
    }

    #[inline]
    pub fn unpack_xyz(xyz: [f32; 3]) -> Self {
        let w2 = (1.0 - (xyz[0] * xyz[0] + xyz[1] * xyz[1] + xyz[2] * xyz[2])).max(0.0);
        Self { x: xyz[0], y: xyz[1], z: xyz[2], w: w2.sqrt() }
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z, w: self.w }
    }

    /// Hamilton product matching UE4 `FQuat::operator*`.
    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, o: Self) -> Self {
        Self {
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        }
    }

    /// Rotates `v` by this unit quaternion (matches UE4 `FQuat::RotateVector`).
    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    /// Rotates `v` by the inverse of this unit quaternion.
    #[inline]
    pub fn unrotate(self, v: Vec3) -> Vec3 {
        self.conjugate().rotate(v)
    }

    /// Axis-angle construction (radians).
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        let a = axis.normalize_or(Vec3::Z);
        let (s, c) = (angle * 0.5).sin_cos();
        Self { x: a.x * s, y: a.y * s, z: a.z * s, w: c }
    }

    /// UE4 `FRotator(Pitch, Yaw, Roll)` in degrees -> `FQuat` (exact UE 4.5 `FRotator::Quaternion`).
    pub fn from_ue_rotator_deg(pitch_deg: f32, yaw_deg: f32, roll_deg: f32) -> Self {
        let d2r = std::f32::consts::PI / 180.0;
        let (sp, cp) = (pitch_deg * d2r * 0.5).sin_cos();
        let (sy, cy) = (yaw_deg * d2r * 0.5).sin_cos();
        let (sr, cr) = (roll_deg * d2r * 0.5).sin_cos();
        Self {
            x: cr * sp * sy - sr * cp * cy,
            y: -cr * sp * cy - sr * cp * sy,
            z: cr * cp * sy - sr * sp * cy,
            w: cr * cp * cy + sr * sp * sy,
        }
        .normalize()
    }

    /// Extracts unit quaternion from an orthonormal 3×3 basis whose rows are `(ax, ay, az)`
    /// (UE4 row-vector `FMatrix` convention: row 0 = local X in world, row 1 = Y, row 2 = Z).
    pub fn from_basis_rows(ax: Vec3, ay: Vec3, az: Vec3) -> Self {
        let m00 = ax.x;
        let m01 = ax.y;
        let m02 = ax.z;
        let m10 = ay.x;
        let m11 = ay.y;
        let m12 = ay.z;
        let m20 = az.x;
        let m21 = az.y;
        let m22 = az.z;
        let trace = m00 + m11 + m22;
        let (x, y, z, w) = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            ((m12 - m21) / s, (m20 - m02) / s, (m01 - m10) / s, 0.25 * s)
        } else if m00 > m11 && m00 > m22 {
            let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
            (0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m12 - m21) / s)
        } else if m11 > m22 {
            let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
            ((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m20 - m02) / s)
        } else {
            let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
            ((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m01 - m10) / s)
        };
        Self { x, y, z, w }.normalize()
    }

    /// Basis vectors `(right_x, forward_y, up_z)` in world space.
    #[inline]
    pub fn basis(self) -> [Vec3; 3] {
        [self.rotate(Vec3::X), self.rotate(Vec3::Y), self.rotate(Vec3::Z)]
    }
}

/// Similarity/affine transform matching UE4 `FTransform`: `world = rot.rotate(local * scale) + translation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    #[inline]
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

    /// Extracts `(translation, rotation, scale)` from a UE4 row-major 4×4 `FMatrix` (`[row][col]`),
    /// matching `FTransform::SetFromMatrix` (handling negative determinant by flipping Z scale).
    pub fn from_ue_matrix(m: [[f32; 4]; 4]) -> Self {
        let translation = Vec3::new(m[3][0], m[3][1], m[3][2]);
        let mut rx = Vec3::new(m[0][0], m[0][1], m[0][2]);
        let mut ry = Vec3::new(m[1][0], m[1][1], m[1][2]);
        let mut rz = Vec3::new(m[2][0], m[2][1], m[2][2]);
        let sx = rx.len();
        let sy = ry.len();
        let mut sz = rz.len();
        if sx > 1e-8 {
            rx = rx * (1.0 / sx);
        } else {
            rx = Vec3::X;
        }
        if sy > 1e-8 {
            ry = ry * (1.0 / sy);
        } else {
            ry = Vec3::Y;
        }
        if sz > 1e-8 {
            rz = rz * (1.0 / sz);
        } else {
            rz = Vec3::Z;
        }
        if rx.cross(ry).dot(rz) < 0.0 {
            sz = -sz;
            rz = -rz;
        }
        let rotation = Quat::from_basis_rows(rx, ry, rz);
        Self { translation, rotation, scale: Vec3::new(sx, sy, sz) }
    }

    /// Transforms a local-space point into world space.
    #[inline]
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        self.rotation.rotate(p.mul_elem(self.scale)) + self.translation
    }

    /// Transforms a local-space vector (with scale, without translation).
    #[inline]
    pub fn transform_vector(self, v: Vec3) -> Vec3 {
        self.rotation.rotate(v.mul_elem(self.scale))
    }

    /// Transforms a local-space surface normal to a unit world-space normal (inverse-transpose of scale).
    #[inline]
    pub fn transform_normal(self, n: Vec3) -> Vec3 {
        let inv_s = Vec3::new(safe_recip(self.scale.x), safe_recip(self.scale.y), safe_recip(self.scale.z));
        self.rotation.rotate(n.mul_elem(inv_s)).normalize_or(Vec3::Z)
    }

    /// Inverse-transforms a world-space point into local space.
    #[inline]
    pub fn inverse_transform_point(self, p: Vec3) -> Vec3 {
        let unrot = self.rotation.unrotate(p - self.translation);
        Vec3::new(unrot.x * safe_recip(self.scale.x), unrot.y * safe_recip(self.scale.y), unrot.z * safe_recip(self.scale.z))
    }

    /// Inverse-transforms a world-space direction vector into local space (non-unit).
    #[inline]
    pub fn inverse_transform_vector(self, v: Vec3) -> Vec3 {
        let unrot = self.rotation.unrotate(v);
        Vec3::new(unrot.x * safe_recip(self.scale.x), unrot.y * safe_recip(self.scale.y), unrot.z * safe_recip(self.scale.z))
    }

    /// Composes `self` (child) with `parent`: `parent(self(p))`.
    #[inline]
    pub fn compose(self, parent: Self) -> Self {
        let scale = parent.scale.mul_elem(self.scale);
        let rotation = parent.rotation.mul(self.rotation).normalize();
        let translation = parent.transform_point(self.translation);
        Self { translation, rotation, scale }
    }

    #[inline]
    pub fn has_negative_scale(self) -> bool {
        (self.scale.x * self.scale.y * self.scale.z) < 0.0
    }

    #[inline]
    pub fn max_abs_scale(self) -> f32 {
        self.scale.x.abs().max(self.scale.y.abs()).max(self.scale.z.abs())
    }
}

#[inline]
pub fn safe_recip(v: f32) -> f32 {
    if v.abs() > 1e-12 { 1.0 / v } else { 0.0 }
}

/// Axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for Aabb {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };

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
    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
    }

    #[inline]
    pub fn grow_point(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    #[inline]
    pub fn grow_aabb(&mut self, o: Self) {
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
    }

    #[inline]
    pub fn union(self, o: Self) -> Self {
        Self { min: self.min.min(o.min), max: self.max.max(o.max) }
    }

    #[inline]
    pub fn expand(self, margin: f32) -> Self {
        let m = Vec3::splat(margin);
        Self { min: self.min - m, max: self.max + m }
    }

    #[inline]
    pub fn expand_vec(self, margin: Vec3) -> Self {
        Self { min: self.min - margin, max: self.max + margin }
    }

    #[inline]
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    #[inline]
    pub fn extents(self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    #[inline]
    pub fn size(self) -> Vec3 {
        self.max - self.min
    }

    #[inline]
    pub fn surface_area(self) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        let d = self.max - self.min;
        2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
    }

    #[inline]
    pub fn overlaps(self, o: Self) -> bool {
        self.min.x <= o.max.x
            && self.max.x >= o.min.x
            && self.min.y <= o.max.y
            && self.max.y >= o.min.y
            && self.min.z <= o.max.z
            && self.max.z >= o.min.z
    }

    #[inline]
    pub fn contains_point(self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// Tight world-space AABB of this local AABB under `xf` (using Arvo's center+extent method).
    #[inline]
    pub fn transformed(self, xf: Transform) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        let c = self.center().mul_elem(xf.scale);
        let e = self.extents().mul_elem(xf.scale.abs());
        let world_c = xf.rotation.rotate(c) + xf.translation;
        let [bx, by, bz] = xf.rotation.basis();
        let world_e = Vec3::new(
            bx.x.abs() * e.x + by.x.abs() * e.y + bz.x.abs() * e.z,
            bx.y.abs() * e.x + by.y.abs() * e.y + bz.y.abs() * e.z,
            bx.z.abs() * e.x + by.z.abs() * e.y + bz.z.abs() * e.z,
        );
        Self { min: world_c - world_e, max: world_c + world_e }
    }

    /// Tight local-space AABB of this world-space AABB under `xf^-1` (exact for arbitrary
    /// rotation and non-uniform / negative scale).
    #[inline]
    pub fn inverse_transformed(self, xf: Transform) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        let xs = [self.min.x, self.max.x];
        let ys = [self.min.y, self.max.y];
        let zs = [self.min.z, self.max.z];
        let mut out = Self::EMPTY;
        for &x in &xs {
            for &y in &ys {
                for &z in &zs {
                    out.grow_point(xf.inverse_transform_point(Vec3::new(x, y, z)));
                }
            }
        }
        out
    }

    /// Fast slab ray-AABB test for `origin + t * dir`, `t in [0, t_max]`.
    /// Returns `Some(t_enter)` (clamped to `>= 0.0`) on hit.
    #[inline]
    pub fn intersect_ray(&self, origin: Vec3, inv_dir: Vec3, t_max: f32) -> Option<f32> {
        let tx1 = (self.min.x - origin.x) * inv_dir.x;
        let tx2 = (self.max.x - origin.x) * inv_dir.x;
        let mut tmin = tx1.min(tx2);
        let mut tmax = tx1.max(tx2);

        let ty1 = (self.min.y - origin.y) * inv_dir.y;
        let ty2 = (self.max.y - origin.y) * inv_dir.y;
        tmin = tmin.max(ty1.min(ty2));
        tmax = tmax.min(ty1.max(ty2));

        let tz1 = (self.min.z - origin.z) * inv_dir.z;
        let tz2 = (self.max.z - origin.z) * inv_dir.z;
        tmin = tmin.max(tz1.min(tz2));
        tmax = tmax.min(tz1.max(tz2));

        if tmax >= tmin.max(0.0) && tmin <= t_max {
            Some(tmin.max(0.0))
        } else {
            None
        }
    }
}

/// Safe reciprocal direction for slab ray-AABB tests (avoids NaN for axis-aligned rays).
#[inline]
pub fn ray_inv_dir(dir: Vec3) -> Vec3 {
    let inv = |v: f32| if v.abs() > 1e-20 { 1.0 / v } else { f32::copysign(1e20, v) };
    Vec3::new(inv(dir.x), inv(dir.y), inv(dir.z))
}
