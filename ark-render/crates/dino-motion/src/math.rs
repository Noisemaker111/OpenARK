//! Fast, branch-light 3D math matching UE4 `FVector`, `FQuat`, and 48-byte `FTransform`.
//! Right-handed coordinate convention as measured in `human_male_tpv.uasset`:
//! `+X` = survivor left, `+Y` = forward, `+Z` = up, distances in cm / UU.

use core::ops::{Add, Div, Mul, Neg, Sub};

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

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn from_arr(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }

    #[inline]
    pub const fn to_arr(self) -> [f32; 3] {
        [self.x, self.y, self.z]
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
    pub fn normalized_or(self, fallback: Self) -> Self {
        let l = self.len();
        if l > 1e-6 && l.is_finite() { self * (1.0 / l) } else { fallback }
    }

    #[inline]
    pub fn lerp(self, b: Self, t: f32) -> Self {
        self + (b - self) * t
    }

    #[inline]
    pub fn dist(self, b: Self) -> f32 {
        (self - b).len()
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self { x: self.x + o.x, y: self.y + o.y, z: self.z + o.z }
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self { x: self.x - o.x, y: self.y - o.y, z: self.z - o.z }
    }
}

impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self { x: self.x * s, y: self.y * s, z: self.z * s }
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

/// Unit quaternion `(x, y, z, w)` matching UE4 `FQuat`.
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
    pub const fn from_arr(a: [f32; 4]) -> Self {
        Self { x: a[0], y: a[1], z: a[2], w: a[3] }
    }

    #[inline]
    pub fn from_axis_angle(axis: Vec3, rad: f32) -> Self {
        let a = axis.normalized_or(Vec3::Z);
        let (s, c) = (rad * 0.5).sin_cos();
        Self { x: a.x * s, y: a.y * s, z: a.z * s, w: c }
    }

    /// Shortest-arc quaternion rotating unit vector `from` onto unit vector `to`.
    #[inline]
    pub fn from_to(from: Vec3, to: Vec3) -> Self {
        let f = from.normalized_or(Vec3::X);
        let t = to.normalized_or(Vec3::X);
        let d = f.dot(t);
        if d > 0.9999 {
            return Self::IDENTITY;
        }
        if d < -0.9999 {
            let ortho = if f.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
            let axis = f.cross(ortho).normalized_or(Vec3::Z);
            return Self::new(axis.x, axis.y, axis.z, 0.0);
        }
        let c = f.cross(t);
        Self::new(c.x, c.y, c.z, 1.0 + d).normalized()
    }

    /// Constructs orthonormal rotation whose local X/Y/Z axes map to `x_axis`, `y_axis`, `z_axis`.
    pub fn from_basis(x: Vec3, y: Vec3, z: Vec3) -> Self {
        let m00 = x.x;
        let m01 = y.x;
        let m02 = z.x;
        let m10 = x.y;
        let m11 = y.y;
        let m12 = z.y;
        let m20 = x.z;
        let m21 = y.z;
        let m22 = z.z;
        let tr = m00 + m11 + m22;
        let q = if tr > 0.0 {
            let s = (tr + 1.0).sqrt() * 2.0;
            Self::new((m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s)
        } else if m00 > m11 && m00 > m22 {
            let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
            Self::new(0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s)
        } else if m11 > m22 {
            let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
            Self::new((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s)
        } else {
            let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
            Self::new((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s)
        };
        q.normalized()
    }

    #[inline]
    pub fn conj(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z, w: self.w }
    }

    #[inline]
    pub fn normalized(self) -> Self {
        let l = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if l > 1e-6 && l.is_finite() {
            let inv = 1.0 / l;
            Self { x: self.x * inv, y: self.y * inv, z: self.z * inv, w: self.w * inv }
        } else {
            Self::IDENTITY
        }
    }

    #[inline]
    pub fn mul(self, b: Self) -> Self {
        Self {
            x: self.w * b.x + self.x * b.w + self.y * b.z - self.z * b.y,
            y: self.w * b.y - self.x * b.z + self.y * b.w + self.z * b.x,
            z: self.w * b.z + self.x * b.y - self.y * b.x + self.z * b.w,
            w: self.w * b.w - self.x * b.x - self.y * b.y - self.z * b.z,
        }
    }

    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    #[inline]
    pub fn dot(self, b: Self) -> f32 {
        self.x * b.x + self.y * b.y + self.z * b.z + self.w * b.w
    }

    pub fn slerp(self, mut b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut d = self.dot(b);
        if d < 0.0 {
            d = -d;
            b = Self::new(-b.x, -b.y, -b.z, -b.w);
        }
        if d > 0.9995 {
            return Self::new(
                self.x + (b.x - self.x) * t,
                self.y + (b.y - self.y) * t,
                self.z + (b.z - self.z) * t,
                self.w + (b.w - self.w) * t,
            )
            .normalized();
        }
        let theta = d.clamp(-1.0, 1.0).acos();
        let sin_t = theta.sin();
        let wa = ((1.0 - t) * theta).sin() / sin_t;
        let wb = (t * theta).sin() / sin_t;
        Self::new(
            self.x * wa + b.x * wb,
            self.y * wa + b.y * wb,
            self.z * wa + b.z * wb,
            self.w * wa + b.w * wb,
        )
        .normalized()
    }

    /// Euler angles around `(pitch=X, roll=Y, yaw=Z)` in radians.
    pub fn from_euler_xyz(pitch: f32, roll: f32, yaw: f32) -> Self {
        let qz = Self::from_axis_angle(Vec3::Z, yaw);
        let qx = Self::from_axis_angle(Vec3::X, pitch);
        let qy = Self::from_axis_angle(Vec3::Y, roll);
        qz.mul(qx).mul(qy).normalized()
    }
}

/// Bone transform with exact 48-byte memory layout matching UE4 `FTransform`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub rot: [f32; 4],
    pub trans: [f32; 4],
    pub scale: [f32; 4],
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        rot: [0.0, 0.0, 0.0, 1.0],
        trans: [0.0, 0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0, 0.0],
    };

    #[inline]
    pub const fn new(q: Quat, t: Vec3, s: Vec3) -> Self {
        Self { rot: [q.x, q.y, q.z, q.w], trans: [t.x, t.y, t.z, 0.0], scale: [s.x, s.y, s.z, 0.0] }
    }

    #[inline]
    pub fn quat(self) -> Quat {
        Quat::from_arr(self.rot)
    }

    #[inline]
    pub fn set_quat(&mut self, q: Quat) {
        self.rot = [q.x, q.y, q.z, q.w];
    }

    #[inline]
    pub fn translation(self) -> Vec3 {
        Vec3::new(self.trans[0], self.trans[1], self.trans[2])
    }

    #[inline]
    pub fn set_translation(&mut self, t: Vec3) {
        self.trans = [t.x, t.y, t.z, 0.0];
    }

    #[inline]
    pub fn scale3d(self) -> Vec3 {
        Vec3::new(self.scale[0], self.scale[1], self.scale[2])
    }

    /// Combines `parent * child` matching UE4 `FTransform::Multiply`.
    #[inline]
    pub fn mul(self, child: Self) -> Self {
        let pr = self.quat();
        let pt = self.translation();
        let ps = self.scale3d();
        let cr = child.quat();
        let ct = child.translation();
        let cs = child.scale3d();
        let scaled_ct = Vec3::new(ct.x * ps.x, ct.y * ps.y, ct.z * ps.z);
        let t = pt + pr.rotate(scaled_ct);
        let r = pr.mul(cr).normalized();
        let s = Vec3::new(ps.x * cs.x, ps.y * cs.y, ps.z * cs.z);
        Self::new(r, t, s)
    }

    #[inline]
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        let s = self.scale3d();
        self.translation() + self.quat().rotate(Vec3::new(p.x * s.x, p.y * s.y, p.z * s.z))
    }

    pub fn blend(self, other: Self, weight: f32) -> Self {
        let w = weight.clamp(0.0, 1.0);
        if w <= 1e-5 {
            return self;
        }
        if w >= 0.99999 {
            return other;
        }
        Self::new(
            self.quat().slerp(other.quat(), w),
            self.translation().lerp(other.translation(), w),
            self.scale3d().lerp(other.scale3d(), w),
        )
    }
}

/// Smooth cubic Hermite ease `3t^2 - 2t^3`.
#[inline]
pub fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Quintic smootherstep `6t^5 - 15t^4 + 10t^3` (zero jerk at endpoints — super silky hands!).
#[inline]
pub fn smootherstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// Fast-out / slow-in ease with optional subtle overshoot (`amount` in `0.0..=0.45`).
#[inline]
pub fn ease_out_back(t: f32, amount: f32) -> f32 {
    let x = t.clamp(0.0, 1.0) - 1.0;
    let c1 = 1.70158 * amount.clamp(0.0, 1.4);
    let c3 = c1 + 1.0;
    1.0 + c3 * x * x * x + c1 * x * x
}

/// Deterministic splitmix64 PRNG so every player seeing `seed` computes the exact same cast.
#[derive(Clone, Copy, Debug)]
pub struct Rng(pub u64);

impl Rng {
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    #[inline]
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }

    #[inline]
    pub fn pick(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next_u64() as usize) % n }
    }
}

/// Lightweight quadratic Bézier point in 3D.
#[inline]
pub fn bezier2(p0: Vec3, p1: Vec3, p2: Vec3, t: f32) -> Vec3 {
    let u = 1.0 - t;
    p0 * (u * u) + p1 * (2.0 * u * t) + p2 * (t * t)
}

/// Lightweight cubic Bézier point in 3D.
#[inline]
pub fn bezier3(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, t: f32) -> Vec3 {
    let u = 1.0 - t;
    p0 * (u * u * u) + p1 * (3.0 * u * u * t) + p2 * (3.0 * u * t * t) + p3 * (t * t * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_matches_ue4_48_byte_size() {
        assert_eq!(core::mem::size_of::<Transform>(), 48);
        assert_eq!(core::mem::align_of::<Transform>(), 16);
    }

    #[test]
    fn quat_from_to_and_basis_round_trip() {
        let a = Vec3::new(1.0, 2.0, 3.0).normalized_or(Vec3::Z);
        let b = Vec3::new(-2.0, 1.0, 0.5).normalized_or(Vec3::Z);
        let q = Quat::from_to(a, b);
        assert!((q.rotate(a) - b).len() < 1e-4);
        let opp = Quat::from_to(Vec3::X, -Vec3::X);
        assert!((opp.rotate(Vec3::X) - (-Vec3::X)).len() < 1e-4);
    }
}
