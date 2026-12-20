use super::{GameplayWorld, set_world_i32_prop};
use ark_gameplay::GameStateConfig;
use ark_package::level::DayCycleTrack;
use ark_world::{World, store::ObjectId};

pub(super) struct DayCycleClock {
    track: DayCycleTrack,
    position: f32,
    last_nonzero_time: f32,
    saved_actor: Option<ObjectId>,
    advanced: bool,
}

impl DayCycleClock {
    fn time_at(length: f32, position: f32) -> f32 {
        (position / length).clamp(0.0, 1.0) * 86_400.0
    }

    pub(super) fn seek(&mut self, time: f32) {
        self.position = (time / 86_400.0).clamp(0.0, 1.0) * self.track.length;
        self.last_nonzero_time = time;
        self.advanced = true;
    }

    fn play_rate(&self, settings: &GameStateConfig) -> f32 {
        // Windows AShooterGameState::GetMatineePlayRate reads the game-state scale
        // and then the matching APrimalWorldSettings scale. The native
        // ADayCycleManager rate override returns the calculated value.
        let t = &self.track;
        let time = Self::time_at(t.length, self.position);
        let rate = (t.play_rate * settings.day_cycle_speed_scale) * t.world_cycle_scale;
        let phase = if time > t.dawn && time < t.dusk {
            (0.77 * settings.day_time_speed_scale) * t.world_day_scale
        } else {
            settings.night_time_speed_scale * t.world_night_scale
        };
        rate * phase
    }

    pub(super) fn advance(&mut self, dt: f32, settings: &GameStateConfig) -> (f64, bool) {
        let delta = self.play_rate(settings) * dt;
        let next = self.position + delta;
        if next.is_finite() {
            let length = self.track.length;
            self.advanced |= next != self.position;
            // StepInterp preserves a position exactly at the last key. Wrap
            // only after passing it, retaining the exact first subtraction.
            self.position = if next <= length {
                next
            } else if next - length <= length {
                next - length
            } else {
                let remainder = next % length;
                if remainder == 0.0 { length } else { remainder }
            };
        }
        let time = Self::time_at(self.track.length, self.position);
        // ADayCycleManager::Tick keeps the last nonzero time across midnight.
        let new_day = time != 0.0 && time < self.last_nonzero_time;
        if time != 0.0 {
            self.last_nonzero_time = time;
        }
        (f64::from(time), new_day)
    }
}

pub(super) fn saved_game_state(world: &World) -> Option<ObjectId> {
    world.objects().iter_ids().find(|&id| {
        world.objects().is_active(id)
            && world.objects().class_of(id).is_some_and(|class| {
                let name = world.names().resolve(class);
                name.eq_ignore_ascii_case("ShooterGameState")
                    || crate::cdo_compiler::name_has_token(&name.to_ascii_lowercase(), "shootergamestate")
            })
    })
}

impl GameplayWorld {
    pub(crate) fn load_day_cycle_track(
        &mut self,
        track: DayCycleTrack,
        world: &World,
        map_package: &str,
        restored: bool,
    ) {
        let map = map_package.rsplit('/').next().unwrap_or(map_package);
        let objects = world.objects();
        let names = world.names();
        let mut saved = objects.iter_ids().filter(|&id| {
            objects.is_active(id)
                && objects.class_of(id).is_some_and(|c| names.resolve(c) == "MatineeActor")
                && objects
                    .names_of(id)
                    .and_then(|chain| chain.first())
                    .is_some_and(|&name| names.resolve(name) == track.actor_name)
                && objects
                    .data_file_index_of(id)
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| world.envelope().data_files.get(index))
                    .is_some_and(|file| file.is_ascii(map))
        });
        let saved_actor = saved.next().filter(|_| saved.next().is_none());
        let saved_position = saved_actor
            .and_then(|id| objects.get_f32(id, names, "InterpPosition"))
            .filter(|p| p.is_finite() && (0.0..=track.length).contains(p));
        let position = if restored {
            saved_position.unwrap_or_else(|| (self.day_time_s as f32 / 86_400.0) * track.length)
        } else {
            track.start_position
        };
        let time = DayCycleClock::time_at(track.length, position);
        self.day_cycle_clock = Some(DayCycleClock {
            track,
            position,
            last_nonzero_time: time,
            saved_actor,
            advanced: false,
        });
        if !restored {
            self.set_day_time(f64::from(time));
        }
    }

    /// Update the placed actor and the GameState already present in this save.
    pub(crate) fn persist_day_cycle(&self, world: &mut World) {
        let Some(clock) = self.day_cycle_clock.as_ref().filter(|clock| clock.advanced) else {
            return;
        };
        if let Some(actor) = clock.saved_actor {
            world.set_prop_f32(actor, "InterpPosition", clock.position);
        }
        if let Some(state) = saved_game_state(world) {
            world.set_prop_f32(state, "DayTime", self.day_time_s as f32);
            set_world_i32_prop(world, state, "DayNumber", self.day_number);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics_bridge::PhysicsWorld;
    use ark_gameplay::ServerRules;

    fn island_track() -> DayCycleTrack {
        DayCycleTrack {
            actor_name: "Matinee_DayTime".into(),
            length: 10.3,
            play_rate: 0.0034,
            start_position: 3.0,
            dawn: 18_900.0,
            dusk: 73_440.0,
            world_cycle_scale: 1.0,
            world_day_scale: 1.0,
            world_night_scale: 1.0,
        }
    }

    #[test]
    fn stock_clock_uses_the_day_and_night_rates_and_wraps_once() {
        let mut world = World::new();
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let mut gameplay = GameplayWorld::new(ServerRules::default());
        gameplay.load_day_cycle_track(island_track(), &world, "/Game/Maps/TheIsland", false);
        assert!((gameplay.day_time_s - 25_165.05).abs() < 0.02);

        for (time, expected) in [(43_200.0, 43_221.96), (0.0, 28.52), (86_390.0, 18.52)] {
            gameplay.day_time_s = time;
            world.tick(1.0);
            gameplay.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            // The stock walk and crossbow traces independently measured about
            // 21.96 and 28.52 game seconds per elapsed second in these phases.
            assert!((gameplay.day_time_s - expected).abs() < 0.02);
        }
        assert_eq!(gameplay.day_number, 2);

        world.clock_mut().set_paused(true);
        world.tick(1.0);
        let before = gameplay.day_time_s;
        gameplay.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        assert_eq!(gameplay.day_time_s, before);
        assert_eq!(gameplay.day_number, 2);
    }

    #[test]
    fn day_cycle_rejoin_restores_the_placed_actors_position() {
        let mut seed = World::new();
        let state = seed.spawn_actor("ShooterGameState", [0.0; 6]);
        seed.set_prop_f32(state, "DayTime", 43_198.0);
        set_world_i32_prop(&mut seed, state, "DayNumber", 7);
        let clock = seed.spawn_actor("MatineeActor", [0.0; 6]);
        seed.set_prop_f32(clock, "InterpPosition", 5.15);
        let mut track = island_track();
        track.actor_name = seed.objects().full_name(clock, seed.names()).unwrap();

        let mut save = seed.export_save();
        let actor = save
            .objects
            .iter()
            .position(|o| save.name(o.class) == "MatineeActor")
            .unwrap();
        save.objects[actor].from_data_file = 1;
        save.data_files.push(ark_save::ArkStr::new("TheIsland"));
        let (mut world, _) = World::load_save_bytes(&ark_save::write(&save)).unwrap();
        let mut gameplay = GameplayWorld::new(ServerRules::default());
        gameplay.adopt_saved_day_clock(&world);
        gameplay.load_day_cycle_track(track.clone(), &world, "/Game/Maps/TheIsland", true);
        assert_eq!(gameplay.day_time_s, 43_198.0);
        assert_eq!(gameplay.day_cycle_clock.as_ref().unwrap().position, 5.15);

        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        world.tick(1.0);
        gameplay.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        assert!((gameplay.day_time_s - 43_221.96).abs() < 0.02);
        gameplay.persist_day_cycle(&mut world);
        let (reopened, _) = World::load_save_bytes(&world.export_save_bytes()).unwrap();
        let mut rejoin = GameplayWorld::new(ServerRules::default());
        rejoin.adopt_saved_day_clock(&reopened);
        rejoin.load_day_cycle_track(track, &reopened, "/Game/Maps/TheIsland", true);
        assert_eq!(rejoin.day_time_s, gameplay.day_time_s);
        assert_eq!(rejoin.day_number, 7);
        assert_eq!(
            rejoin.day_cycle_clock.unwrap().position,
            gameplay.day_cycle_clock.unwrap().position
        );
    }
}
