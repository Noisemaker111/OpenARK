//! A saved pawn can queue its flight decision before it has a controller.
//! SpawnDefaultController (006981e0) returns during a normal save load.
//! Unstasis (006003d0) spawns it for a conscious pawn. Specialize the cooked
//! BeginPlay + next-tick delegate once per class, then apply the effects at
//! possession. No Blueprint, unsupported input or failed call means no inference.
use super::{DinoAIController, GameplayWorld, ObjectId, World, set_world_bool_prop};
use ark_bpvm::{FunctionTarget, MemoryHost, ObjectId as Id, Value, Vm, VmError, VmHost};
use ark_package::Package;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DeferredTakeoff {
    landing_z: Option<f32>,
    land_chance: Option<f32>,
}

impl DeferredTakeoff {
    pub(super) fn on_possession(
        &self,
        game: &GameplayWorld,
        world: &mut World,
        id: ObjectId,
        ai: &mut DinoAIController,
    ) {
        let flag = |key| world.objects().get_bool(id, world.names(), key) == Some(true);
        if ai.is_tamed
            || ai.has_rider
            || flag("bIsDead")
            || flag("bIsSleeping")
            || game.players.values().any(|p| p.mounted_dino == Some(id))
            || game
                .statuses
                .get(&id)
                .is_some_and(|s| s.flags.unconscious || s.current_values[0] <= 0.)
        {
            return;
        }
        ai.find_landing_position_z_offset = self.landing_z;
        ai.seeking_percent_chance_to_land = self.land_chance;
        // SetFlight (0065bfc0). Restrict this to plain initial possession:
        // custom CanFly, live buff predicates and montage state need their
        // own execution. The takeoff impulse belongs to a later tick.
        if flag("bIsBaby") || flag("bIsFlying") || game.buffs.get(&id).is_some_and(|b| !b.active.is_empty()) {
            return;
        }
        set_world_bool_prop(world, id, "bIsFlying", true);
    }
}

pub(crate) fn deferred_takeoff(pkg: &Package, bytes: &[u8]) -> Option<DeferredTakeoff> {
    let mut memory = MemoryHost::new();
    let classes = ark_bpvm::load_package(pkg, bytes, &mut memory).ok()?.classes;
    let [class] = classes.as_slice() else { return None };
    let mut host = FlightHost::new(memory, class);
    host.evaluate().ok().flatten()
}

// Only deterministic, pawn-local control flow is eligible. Unknown native
// calls and reads of unstaged actor properties invalidate the entire result.
struct FlightHost {
    memory: MemoryHost,
    pawn: Id,
    system: Id,
    controller: Option<Id>,
    tamed: bool,
    callback: Option<String>,
    requested: bool,
    unsupported_object: bool,
    effects: DeferredTakeoff,
}

impl FlightHost {
    fn new(mut memory: MemoryHost, class: &str) -> Self {
        let pawn = memory.spawn_object("Pawn", class);
        let system = memory.spawn_object("Default__KismetSystemLibrary", "KismetSystemLibrary");
        Self {
            memory,
            pawn,
            system,
            controller: None,
            tamed: true,
            callback: None,
            requested: false,
            unsupported_object: false,
            effects: Default::default(),
        }
    }

    fn evaluate(&mut self) -> Result<Option<DeferredTakeoff>, VmError> {
        let vm = Vm {
            step_limit: 4096,
            call_depth_limit: 32,
        };
        let pawn = self.pawn;
        // Require the tame branch to exit without requesting either effect.
        vm.call_by_name(self, pawn, "ReceiveBeginPlay", &mut [])?;
        if self.requested || self.callback.is_some() {
            return Ok(None);
        }
        self.memory
            .objects
            .get_mut(&pawn)
            .ok_or(VmError::ObjectNotFound(pawn))?
            .properties
            .clear();
        self.tamed = false;
        vm.call_by_name(self, pawn, "ReceiveBeginPlay", &mut [])?;
        let Some(callback) = self.callback.take() else {
            return Ok(None);
        };
        // A one-shot timer that simply exits while stasised cannot be
        // postponed until possession. Require a self-rescheduling retry.
        vm.call_by_name(self, pawn, &callback, &mut [])?;
        if self.requested || self.callback.take().as_deref() != Some(&callback) {
            return Ok(None);
        }
        self.controller = Some(self.memory.spawn_object("Controller", "PrimalDinoAIController"));
        vm.call_by_name(self, pawn, &callback, &mut [])?;
        Ok((self.requested && self.callback.is_none() && !self.unsupported_object).then_some(self.effects))
    }
}

fn unsupported(name: &str) -> VmError {
    VmError::NativeCallFailed {
        name: name.into(),
        detail: "unsupported flight initialization".into(),
    }
}

impl VmHost for FlightHost {
    fn get_property(&self, id: Id, name: &str) -> Result<Value, VmError> {
        // Let evaluates its destination before assigning it.
        if id == self.pawn && (name.starts_with("CallFunc_") || name.starts_with("K2Node_")) {
            return self.memory.get_property(id, name);
        }
        if Some(id) == self.controller && matches!(name, "FindLandingPositionZOffset" | "SeekingPercentChanceToLand") {
            return Ok(Value::None);
        }
        Err(unsupported(name))
    }

    fn set_property(&mut self, id: Id, name: &str, value: Value) -> Result<(), VmError> {
        if id == self.pawn && (name.starts_with("CallFunc_") || name.starts_with("K2Node_")) {
            return self.memory.set_property(id, name, value);
        }
        if Some(id) == self.controller
            && let Value::Float(v) = value
            && v.is_finite()
        {
            match name {
                "FindLandingPositionZOffset" => self.effects.landing_z = Some(v),
                "SeekingPercentChanceToLand" => self.effects.land_chance = Some(v),
                _ => return Err(unsupported(name)),
            }
            return Ok(());
        }
        Err(unsupported(name))
    }

    fn get_class_name(&self, id: Id) -> Option<String> {
        self.memory.get_class_name(id)
    }

    fn resolve_object(&mut self, path: &str) -> Option<Id> {
        let result = self.memory.resolve_object(path);
        self.unsupported_object |= result != Some(self.system);
        result
    }

    fn resolve_function(&self, obj: Option<Id>, hint: Option<&str>, name: &str) -> Option<FunctionTarget> {
        if let Some(bp @ FunctionTarget::Blueprint(_)) = self.memory.resolve_function(obj, hint, name) {
            return Some(bp);
        }
        Some(FunctionTarget::Native {
            class_hint: hint.map(str::to_owned),
            func_name: name.into(),
        })
    }

    fn call_native(
        &mut self,
        target: Option<Id>,
        _: Option<&str>,
        name: &str,
        args: &mut [Value],
    ) -> Result<Option<Value>, VmError> {
        use Value::{Bool, Delegate, Object};
        match (name, args) {
            ("IsServer", [_]) if target == Some(self.system) => Ok(Some(Bool(true))),
            ("BPIsTamed", []) if target == Some(self.pawn) => Ok(Some(Bool(self.tamed))),
            ("GetController", []) if target == Some(self.pawn) => Ok(Some(Object(self.controller))),
            ("K2_SetTimerForNextTickDelegate", [Delegate(d), Bool(false)])
                if target == Some(self.system) && d.object == Some(self.pawn) && self.callback.is_none() =>
            {
                self.callback = Some(d.function.clone());
                Ok(None)
            }
            ("SetFlight", [Bool(true), Bool(false), Bool(false)]) if target == Some(self.pawn) => {
                self.requested = true;
                Ok(None)
            }
            _ => Err(unsupported(name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::gameplay_world::{AiActorId, AiVec3, ServerRules, UnstasisCaster, set_world_u32_prop};

    #[test]
    fn distant_corner_wakes_a_grounded_flyer_without_forcing_flight() {
        let mut world = World::new();
        let mut game = GameplayWorld::new(ServerRules::default());
        // Same distance as the corner, but outside the native query along Y.
        let id = world.spawn_actor("Ptero_Character_BP_C", [11_508., 23_263., 45., 0., 0., 0.]);
        set_world_u32_prop(&mut world, id, "TargetingTeam", 1);
        game.hydrate_from_world(&mut world, 15.);
        let caster = |p| UnstasisCaster::player_with_pawn(AiActorId(1), AiActorId(2), p);
        let radius = 11_508_f32.hypot(23_263.);
        let outside = caster(AiVec3::new(11_508., 23_263. - radius, 0.));
        game.update_stasis_bubble(&mut world, &[outside]);
        assert!(!game.active_dinos.contains_key(&id));
        let corner = caster(AiVec3::ZERO);
        game.update_stasis_bubble(&mut world, &[corner]);
        assert!(game.active_dinos.contains_key(&id));
        let tick = game.dino_stubs[&id].tick_id;
        assert!(tick.is_some());
        game.update_stasis_bubble(&mut world, &[corner]);
        assert_eq!(game.dino_stubs[&id].tick_id, tick);
        assert_ne!(world.objects().get_bool(id, world.names(), "bIsFlying"), Some(true));
        game.update_stasis_bubble(&mut world, &[outside]);
        assert!(!game.active_dinos.contains_key(&id));
    }

    #[test]
    fn possession_preserves_world_height_inside_the_wake_radius() {
        let mut world = World::new();
        let mut game = GameplayWorld::new(ServerRules::default());
        let z = -14_000.;
        let pos = [22_000., 0., z, 0., 0., 0.];
        let id = world.spawn_actor("Ptero_Character_BP_C", pos);
        set_world_u32_prop(&mut world, id, "TargetingTeam", 50_000);
        game.hydrate_from_world(&mut world, 15.);
        let caster = UnstasisCaster::player_with_pawn(AiActorId(1), AiActorId(2), AiVec3::new(0., 0., z));
        game.update_stasis_bubble(&mut world, &[caster]);
        let controller = &game.active_dinos[&id];
        assert_eq!(controller.pos.z, z);
        assert_eq!(controller.config.habitat.clamp_position(controller.pos).z, z);
        assert_eq!(world.objects().location_of(id), Some(pos));
        assert_eq!(world.objects().get_bool(id, world.names(), "bIsFlying"), None);
    }

    #[test]
    fn only_a_pending_wild_takeoff_runs_on_first_possession() {
        let mut world = World::new();
        let mut game = GameplayWorld::new(ServerRules::default());
        let mut spawn = |class: &str, team, pending| {
            let id = world.spawn_actor(class, [0.; 6]);
            set_world_u32_prop(&mut world, id, "TargetingTeam", team);
            if pending {
                game.deferred_takeoffs.insert(
                    id,
                    DeferredTakeoff {
                        landing_z: Some(0.),
                        land_chance: Some(0.),
                    },
                );
            }
            id
        };
        let wild = spawn("Ptero_Character_BP_C", 49_999, true);
        let no_event = spawn("Ptero_Character_BP_C", 49_999, false);
        let tame = spawn("Ptero_Character_BP_C", 50_000, true);
        let flying = spawn("Argent_Character_BP_C", 50_000, true);
        let fish = spawn("Coel_Character_BP_C", 4, false);
        let sleeping = spawn("Ptero_Character_BP_C", 4, true);
        let baby = spawn("Ptero_Character_BP_C", 4, true);
        let dead = spawn("Ptero_Character_BP_C", 4, true);
        for (id, key) in [
            (flying, "bIsFlying"),
            (sleeping, "bIsSleeping"),
            (baby, "bIsBaby"),
            (dead, "bIsDead"),
        ] {
            set_world_bool_prop(&mut world, id, key, true);
        }
        let state = |w: &World, id| w.objects().get_bool(id, w.names(), "bIsFlying");
        game.hydrate_from_world(&mut world, 15.);
        assert_eq!(state(&world, wild), None);
        assert_eq!(state(&world, flying), Some(true));
        let caster = UnstasisCaster::player_with_pawn(AiActorId(1), AiActorId(2), AiVec3::ZERO);
        game.update_stasis_bubble(&mut world, &[caster]);
        assert_eq!(state(&world, wild), Some(true));
        assert_eq!(game.active_dinos[&wild].seeking_percent_chance_to_land, Some(0.));
        assert_eq!(game.active_dinos[&tame].seeking_percent_chance_to_land, None);
        assert_eq!(state(&world, flying), Some(true));
        for id in [no_event, tame, fish, sleeping, baby, dead] {
            assert_eq!(state(&world, id), None);
        }
        // A subsequent landing must survive another wake. The saved pawn's
        // one deferred BeginPlay callback has already completed.
        set_world_bool_prop(&mut world, wild, "bIsFlying", false);
        game.update_stasis_bubble(&mut world, &[]);
        game.update_stasis_bubble(&mut world, &[caster]);
        assert_eq!(state(&world, wild), Some(false));
    }

    #[test]
    fn missing_event_and_unsupported_native_calls_do_not_request_flight() {
        let mut host = FlightHost::new(MemoryHost::new(), "TestPawn");
        assert!(host.evaluate().is_err());
        assert!(!host.requested);
        assert!(host.get_property(host.pawn, "bIsFlying").is_err());
        let mut args = [Value::Bool(true), Value::Bool(true), Value::Bool(false)];
        assert!(host.call_native(Some(host.pawn), None, "SetFlight", &mut args).is_err());
        assert!(!host.requested);
    }

    #[test]
    #[ignore = "requires private cooked flyer package"]
    fn cooked_deferred_takeoff() {
        let bytes = std::fs::read(std::env::var_os("OPENARK_TEST_FLYER").unwrap()).unwrap();
        let pkg = Package::read(&bytes).unwrap();
        let mut memory = MemoryHost::new();
        let summary = ark_bpvm::load_package(&pkg, &bytes, &mut memory).unwrap();
        let mut host = FlightHost::new(memory, &summary.classes[0]);
        assert_eq!(
            host.evaluate().unwrap(),
            Some(DeferredTakeoff {
                landing_z: Some(0.),
                land_chance: Some(0.)
            })
        );
    }
}
