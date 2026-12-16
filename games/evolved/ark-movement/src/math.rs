//! UE 4.5 / ARK `f32` math primitives and PDB-verified movement constants.
//!
//! Every constant and operation order below is verified against `ShooterGameServer.pdb` /
//! `ShooterGameServer.exe` (Windows PE) and matches stock UE 4.5 + ARK float-for-float.

/// `SMALL_NUMBER` (`1e-8f`, `0x322bcc77`), verified in `ApplyVelocityBraking` (`0x24bf9bf`),
/// `CalcVelocity` (`0x24be405`), and `NewFallVelocity` (`0x24bcb68`).
pub const SMALL_NUMBER: f32 = f32::from_bits(0x322b_cc77);

/// `KINDA_SMALL_NUMBER` (`1e-4f`, `0x38d1b717`), verified in `ApplyVelocityBraking` (`0x24bfba9`),
/// `ComputeGroundMovementDelta` (`0x24c7b6f`), and `IsWalkable` (`0x24d038e`).
pub const KINDA_SMALL_NUMBER: f32 = f32::from_bits(0x38d1_b717);

/// `MIN_TICK_TIME` (`0.0002f`, `0x3951b717`), verified in `StartNewPhysics` (`0x24bbb28`),
/// `CalcVelocity` (`0x24be263`), `ApplyVelocityBraking` (`0x24bf8ff`), and `PhysWalking` (`0x24cad62`).
pub const MIN_TICK_TIME: f32 = f32::from_bits(0x3951_b717);

/// `BRAKING_MAX_TIME_STEP` (`1.0f / 33.0f = 0.030303031f`, `0x3cf83e10`), verified in
/// `ApplyVelocityBraking` (`0x24bfa82`).
pub const BRAKING_MAX_TIME_STEP: f32 = f32::from_bits(0x3cf8_3e10);

/// `BRAKE_TO_STOP_VELOCITY` (`10.0f`), squared `100.0f` (`0x42c80000`), verified in
/// `ApplyVelocityBraking` (`0x24bfbb6`).
pub const BRAKE_TO_STOP_VELOCITY: f32 = 10.0_f32;
pub const BRAKE_TO_STOP_VELOCITY_SQ: f32 = 100.0_f32;

/// Floor distance band in `AdjustFloorHeight` (`0x24cccc9`..`0x24ccd6a`), `FindFloor`, and `TwoWallAdjust`.
pub const MIN_FLOOR_DIST: f32 = f32::from_bits(0x3ff3_3333); // 1.9f
pub const MAX_FLOOR_DIST: f32 = f32::from_bits(0x4019_999a); // 2.4f
pub const AVG_FLOOR_DIST: f32 = f32::from_bits(0x4009_999a); // 2.15f
/// `MAX_FLOOR_DIST + KINDA_SMALL_NUMBER` (`2.4001f`, `0x40199b3d`), verified in `FindFloor` (`0x24d16d2`).
pub const FLOOR_WALKING_HEIGHT_ADJUST: f32 = f32::from_bits(0x4019_9b3d);
/// `2.0f * MAX_FLOOR_DIST` (`4.8f`, `0x4099999a`), verified in `StepUp` (`0x24d2b22`).
pub const STEP_DOWN_EXTRA_HEIGHT: f32 = f32::from_bits(0x4099_999a);

/// `SWEEP_EDGE_REJECT_DISTANCE` (`0.15f`, `0x3e19999a`), verified in `ComputeFloorDist` (`0x24d0818`),
/// `ShouldComputePerchResult` (`0x24d231e`), and `StepUp` (`0x24d2d6a`).
pub const SWEEP_EDGE_REJECT_DISTANCE: f32 = f32::from_bits(0x3e19_999a);

/// MSVC constant-folded `1.0f - 0.9f` (`0.100000024f`, `0x3dccccd0`), verified in `ComputeFloorDist` (`0x24d098c`).
pub const FLOOR_SWEEP_SHRINK_FACTOR: f32 = f32::from_bits(0x3dcc_ccd0);
/// Retry shrink factor (`0.9f`, `0x3f666666`), verified in `ComputeFloorDist` (`0x24d0bd6`).
pub const FLOOR_RETRY_SHRINK_FACTOR: f32 = f32::from_bits(0x3f66_6666);

/// `1.0f - KINDA_SMALL_NUMBER` (`0.9999f`, `0x3f7ff972`), verified in `ComputeGroundMovementDelta` (`0x24c7b57`).
pub const ONE_MINUS_KINDA_SMALL: f32 = f32::from_bits(0x3f7f_f972);
/// `1.0f - 1e-5f` (`0.99999f`, `0x3f7fff58`), verified in `SlideAlongSurface` (`0x24bc0bc`).
pub const FLAT_FLOOR_NORMAL_Z: f32 = f32::from_bits(0x3f7f_ff58);

/// Minimum impact normal Z in `HandleSlopeBoosting` (`0x24bc73b`) and `StepUp` (`0x24d2e35`).
pub const SLOPE_BOOST_MIN_NORMAL_Z: f32 = f32::from_bits(0x3da3_d70a); // 0.08f

/// `UMovementComponent::IsExceedingMaxSpeed` (`0x25f021a`) squared tolerance scale (`1.01f`, `0x3f8147ae`).
pub const OVER_MAX_SPEED_SQ_SCALE: f32 = f32::from_bits(0x3f81_47ae);

/// `UPhysicsSettings` defaults (`0x2d4a683`..`0x2d4a696`).
pub const DEFAULT_GRAVITY_Z: f32 = -980.0_f32; // 0xc4750000
pub const DEFAULT_TERMINAL_VELOCITY: f32 = 4000.0_f32; // 0x457a0000
pub const DEFAULT_FLUID_FRICTION: f32 = f32::from_bits(0x3e99_999a); // 0.3f

/// `UCharacterMovementComponent::BadFloorPenetrationCount` kill threshold for awake wild dinos
/// in `UShooterCharacterMovement::ResolvePenetrationImpl` (`Win 0xbbc2b0`, `Linux 0xd8a8b0`).
pub const BAD_FLOOR_PENETRATION_LIMIT: i32 = 10;

/// `AGameNetworkManager` (`0x2543118`) and `UCharacterMovementComponent` (`0x24b2abe`, `0x24da289`)
/// server reconciliation error tolerances.
pub const MAX_POSITION_ERROR_SQUARED: f32 = 9.0_f32; // 0x41100000 (3 cm)^2
pub const MAX_POSITION_ERROR_SQUARED_DYNAMIC_BASE: f32 = 25.0_f32; // 0x41c80000 (5 cm)^2
pub const MAX_POSITION_ERROR_SQUARED_ATTACHED_PARENT: f32 = 300.0_f32; // 0x43960000
pub const MAX_NEAR_ZERO_VELOCITY_SQUARED: f32 = 9.0_f32; // 0x41100000
pub const MAX_CLIENT_UPDATE_INTERVAL: f32 = 0.25_f32; // 0x3e800000
pub const DINO_CLIENT_ERROR_TOLERANCE_STOPPED: f32 = 3600.0_f32; // 0x45610000 (60 cm)^2
pub const DINO_CLIENT_ERROR_TOLERANCE_MOVING_FLYING: f32 = 122_500.0_f32; // 0x47ef4200 (350 cm)^2
pub const DINO_YAW_ERROR_TOLERANCE_DEG: f32 = 15.0_f32; // 0x41700000

/// Sentinel location `(1.0, 2.0, 3.0)` ignored by `ServerMoveHandleClientError` (`0x24d9e35`).
pub const UNVERIFIED_CLIENT_LOC_SENTINEL: Vec3 = Vec3::new(1.0, 2.0, 3.0);

/// 3D single-precision vector matching UE4 `FVector`.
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

    /// UE4 `FVector::SizeSquared`: `((x * x) + (y * y)) + (z * z)`.
    #[inline]
    pub fn size_squared(self) -> f32 {
        (self.x * self.x + self.y * self.y) + self.z * self.z
    }

    /// UE4 `FVector::SizeSquared2D`: `(x * x) + (y * y)`.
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

    /// UE4 `FVector::operator|` dot product: `((x * rhs.x) + (y * rhs.y)) + (z * rhs.z)`.
    #[inline]
    pub fn dot(self, rhs: Self) -> f32 {
        (self.x * rhs.x + self.y * rhs.y) + self.z * rhs.z
    }

    /// UE4 `FVector::CrossProduct` (`^` operator, left-handed UE4 convention:
    /// `Y*B.Z - Z*B.Y, Z*B.X - X*B.Z, X*B.Y - Y*B.X`).
    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    /// Exact `1.0f / sqrt(sq)` normalization used by `ApplyVelocityBraking` (`0x24bf9e8`) and
    /// `CalcVelocity` (`0x24be4b9`, `0x24beb3d`).
    #[inline]
    pub fn safe_normal_exact(self, tolerance: f32) -> Self {
        let sq = self.size_squared();
        if sq < tolerance {
            Self::ZERO
        } else {
            let scale = 1.0_f32 / sq.sqrt();
            Self::new(self.x * scale, self.y * scale, self.z * scale)
        }
    }

    /// UE4 `FVector::GetSafeNormal` using `FMath::InvSqrt` (`rsqrtss` + 1 Newton-Raphson step),
    /// verified in `NewFallVelocity` (`0x24bcb81`), `ComputeGroundMovementDelta` (`0x24c7e0c`),
    /// `TwoWallAdjust` (`0x24bc387`), and `SlideAlongSurface` (`0x24bbfaa`).
    #[inline]
    pub fn safe_normal_rsqrt(self, tolerance: f32) -> Self {
        let sq = self.size_squared();
        if sq == 1.0_f32 {
            self
        } else if sq < tolerance {
            Self::ZERO
        } else {
            let scale = ue_inv_sqrt(sq);
            Self::new(self.x * scale, self.y * scale, self.z * scale)
        }
    }

    /// UE4 `FVector::GetSafeNormal2D` using `FMath::InvSqrt`.
    #[inline]
    pub fn safe_normal_2d_rsqrt(self, tolerance: f32) -> Self {
        let sq = self.size_squared_2d();
        if sq == 1.0_f32 {
            if self.z == 0.0_f32 {
                self
            } else {
                Self::new(self.x, self.y, 0.0)
            }
        } else if sq < tolerance {
            Self::ZERO
        } else {
            let scale = ue_inv_sqrt(sq);
            Self::new(self.x * scale, self.y * scale, 0.0)
        }
    }

    /// `FVector::GetClampedToMaxSize` (`CalcVelocity` `0x24becdc`..`0x24bedea`, exact `sqrt` + `div`).
    #[inline]
    pub fn clamp_max_size_exact(self, max_size: f32) -> Self {
        if max_size < KINDA_SMALL_NUMBER {
            return Self::ZERO;
        }
        let vsq = self.size_squared();
        if vsq > max_size * max_size {
            let scale = max_size / vsq.sqrt();
            Self::new(self.x * scale, self.y * scale, self.z * scale)
        } else {
            self
        }
    }

    /// `FVector::GetClampedToMaxSize` with `ue_inv_sqrt` (`GetFallingLateralAcceleration` `0x24c553f`).
    #[inline]
    pub fn clamp_max_size_rsqrt(self, max_size: f32) -> Self {
        if max_size < KINDA_SMALL_NUMBER {
            return Self::ZERO;
        }
        let vsq = self.size_squared();
        if vsq > max_size * max_size {
            let scale = ue_inv_sqrt(vsq) * max_size;
            Self::new(self.x * scale, self.y * scale, self.z * scale)
        } else {
            self
        }
    }

    /// `FVector::VectorPlaneProject(V, PlaneNormal)`: `V - PlaneNormal * (V | PlaneNormal)`.
    #[inline]
    pub fn vector_plane_project(self, plane_normal: Self) -> Self {
        let d = self.dot(plane_normal);
        Self::new(
            self.x - plane_normal.x * d,
            self.y - plane_normal.y * d,
            self.z - plane_normal.z * d,
        )
    }

    /// `FVector_NetQuantize100`: rounds each component to 0.01 cm resolution as UE4's
    /// `ServerMove` wire format does.
    #[inline]
    pub fn net_quantize_100(self) -> Self {
        Self::new(
            (self.x * 100.0_f32).round() / 100.0_f32,
            (self.y * 100.0_f32).round() / 100.0_f32,
            (self.z * 100.0_f32).round() / 100.0_f32,
        )
    }

    #[inline]
    pub fn to_bits(self) -> [u32; 3] {
        [self.x.to_bits(), self.y.to_bits(), self.z.to_bits()]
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

impl std::ops::Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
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

/// UE4 `FMath::InvSqrt`: SSE `rsqrtss` followed by one Newton-Raphson refinement
/// `0.5 * y * (3.0 - x * y * y)`. Verified verbatim in `NewFallVelocity` (`0x24bcbd1`..`0x24bcbec`),
/// `CalcVelocity` (`0x24be3d7`..`0x24be3f2`), `ComputeGroundMovementDelta` (`0x24c7e5c`), and
/// `TwoWallAdjust` (`0x24bc3da`).
#[inline]
pub fn ue_inv_sqrt(x: f32) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE (`rsqrtss`) is always available on x86_64.
        let y = unsafe {
            use std::arch::x86_64::{_mm_cvtss_f32, _mm_rsqrt_ss, _mm_set_ss};
            _mm_cvtss_f32(_mm_rsqrt_ss(_mm_set_ss(x)))
        };
        let xyy = (x * y) * y;
        let term = 3.0_f32 - xyy;
        0.5_f32 * (y * term)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        1.0_f32 / x.sqrt()
    }
}

/// UE4 `FRotator` (degrees: pitch, yaw, roll).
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

    /// `FRotator::Vector()`: unit forward vector from pitch/yaw in degrees.
    #[inline]
    pub fn forward(self) -> Vec3 {
        let deg_to_rad = std::f32::consts::PI / 180.0_f32;
        let (sp, cp) = (self.pitch * deg_to_rad).sin_cos();
        let (sy, cy) = (self.yaw * deg_to_rad).sin_cos();
        Vec3::new(cp * cy, cp * sy, sp)
    }

    /// Exact dino yaw difference from `ServerMoveHandleClientErrorForDinos` (`0x24d8b16`..`0x24d8b66`):
    /// truncates `|a - b|` to `i32`, takes `% 360`, folds values `> 180` to `360 - diff`.
    #[inline]
    pub fn dino_yaw_diff_deg(a_yaw: f32, b_yaw: f32) -> f32 {
        let raw = (a_yaw - b_yaw).abs() as i32;
        let mut diff = (raw % 360) as f32;
        if diff > 180.0_f32 {
            diff = 360.0_f32 - diff;
        }
        diff
    }
}

/// Computes `WalkableFloorAngle` (degrees) from `WalkableFloorZ` (`acosf(z) * (180/PI)`),
/// verified in `UCharacterMovementComponent` ctor (`0x24b28e6`..`0x24b2929`).
#[inline]
pub fn walkable_floor_angle_from_z(walkable_floor_z: f32) -> f32 {
    walkable_floor_z.clamp(-1.0, 1.0).acos() * (180.0_f32 / std::f32::consts::PI)
}

/// Computes `WalkableFloorZ` from `WalkableFloorAngle` (degrees).
#[inline]
pub fn walkable_floor_z_from_angle(angle_deg: f32) -> f32 {
    (angle_deg.clamp(0.0, 90.0) * (std::f32::consts::PI / 180.0_f32)).cos()
}
