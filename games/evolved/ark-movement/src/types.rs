//! Core UE 4.5 / ARK movement enums, flags, floor/hit results, and events.

use crate::math::{Quat, Rotator, Vec3};

/// UE 4.5 / ARK `EMovementMode` (`UCharacterMovementComponent::MovementMode`, `+0x180`).
///
/// Verified against `StartNewPhysics` (`0x024bbb10`) and `PackNetworkMovementMode` (`0x024b46d0`):
/// - `0..=5` are the exact UE 4.5 wire values (`None`..=`Custom`).
/// - `NavWalking` is supported as a native-server wild dino path-following mode (packed on wire
///   as `Walking` or custom mode when replicated to stock clients).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum MovementMode {
    #[default]
    None = 0,
    Walking = 1,
    Falling = 2,
    Swimming = 3,
    Flying = 4,
    Custom = 5,
    /// Native server wild-dino navmesh-projected walking mode.
    NavWalking = 6,
}

impl MovementMode {
    /// Exact UE 4.5 `PackNetworkMovementMode` (`0x024b46d0`).
    ///
    /// When `MovementMode == Custom`, packs `custom_mode + 6` (`MOVE_MAX = 6`).
    /// `NavWalking` packs as `Walking` (`1`) for stock UE 4.5 clients.
    #[inline]
    pub fn pack_network(self, custom_mode: u8) -> u8 {
        match self {
            Self::Custom => custom_mode.wrapping_add(6),
            Self::NavWalking => Self::Walking as u8,
            other => other as u8,
        }
    }

    /// Exact UE 4.5 `ApplyNetworkMovementMode` (`0x024b4720`).
    #[inline]
    pub fn unpack_network(packed: u8) -> (Self, u8) {
        match packed {
            0 => (Self::None, 0),
            1 => (Self::Walking, 0),
            2 => (Self::Falling, 0),
            3 => (Self::Swimming, 0),
            4 => (Self::Flying, 0),
            5 => (Self::Custom, 0),
            n => (Self::Custom, n - 6),
        }
    }

    /// UCharacterMovementComponent::IsMovingOnGround (0x1424be110).
    /// CharacterMovement represents an existing owner.
    #[inline]
    pub fn is_moving_on_ground(self, has_updated_component: bool) -> bool {
        has_updated_component && self == Self::Walking
    }
}

/// Bitflags from `FSavedMove_Character::GetCompressedFlags` / `UpdateFromCompressedFlags` (`0x024de9a0`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CompressedFlags(pub u8);

impl CompressedFlags {
    pub const NONE: Self = Self(0);
    /// `FLAG_JumpPressed` (`0x01`): sets `ACharacter::bPressedJump`.
    pub const JUMP_PRESSED: u8 = 0x01;
    /// `FLAG_WantsToCrouch` (`0x02`): sets `UCharacterMovementComponent::bWantsToCrouch`.
    pub const WANTS_TO_CROUCH: u8 = 0x02;
    /// `FLAG_Reserved_1` (`0x10`): early-returns in `UpdateFromCompressedFlags`.
    pub const RESERVED_1: u8 = 0x10;
    /// ARK-specific `FLAG_WantsToProne` (`0x20`): sets `UCharacterMovementComponent::bWantsToProne`.
    pub const WANTS_TO_PRONE: u8 = 0x20;

    #[inline]
    pub fn jump_pressed(self) -> bool {
        self.0 & Self::JUMP_PRESSED != 0
    }

    #[inline]
    pub fn wants_to_crouch(self) -> bool {
        self.0 & Self::WANTS_TO_CROUCH != 0
    }

    #[inline]
    pub fn reserved_1(self) -> bool {
        self.0 & Self::RESERVED_1 != 0
    }

    #[inline]
    pub fn wants_to_prone(self) -> bool {
        self.0 & Self::WANTS_TO_PRONE != 0
    }
}

/// World-space collision capsule geometry (`UCapsuleComponent`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapsuleShape {
    pub radius: f32,
    pub half_height: f32,
}

impl Default for CapsuleShape {
    fn default() -> Self {
        // Stock human shooter character capsule defaults.
        Self { radius: 42.0, half_height: 96.0 }
    }
}

impl CapsuleShape {
    #[inline]
    pub const fn new(radius: f32, half_height: f32) -> Self {
        Self { radius, half_height }
    }

    /// `UCapsuleComponent::GetShapeScale` uses the smallest absolute component scale.
    pub fn from_component_scale(radius: f32, half_height: f32, scale: Vec3) -> Self {
        let shape_scale = scale.x.abs().min(scale.y.abs()).min(scale.z.abs());
        Self::new(radius * shape_scale, half_height * shape_scale)
    }

    /// Distance from capsule center to the bottom hemisphere center.
    #[inline]
    pub fn hemisphere_offset(self) -> f32 {
        (self.half_height - self.radius).max(0.0)
    }
}

/// Optional walkable-slope override attached to a hit surface (`FWalkableSlopeOverride`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WalkableSlopeBehavior {
    #[default]
    Default,
    Increase(f32),
    Decrease(f32),
    Unwalkable,
    /// Exact floor-Z replacement from `UInstancedStaticMeshComponent::GetOverrideWalkableZ`
    /// (`OverrideWalkableFloorZ` / `PlayerOverrideWalkableFloorZ` in `IsWalkable`).
    Override(f32),
}

impl WalkableSlopeBehavior {
    /// Mirrors `FWalkableSlopeOverride::ModifyWalkableFloorZ` (and `GetOverrideWalkableZ`
    /// replacement when `Self::Override`).
    #[inline]
    pub fn modify_walkable_floor_z(self, current_walkable_floor_z: f32) -> f32 {
        match self {
            Self::Default => current_walkable_floor_z,
            Self::Increase(override_z) => current_walkable_floor_z.min(override_z),
            Self::Decrease(override_z) => current_walkable_floor_z.max(override_z),
            Self::Unwalkable => 2.0,
            Self::Override(override_z) => override_z,
        }
    }
}

/// `UShooterCharacterMovement::PhysCustom` (`0x140bb8fb0`) ladder custom movement mode ID.
pub const CUSTOM_MOVE_LADDER: u8 = 0;

/// `UShooterCharacterMovement::PhysCustom` (`0x140bb8fb0`) climbing pick / wall climb mode ID.
pub const CUSTOM_MOVE_CLIMBING: u8 = 1;

/// Classification of the actor/body a collision hit touched.
/// Used by `UShooterCharacterMovement::ResolvePenetrationImpl` (`0x140bbc2b0`),
/// `UShooterCharacterMovement::IsWalkable` (`0x140bbe8a0`), and
/// `ComputeGroundMovementDelta` (`0x1424c7b10`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HitActorKind {
    #[default]
    WorldStatic,
    Character,
    Structure,
    DynamicBase,
    /// Water surface hit returned for `bWaterBaseOnly` / `bAllowWaterWalking`.
    WaterSurface,
}

/// Stable opaque identifier for a movement base component (`UPrimitiveComponent*`).
pub type BaseId = u64;

/// Component identity within the collision query's scene.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitComponentId {
    MapBody(u32),
    StructureBody(u32),
    AnalyticalBase(BaseId),
}

/// Body information used by `UCharacterMovementComponent::ApplyImpactPhysicsForces`.
/// Returned only for components simulating physics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImpactBody {
    pub velocity: Vec3,
    pub hit_body_mass_and_bounds: Option<(f32, Vec3, Vec3)>,
}

/// Sweep / line trace hit result matching UE 4.5 `FHitResult` fields used by character movement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResult {
    pub blocking_hit: bool,
    pub start_penetrating: bool,
    /// Normalized sweep fraction `[0.0, 1.0]`; `1.0` means no hit.
    pub time: f32,
    pub distance: f32,
    /// Shape center at contact.
    pub location: Vec3,
    /// Contact point on the hit surface.
    pub impact_point: Vec3,
    /// Start and end of the original query, before contact or movement pullback.
    pub trace_start: Vec3,
    pub trace_end: Vec3,
    /// Shape normal at contact (points outward from hit surface).
    pub normal: Vec3,
    /// Surface face normal at `impact_point`.
    pub impact_normal: Vec3,
    pub penetration_depth: f32,
    pub actor_kind: HitActorKind,
    pub base_id: Option<BaseId>,
    pub component_id: Option<HitComponentId>,
    pub walkable_slope: WalkableSlopeBehavior,
    pub can_character_step_up: bool,
}

impl Default for HitResult {
    fn default() -> Self {
        Self {
            blocking_hit: false,
            start_penetrating: false,
            time: 1.0,
            distance: 0.0,
            location: Vec3::ZERO,
            impact_point: Vec3::ZERO,
            trace_start: Vec3::ZERO,
            trace_end: Vec3::ZERO,
            normal: Vec3::ZERO,
            impact_normal: Vec3::ZERO,
            penetration_depth: 0.0,
            actor_kind: HitActorKind::WorldStatic,
            base_id: None,
            component_id: None,
            walkable_slope: WalkableSlopeBehavior::Default,
            can_character_step_up: true,
        }
    }
}

impl HitResult {
    #[inline]
    pub fn is_valid_blocking_hit(&self) -> bool {
        self.blocking_hit && !self.start_penetrating
    }
}

/// Matches UE 4.5 `FFindFloorResult` (`+0x2f8` in `UCharacterMovementComponent`, size 152).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FindFloorResult {
    pub blocking_hit: bool,
    pub should_slide: bool,
    pub walkable_floor: bool,
    pub line_trace: bool,
    pub floor_dist: f32,
    pub line_dist: f32,
    pub hit_result: HitResult,
}

impl FindFloorResult {
    #[inline]
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn is_walkable_floor(&self) -> bool {
        self.blocking_hit && self.walkable_floor
    }

    /// Stock `FFindFloorResult::SetFromSweep`
    #[inline]
    pub fn set_from_sweep(&mut self, hit: HitResult, sweep_dist: f32, is_walkable: bool) {
        self.blocking_hit = hit.is_valid_blocking_hit();
        self.walkable_floor = is_walkable;
        self.line_trace = false;
        self.floor_dist = sweep_dist;
        self.line_dist = 0.0;
        self.hit_result = hit;
    }

    /// Mirrors `FFindFloorResult::SetFromLineTrace` (`0x024b2580`).
    #[inline]
    pub fn set_from_line_trace(&mut self, hit: HitResult, line_dist: f32) {
        if hit.blocking_hit {
            self.hit_result = HitResult {
                time: self.hit_result.time,
                location: self.hit_result.location,
                impact_point: self.hit_result.impact_point,
                trace_start: self.hit_result.trace_start,
                trace_end: self.hit_result.trace_end,
                ..hit
            };
            self.walkable_floor = true;
            self.line_trace = true;
            self.line_dist = line_dist;
        }
    }
}

/// Optional floor result produced by `StepUp` to avoid a redundant `FindFloor` sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StepDownResult {
    pub computed_floor: bool,
    pub floor_result: FindFloorResult,
}

/// Water volume parameters at a world position (`APhysicsVolume` with `bWaterVolume = true`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterVolumeInfo {
    /// Stable index within this collision world's water volumes.
    pub volume_id: usize,
    /// World Z of the water surface top.
    pub surface_z: f32,
    /// `APhysicsVolume::FluidFriction` (default `0.3` from `UPhysicsSettings`).
    pub fluid_friction: f32,
    /// `APhysicsVolume::TerminalVelocity` (default `4000.0`).
    pub terminal_velocity: f32,
    /// `APhysicsVolume::Priority`.
    pub priority: i32,
    pub dynamic_water_volume: bool,
    pub passthrough_immersion_depth: bool,
    pub physics_on_contact: bool,
    pub prevent_water_submersion: bool,
    /// Sphere component origin, scaled component radius and SphereVolumeRadius.
    pub sphere: Option<(Vec3, f32, f32)>,
}

impl Default for WaterVolumeInfo {
    fn default() -> Self {
        Self {
            volume_id: 0,
            surface_z: 0.0,
            fluid_friction: 0.3,
            terminal_velocity: 4000.0,
            priority: 0,
            dynamic_water_volume: false,
            passthrough_immersion_depth: false,
            physics_on_contact: false,
            prevent_water_submersion: false,
            sphere: None,
        }
    }
}

/// Dynamic movement base transform (`MovementBaseUtility::GetMovementBaseTransform`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BaseTransform {
    pub location: Vec3,
    pub rotation: Quat,
    pub is_dynamic: bool,
    /// The movement-base actor's role is `ROLE_AutonomousProxy`.
    pub is_autonomous_proxy: bool,
    /// `UPrimitiveComponent::bAllowBasedCharacters`.
    pub allow_based_characters: bool,
}

/// `FName` bone of a movement base (`FBasedMovementInfo::BoneName`, `FClientAdjustment::NewBaseBoneName`).
/// The server glue interns names; `NONE` is `NAME_None`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct BoneName(pub u32);

impl BoneName {
    pub const NONE: Self = Self(0);
}

/// Per-tick control input supplied to `CharacterMovement::perform_movement`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementInput {
    /// Raw input vector (scaled/clamped to `MaxAcceleration` by `ScaleInputAcceleration`).
    pub acceleration: Vec3,
    /// Optional control rotation (player view or AI desired facing).
    pub control_rotation: Rotator,
    /// Compressed action flags (jump/crouch/prone).
    pub compressed_flags: CompressedFlags,
}

/// Observable gameplay events emitted during a movement tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MovementEvent {
    /// The hit `ProcessLanded` received, plus the vertical speed at impact.
    Landed { hit: HitResult, impact_velocity_z: f32 },
    /// A blocking sweep hit inside `PhysFalling` or `PhysSwimming`, tagged with the sweep that produced it.
    SweepHit { stage: &'static str, hit: HitResult },
    WalkedOffLedge { old_floor_normal: Vec3, location: Vec3 },
    EnteredWater { surface_z: f32 },
    ExitedWater { surface_z: Option<f32> },
    WaterJumped,
    SwimmingBumped { actor: u64 },
    SwimmingPushed { actor: u64 },
    JumpApexReached { location: Vec3 },
    /// Emitted when an awake wild dino exceeds `BAD_FLOOR_PENETRATION_LIMIT` (10) while
    /// penetrating world static geometry (`UShooterCharacterMovement::ResolvePenetrationImpl`,
    /// Win `0x00bbc2b0`, Linux `0xd8a590`).
    BadFloorPenetrationDestroy { count: i32, location: Vec3 },
}
