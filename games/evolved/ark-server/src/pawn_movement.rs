//! Movement state a pawn class default object carries: the native constructor chain
//! (`UCharacterMovementComponent` -> `UShooterCharacterMovement` -> `ACharacter` ->
//! `APrimalCharacter` -> `AShooterCharacter` / `APrimalDinoCharacter`) with the cooked
//! Blueprint chain serialized over it, parent first.
//!
//! There are no per-class hardcoded values here. A class whose cooked chain cannot be
//! resolved while content is configured is an error the caller reports; a boot without
//! content gets the native constructor values. Tests that need a cooked class's values
//! register its packages explicitly with [`CdoRegistry::insert_package_fixture`]
//! (`tests/common::install_survivor_content_fixture` for the survivor chain).

use ark_movement::config::MovementConfig;
use ark_movement::types::CapsuleShape;

use crate::cdo_compiler::{CdoRegistry, CompiledPackageFacts};
use crate::world_cdo::{DinoRiderOverrides, WorldPackageFacts};

/// Native C++ class a pawn Blueprint chain ends at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativePawnClass {
    ShooterCharacter,
    PrimalDinoCharacter,
}

impl NativePawnClass {
    /// Lowercase class stem the cooked chain stops at.
    pub fn stem(self) -> &'static str {
        match self {
            Self::ShooterCharacter => "shootercharacter",
            Self::PrimalDinoCharacter => "primaldinocharacter",
        }
    }
}

/// A pawn class default object's movement component, capsule and running modifier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PawnMovementDefaults {
    pub config: MovementConfig,
    pub capsule: CapsuleShape,
    /// `APrimalCharacter::RunningSpeedModifier`.
    pub running_speed_modifier: f32,
    /// `APrimalDinoCharacter` fields `SetRider` reads; `None` for a `ShooterCharacter`.
    pub dino_rider: Option<DinoRiderDefaults>,
}

/// The `APrimalDinoCharacter` CDO fields `APrimalDinoCharacter::SetRider` reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoRiderDefaults {
    pub rider_jump_toggles_flight: bool,
    pub flyer_prevent_rider_auto_fly: bool,
}

impl DinoRiderDefaults {
    /// `APrimalDinoCharacter::APrimalDinoCharacter` (`0x1405ce5a0`) sets
    /// `bFlyerPreventRiderAutoFly` (`+0x14f8` bit 19, `bts` at `0x1405d1fb1`) and leaves
    /// `bRiderJumpTogglesFlight` (`+0x14e4` bit 10) clear.
    pub fn native() -> Self {
        Self { rider_jump_toggles_flight: false, flyer_prevent_rider_auto_fly: true }
    }

    fn overlay(&mut self, overrides: &DinoRiderOverrides) {
        if let Some(value) = overrides.rider_jump_toggles_flight {
            self.rider_jump_toggles_flight = value;
        }
        if let Some(value) = overrides.flyer_prevent_rider_auto_fly {
            self.flyer_prevent_rider_auto_fly = value;
        }
    }
}

impl PawnMovementDefaults {
    /// The native constructor chain for `native`, before any Blueprint overrides.
    pub fn native(native: NativePawnClass) -> Self {
        // UCharacterMovementComponent::UCharacterMovementComponent (0x1424b2700) and
        // UShooterCharacterMovement::UShooterCharacterMovement (0x140bb81c0).
        let mut config = MovementConfig::default();
        let capsule = character_ctor_capsule();
        let running_speed_modifier = apply_primal_character_ctor(&mut config);
        let dino_rider = match native {
            NativePawnClass::ShooterCharacter => {
                apply_shooter_character_ctor(&mut config);
                None
            }
            NativePawnClass::PrimalDinoCharacter => {
                apply_primal_dino_character_ctor(&mut config);
                Some(DinoRiderDefaults::native())
            }
        };
        Self { config, capsule, running_speed_modifier, dino_rider }
    }

    /// Serializes one cooked package's overrides over these values.
    fn overlay(&mut self, facts: &WorldPackageFacts) {
        facts.pawn_movement.apply(&mut self.config, &mut self.capsule);
        if let Some(modifier) = facts.pawn_movement.running_speed_modifier {
            self.running_speed_modifier = modifier;
        }
        if let Some(dino_rider) = &mut self.dino_rider {
            dino_rider.overlay(&facts.dino_rider);
        }
    }
}

/// `ACharacter::ACharacter` (`0x1424abb60`) creates the `CollisionCylinder` with
/// `CapsuleHalfHeight = 88.0` (`+0x6a0`, `0x42b00000`) and `CapsuleRadius = 34.0`
/// (`+0x6a4`, `0x42080000`).
pub fn character_ctor_capsule() -> CapsuleShape {
    CapsuleShape::new(f32::from_bits(0x4208_0000), f32::from_bits(0x42b0_0000))
}

/// The movement writes of `APrimalCharacter::APrimalCharacter` (`0x1404b4440`): on its
/// `CharacterMovement`, `MaxSimulationIterations = 5` (`+0x2e4`), `JumpOutOfWaterPitch`
/// (`+0x2ec`, `0xc1a00000`), `MaxOutOfWaterStepHeight` (`+0x250`, `0x429a0000`),
/// `OutofWaterZ` (`+0x254`, `0x44098000`) and `Buoyancy` (`+0x22c`, `0x3f7d70a4`); on the
/// actor, `MaxDragMovementSpeed = 270.0`, `WaterSubmergedDepthThreshold = 0.7` and
/// `RunningSpeedModifier = 1.5` (returned). Its `bEnablePhysicsInteraction = false` and
/// `bFastAttachedMove` writes have no `MovementConfig` field.
pub fn apply_primal_character_ctor(config: &mut MovementConfig) -> f32 {
    let running_speed_modifier = 1.5;
    config.max_drag_movement_speed = 270.0;
    config.max_simulation_iterations = 5;
    config.jump_out_of_water_pitch = f32::from_bits(0xc1a0_0000);
    config.max_out_of_water_step_height = f32::from_bits(0x429a_0000);
    config.out_of_water_z = f32::from_bits(0x4409_8000);
    config.buoyancy = f32::from_bits(0x3f7d_70a4);
    config.water_submerged_depth_threshold = 0.7;
    running_speed_modifier
}

/// The movement write of `AShooterCharacter::AShooterCharacter` (`0x140b03080`):
/// `CharacterMovement->MinimumImpulseToApply = 0` (`+0x1e8`, `xorps` at `0x140b03b6f`).
/// Its `bRunPhysicsWithNoController` (`+0x244` bit 24) and
/// `bUseAdditionalLinePenetrationChecks` writes have no `MovementConfig` field.
pub fn apply_shooter_character_ctor(config: &mut MovementConfig) {
    config.minimum_impulse_to_apply = 0.0;
}

/// The movement writes of `APrimalDinoCharacter::APrimalDinoCharacter` (`0x1405ce5a0`):
/// `MaxSimulationIterations = 1` (`+0x2e4`), `bAlwaysCheckFloor` cleared (`+0x394` bit 16),
/// `MaxAcceleration` (`+0x1f8`, `0x461c4000`), `MaxStepHeight` (`+0x154`, `0x428c0000`) and
/// `Buoyancy` (`+0x22c`, `0x3f70a3d7`). The class is a dino, which `PhysFalling` reads.
/// Its `bRunPhysicsWithNoController`, `bUseAsyncWalking`, `bForceNextFloorCheck`,
/// `bOnlyForwardsInputAcceleration`, `bAllowSimulatedTickDistanceSkip` and
/// `SimulatedTickSkipDistanceSQ` writes have no `MovementConfig` field.
pub fn apply_primal_dino_character_ctor(config: &mut MovementConfig) {
    config.max_simulation_iterations = 1;
    config.always_check_floor = false;
    config.max_acceleration = f32::from_bits(0x461c_4000);
    config.max_step_height = f32::from_bits(0x428c_0000);
    config.buoyancy = f32::from_bits(0x3f70_a3d7);
    config.is_dino = true;
}

/// Why a configured content lookup produced no cooked movement for a pawn class.
#[derive(Clone, Debug, PartialEq)]
pub struct PawnMovementError {
    pub class_name: String,
    /// Class stem the chain stopped at, when it stopped before the native class.
    pub stopped_at: Option<String>,
}

impl std::fmt::Display for PawnMovementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.stopped_at {
            Some(stem) => write!(
                f,
                "cooked movement for {} not resolved: Blueprint chain stopped at {stem} before a native pawn class",
                self.class_name
            ),
            None => write!(f, "cooked movement for {} not resolved: no package read", self.class_name),
        }
    }
}

impl CdoRegistry {
    /// The class default object's movement for a pawn Blueprint: its native constructor
    /// chain with every cooked package's overrides serialized over it, parent first.
    pub fn resolve_pawn_movement(
        &self,
        class_name: &str,
        vpath: Option<&str>,
    ) -> Result<(NativePawnClass, PawnMovementDefaults), PawnMovementError> {
        let natives = [NativePawnClass::ShooterCharacter, NativePawnClass::PrimalDinoCharacter];
        let heads = natives.map(NativePawnClass::stem);
        let (entries, tail) = self.pawn_chain(class_name, vpath, &heads);
        let native = tail
            .as_deref()
            .and_then(|stem| natives.into_iter().find(|n| n.stem() == stem))
            .ok_or_else(|| PawnMovementError { class_name: class_name.to_string(), stopped_at: tail.clone() })?;
        let mut defaults = PawnMovementDefaults::native(native);
        for facts in entries.iter().rev() {
            defaults.overlay(&facts.world);
        }
        Ok((native, defaults))
    }

    /// Movement for a pawn spawned as `class_name`, whose native class is `native`. When the
    /// class cannot be resolved to `native` this says so on stderr and uses the native
    /// constructor chain of `native`: as an error when cooked content (or a fixture) is
    /// configured or the chain ends at another native class, as a notice on a boot without
    /// content.
    pub fn spawn_pawn_movement(
        &self,
        class_name: &str,
        vpath: Option<&str>,
        native: NativePawnClass,
    ) -> PawnMovementDefaults {
        match self.resolve_pawn_movement(class_name, vpath) {
            Ok((resolved, defaults)) if resolved == native => defaults,
            Ok((resolved, _)) => {
                eprintln!("ERROR gameplay: {class_name} resolves to {resolved:?}, not {native:?}; spawns with native {native:?} movement");
                PawnMovementDefaults::native(native)
            }
            Err(err) if self.has_content_roots() || !self.fixtures.is_empty() => {
                eprintln!("ERROR gameplay: {err}; {class_name} spawns with native constructor movement");
                PawnMovementDefaults::native(native)
            }
            Err(_) => {
                eprintln!("gameplay: no cooked content configured; {class_name} uses native constructor movement");
                PawnMovementDefaults::native(native)
            }
        }
    }

    /// Registers in-memory package facts that take precedence over disk for `stem`.
    pub fn insert_package_fixture(&mut self, stem: &str, facts: CompiledPackageFacts) {
        self.fixtures.insert(stem.to_ascii_lowercase(), facts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_cdo::PawnMovementOverrides;

    fn package(parent: &str, pawn_movement: PawnMovementOverrides) -> CompiledPackageFacts {
        CompiledPackageFacts {
            parent_stem: Some(parent.to_string()),
            world: WorldPackageFacts { pawn_movement, ..WorldPackageFacts::default() },
            ..CompiledPackageFacts::default()
        }
    }

    #[test]
    fn native_constructors_then_cooked_chain_parent_first() {
        let mut cdos = CdoRegistry::new();
        let parent = PawnMovementOverrides {
            capsule_radius: Some(45.0),
            max_walk_speed: Some(400.0),
            walkable_floor_z: Some(0.5),
            running_speed_modifier: Some(2.0),
            ..PawnMovementOverrides::default()
        };
        let child = PawnMovementOverrides { walkable_floor_z: Some(0.25), ..PawnMovementOverrides::default() };
        cdos.insert_package_fixture("pawn_parent", package("shootercharacter", parent));
        cdos.insert_package_fixture("pawn_child", package("pawn_parent", child));
        let (native, pawn) = cdos.resolve_pawn_movement("Pawn_Child_C", None).unwrap();
        assert_eq!(native, NativePawnClass::ShooterCharacter);
        assert_eq!(pawn.capsule, CapsuleShape::new(45.0, 88.0));
        assert_eq!(pawn.running_speed_modifier, 2.0);
        assert_eq!(pawn.config.max_walk_speed, 400.0);
        assert_eq!(pawn.config.walkable_floor_z, 0.25);
        // Native constructors the Blueprints leave alone.
        assert_eq!(pawn.config.max_simulation_iterations, 5);
        assert_eq!(pawn.config.minimum_impulse_to_apply, 0.0);
        assert_eq!(pawn.config.out_of_water_z, 550.0);
        assert_eq!(pawn.config.max_swim_speed, 300.0);
    }

    #[test]
    fn unresolved_chain_is_an_error_not_a_default() {
        let cdos = CdoRegistry::new();
        let err = cdos.resolve_pawn_movement("PlayerPawnTest_Male_C", None).unwrap_err();
        assert_eq!(err.stopped_at.as_deref(), Some("playerpawntest_male"));
    }

    #[test]
    fn dino_native_constructor_chain() {
        let dino = PawnMovementDefaults::native(NativePawnClass::PrimalDinoCharacter);
        assert_eq!(dino.capsule, CapsuleShape::new(34.0, 88.0));
        assert_eq!(dino.running_speed_modifier, 1.5);
        assert_eq!(dino.config.max_simulation_iterations, 1);
        assert_eq!(dino.config.max_acceleration, 10000.0);
        assert_eq!(dino.config.max_step_height, 70.0);
        assert_eq!(dino.config.buoyancy, 0.94);
        assert!(!dino.config.always_check_floor);
        assert!(dino.config.is_dino);
        assert_eq!(dino.config.jump_out_of_water_pitch, -20.0);
        assert_eq!(dino.config.max_out_of_water_step_height, 77.0);
    }
}
