//! UE 4.5 / ARK `f32` vector, rotator, quaternion, and quantization primitives.
//!
//! All constants and operation orders are verified against `ShooterGameServer.pdb`
//! (`UCharacterMovementComponent` / `UShooterCharacterMovement`).

/// UE4 `SMALL_NUMBER` (`0x322bcc77` at `.rdata` `0x41bd5fc`).
pub const SMALL_NUMBER: f32 = 1.0e-8;

/// UE4 `KINDA_SMALL_NUMBER` (`0x38d1b717` at `.rdata` `0x41bd668`).
pub const KINDA_SMALL_NUMBER: f32 = 1.0e-4;

/// UE 4.5 / ARK `UCharacterMovementComponent::MIN_TICK_TIME` (`0x3951b717` at `.rdata` `0x41bd67c`).
pub const MIN_TICK_TIME: f32 = 0.0002;

/// UE4 `MIN_FLOOR_DIST` (`0x3ff33333` at `.rdata` `0x41bdd58`).
pub const MIN_FLOOR_DIST: f32 = 1.9;

/// UE4 `MAX_FLOOR_DIST` (`0x4019999a` at `.rdata` `0x41bde68`).
pub const MAX_FLOOR_DIST: f32 = 2.4;

/// UE4 `AVG_FLOOR_DIST = (MIN_FLOOR_DIST + MAX_FLOOR_DIST) * 0.5` (`0x4009999a` at `.rdata` `0x41bddf8`).
pub const AVG_FLOOR_DIST: f32 = 2.15;

/// UE4 `SWEEP_EDGE_REJECT_DISTANCE` (`0x3e19999a` at `.rdata` `0x41bd840`).
pub const SWEEP_EDGE_REJECT_DISTANCE: f32 = 0.15;

/// UE4 `BRAKE_TO_STOP_VELOCITY = 10.0`, squared (`0x42c80000` at `.rdata` `0x41be320`).
pub const BRAKE_TO_STOP_VELOCITY: f32 = 10.0;
pub const BRAKE_TO_STOP_VELOCITY_SQ: f32 = 100.0;

/// UE 4.5 `ApplyVelocityBraking` substep cap `1.0 / 33.0` (`0x3cf83e10` at `.rdata` `0x41bd764`).
pub const BRAKING_SUBSTEP_TIME: f32 = 1.0 / 33.0;

/// UE 4.5 `ApplyVelocityBraking` friction multiplier (`0xc0000000` = `-2.0` at `.rdata` `0x41bea6c`).
pub const BRAKING_FRICTION_FACTOR: f32 = 2.0;

/// UE4 `MIN_PERCH_RADIUS` (`0x3dcccccd` at `.rdata` `0x3fd12f0`).
pub const MIN_PERCH_RADIUS: f32 = 0.1;

/// UE4 `HandleSlopeBoosting` / `StepUp` vertical wall threshold (`0x3da3d70a` at `.rdata` `0x41bd7d8`).
pub const VERTICAL_SLOPE_NORMAL_Z: f32 = 0.08;

/// UE4 `1.0 - KINDA_SMALL_NUMBER` (`0x3f7ff972` at `.rdata` `0x41bdad0`).
pub const ONE_MINUS_KINDA_SMALL: f32 = 1.0 - KINDA_SMALL_NUMBER;

/// FWindowsPlatformMath::InvSqrt, inlined in UMovementComponent::TwoWallAdjust (0x1425f1456).
#[inline]
pub(crate) fn stock_inv_sqrt(squared_length: f32) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_cvtss_f32, _mm_rsqrt_ss, _mm_set_ss};

        // SAFETY: SSE is baseline on x86_64.
        let estimate = unsafe { _mm_cvtss_f32(_mm_rsqrt_ss(_mm_set_ss(squared_length))) };
        let product = (squared_length * estimate) * estimate;
        let refined = estimate * (3.0 - product);
        0.5 * refined
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        // Stock's SSE estimate is CPU-specific. Use the exact reciprocal on other architectures.
        1.0 / squared_length.sqrt()
    }
}

/// 3D single-precision vector matching UE4 `FVector` layout and `f32` operation order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const UP: Self = Self { x: 0.0, y: 0.0, z: 1.0 };
    pub const DOWN: Self = Self { x: 0.0, y: 0.0, z: -1.0 };
    pub const FORWARD: Self = Self { x: 1.0, y: 0.0, z: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn is_zero(self) -> bool {
        self.x == 0.0 && self.y == 0.0 && self.z == 0.0
    }

    #[inline]
    pub fn is_nearly_zero(self, tolerance: f32) -> bool {
        self.x.abs() <= tolerance && self.y.abs() <= tolerance && self.z.abs() <= tolerance
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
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
    pub fn size_squared(self) -> f32 {
        self.x * self.x + self.y * self.y + self.z * self.z
    }

    #[inline]
    pub fn size_squared_2d(self) -> f32 {
        self.x * self.x + self.y * self.y
    }

    #[inline]
    pub fn size(self) -> f32 {
        self.size_squared().sqrt()
    }

    #[inline]
    pub fn size_2d(self) -> f32 {
        self.size_squared_2d().sqrt()
    }

    /// Exact UE4 `FVector::SafeNormal(SMALL_NUMBER)` using `1.0 / sqrt(sq)` matching
    /// `CalcVelocity` (`0x024be4b9`) and `ApplyVelocityBraking` (`0x024bf9e8`).
    #[inline]
    pub fn safe_normal(self, tolerance: f32) -> Self {
        let sq = self.size_squared();
        if sq == 1.0 {
            return self;
        }
        if sq < tolerance {
            return Self::ZERO;
        }
        let scale = 1.0 / sq.sqrt();
        Self {
            x: self.x * scale,
            y: self.y * scale,
            z: self.z * scale,
        }
    }

    /// Exact UE4 `FVector::SafeNormal2D(SMALL_NUMBER)`.
    #[inline]
    pub fn safe_normal_2d(self, tolerance: f32) -> Self {
        let sq = self.size_squared_2d();
        if sq == 1.0 {
            if self.z == 0.0 {
                return self;
            }
            return Self::new(self.x, self.y, 0.0);
        }
        if sq < tolerance {
            return Self::ZERO;
        }
        let scale = 1.0 / sq.sqrt();
        Self::new(self.x * scale, self.y * scale, 0.0)
    }

    /// Exact UE4 `FVector::ClampMaxSize(MaxSize)` matching `CalcVelocity` (`0x024bed67..0x024bede3`).
    #[inline]
    pub fn clamped_to_max_size(self, max_size: f32) -> Self {
        if max_size < KINDA_SMALL_NUMBER {
            return Self::ZERO;
        }
        let sq = self.size_squared();
        if sq > max_size * max_size {
            let scale = max_size / sq.sqrt();
            Self {
                x: self.x * scale,
                y: self.y * scale,
                z: self.z * scale,
            }
        } else {
            self
        }
    }

    /// Exact UE4 `FVector::ClampMaxSize2D(MaxSize)`.
    #[inline]
    pub fn clamped_to_max_size_2d(self, max_size: f32) -> Self {
        if max_size < KINDA_SMALL_NUMBER {
            return Self::new(0.0, 0.0, self.z);
        }
        let sq = self.size_squared_2d();
        if sq > max_size * max_size {
            let scale = max_size / sq.sqrt();
            Self::new(self.x * scale, self.y * scale, self.z)
        } else {
            self
        }
    }

    /// Exact UE4 `FVector::VectorPlaneProject(V, PlaneNormal)` (assumes unit normal).
    #[inline]
    pub fn plane_project(self, normal: Self) -> Self {
        let d = self.dot(normal);
        Self {
            x: self.x - normal.x * d,
            y: self.y - normal.y * d,
            z: self.z - normal.z * d,
        }
    }

    #[inline]
    pub fn xy(self) -> Self {
        Self::new(self.x, self.y, 0.0)
    }

    /// UE4 `FVector_NetQuantize100` rounding: two decimal places (`round(v * 100) / 100`).
    #[inline]
    pub fn net_quantize_100(self) -> Self {
        let q = |v: f32| (v * 100.0).round() * 0.01;
        Self::new(q(self.x), q(self.y), q(self.z))
    }
}

impl std::ops::Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl std::ops::AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
        self.z += rhs.z;
    }
}

impl std::ops::Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl std::ops::SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
        self.z -= rhs.z;
    }
}

impl std::ops::Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl std::ops::Mul<Vec3> for f32 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self * rhs.x, self * rhs.y, self * rhs.z)
    }
}

impl std::ops::Div<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f32) -> Self {
        Self::new(self.x / rhs, self.y / rhs, self.z / rhs)
    }
}

impl std::ops::Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// UE4 `FRotator` (degrees: pitch = Y, yaw = Z, roll = X).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Self = Self { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    #[inline]
    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    /// Forward unit vector matching `FRotator::Vector()`.
    #[inline]
    pub fn forward_vector(self) -> Vec3 {
        let p = self.pitch.to_radians();
        let y = self.yaw.to_radians();
        let (sp, cp) = p.sin_cos();
        let (sy, cy) = y.sin_cos();
        Vec3::new(cp * cy, cp * sy, sp)
    }

    /// Unpacks `ServerMove` `View` `u32` (low 16 = pitch, high 16 = yaw) matching
    /// `UCharacterMovementComponent::ServerMove_Implementation` (`0x1424d9670`) and
    /// `CallServerMove` (`0x1424d6540`).
    #[inline]
    pub fn from_packed_view(view: u32) -> Self {
        const SCALE: f32 = 360.0 / 65536.0;
        let pitch = ((view & 0xffff) as u16) as f32 * SCALE;
        let yaw = (((view >> 16) & 0xffff) as u16) as f32 * SCALE;
        Self::new(pitch, yaw, 0.0)
    }

    /// Packs `(pitch, yaw)` into the 32-bit `ServerMove` `View` format
    /// (low 16 = pitch, high 16 = yaw) matching `CallServerMove` (`0x1424d6540`).
    #[inline]
    pub fn to_packed_view(self) -> u32 {
        const INV_SCALE: f32 = 65536.0 / 360.0;
        let pitch_u16 = ((self.pitch.rem_euclid(360.0) * INV_SCALE).round() as i32 & 0xffff) as u32;
        let yaw_u16 = ((self.yaw.rem_euclid(360.0) * INV_SCALE).round() as i32 & 0xffff) as u32;
        pitch_u16 | (yaw_u16 << 16)
    }

    /// Exact UE4 `FMath::FixedTurn(InCurrent, InDesired, InDeltaRate)` used by
    /// `UCharacterMovementComponent::PhysicsRotation` (`0x1424cd950`).
    #[inline]
    pub fn fixed_turn(current: f32, desired: f32, delta_rate: f32) -> f32 {
        if delta_rate == 0.0 {
            return Self::clamp_axis(current);
        }
        if delta_rate >= 360.0 {
            return Self::clamp_axis(desired);
        }
        let mut result = Self::clamp_axis(current);
        let cur = result;
        let des = Self::clamp_axis(desired);
        if cur > des {
            if cur - des < 180.0 {
                result -= (cur - des).min(delta_rate.abs());
            } else {
                result += (des + 360.0 - cur).min(delta_rate.abs());
            }
        } else if des - cur < 180.0 {
            result += (des - cur).min(delta_rate.abs());
        } else {
            result -= (cur + 360.0 - des).min(delta_rate.abs());
        }
        Self::clamp_axis(result)
    }

    /// Yaw-only angular difference in degrees matching
    /// `UCharacterMovementComponent::ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`).
    #[inline]
    pub fn yaw_angular_diff_degrees(self, other: Self) -> f32 {
        Self::normalize_axis(self.yaw - other.yaw).abs()
    }

    /// Minimum angular distance in degrees on `[0, 180]`.
    #[inline]
    pub fn clamp_axis(angle: f32) -> f32 {
        let mut a = angle % 360.0;
        if a < 0.0 {
            a += 360.0;
        }
        a
    }

    /// Shortest signed angular delta in `(-180, 180]`.
    #[inline]
    pub fn normalize_axis(angle: f32) -> f32 {
        let mut a = Self::clamp_axis(angle);
        if a > 180.0 {
            a -= 360.0;
        }
        a
    }

    /// Largest single-axis angular difference in degrees (used by dino error tolerance check).
    #[inline]
    pub fn max_angular_diff_degrees(self, other: Self) -> f32 {
        let dp = Self::normalize_axis(self.pitch - other.pitch).abs();
        let dy = Self::normalize_axis(self.yaw - other.yaw).abs();
        let dr = Self::normalize_axis(self.roll - other.roll).abs();
        dp.max(dy).max(dr)
    }
}

/// Unit quaternion matching UE4 `FQuat` (`x, y, z, w`).
#[derive(Clone, Copy, Debug, PartialEq)]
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
    pub fn from_yaw_degrees(yaw_deg: f32) -> Self {
        let (s, c) = (yaw_deg.to_radians() * 0.5).sin_cos();
        Self { x: 0.0, y: 0.0, z: s, w: c }
    }

    #[inline]
    pub fn rotate_vector(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    #[inline]
    pub fn unrotate_vector(self, v: Vec3) -> Vec3 {
        let inv = Self { x: -self.x, y: -self.y, z: -self.z, w: self.w };
        inv.rotate_vector(v)
    }

    /// Converts unit quaternion to UE4 Euler `FRotator` (`FQuat::Rotator`).
    #[inline]
    pub fn to_rotator(self) -> Rotator {
        let singularity_test = self.z * self.x - self.w * self.y;
        let yaw_y = 2.0 * (self.w * self.z + self.x * self.y);
        let yaw_x = 1.0 - 2.0 * (self.y * self.y + self.z * self.z);
        let rad_to_deg = 180.0 / std::f32::consts::PI;

        if singularity_test < -0.499_999_5 {
            let yaw = yaw_y.atan2(yaw_x) * rad_to_deg;
            let roll = Rotator::normalize_axis(-yaw - (2.0 * self.x.atan2(self.w) * rad_to_deg));
            Rotator::new(-90.0, yaw, roll)
        } else if singularity_test > 0.499_999_5 {
            let yaw = yaw_y.atan2(yaw_x) * rad_to_deg;
            let roll = Rotator::normalize_axis(yaw - (2.0 * self.x.atan2(self.w) * rad_to_deg));
            Rotator::new(90.0, yaw, roll)
        } else {
            let pitch = (2.0 * singularity_test).clamp(-1.0, 1.0).asin() * rad_to_deg;
            let yaw = yaw_y.atan2(yaw_x) * rad_to_deg;
            let roll = (-2.0 * (self.w * self.x + self.y * self.z))
                .atan2(1.0 - 2.0 * (self.x * self.x + self.y * self.y))
                * rad_to_deg;
            Rotator::new(pitch, yaw, roll)
        }
    }
}
