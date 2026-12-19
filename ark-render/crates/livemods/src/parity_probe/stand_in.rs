//! The parity route's stand-in player: what the server needs to see to keep wild dinos awake and
//! moving around a spot the way it does for a connected player (`ark_server_abi::sim::WILD_AI_WAKE`).
//! A pawn alone, a bare position, or unstasising dinos by hand all leave them parked; it takes a
//! player controller in the world settings' controller list whose pawn is a valid unstasis caster.
use ark_server_abi::reflect;
use ark_server_abi::sim::{mark_controlled_now, set_actor_tick_enabled, set_component_tick_enabled, tick_stasis_at};
use ark_server_abi::ue::{FVector, is_canonical_ptr};

/// Pawn plus controller; both 0 when they did not spawn.
pub struct StandIn {
    pub pawn: usize,
    pub pc: usize,
    initial_team: Option<i32>,
}

impl StandIn {
    /// Spawns the pawn and a connectionless player controller at `at`, and points the controller's
    /// `Pawn` at it (the stasis check's viewer is the controller's pawn). Game thread only.
    pub fn spawn(world: usize, at: FVector) -> StandIn {
        let pawn = crate::probe::spawn_test_player(world, at);
        let pc = if pawn != 0 { crate::probe::spawn_stand_in_controller(world, at) } else { 0 };
        if pc != 0 && !reflect::set::<usize>(pc, "Pawn", pawn) {
            eprintln!("parity: stand-in controller has no Pawn field; dinos will stay parked");
        }
        StandIn { pawn, pc, initial_team: None }
    }

    /// Only called on a disposable observation map. Restore before the
    /// ordinary cleanup, which identifies synthetic pawns by team.
    pub(super) fn observe_team(&mut self, team: i32) {
        if self.initial_team.is_none() && self.ok()
            && let Some(old) = reflect::get::<i32>(self.pawn, "TargetingTeam")
            && reflect::set(self.pawn, "TargetingTeam", team)
        {
            self.initial_team = Some(old);
        }
    }

    pub fn ok(&self) -> bool {
        self.pawn != 0 && self.pc != 0 && reflect::get::<usize>(self.pc, "Pawn") == Some(self.pawn)
    }

    /// Every tick: the pawn counts as a character with a controller this instant (so it is a valid
    /// unstasis caster), stays alive, and wakes its surroundings like a ticking player character.
    pub fn tick(&self, world: usize, at: FVector) {
        if self.pawn == 0 {
            return;
        }
        mark_controlled_now(world, self.pawn);
        crate::probe::heal_player(self.pawn);
        tick_stasis_at(world, self.pawn, at);
    }

    pub fn place(&self, at: FVector) {
        if self.pawn != 0 {
            crate::probe::teleport(self.pawn, at);
        }
    }

    pub fn destroy(self, world: usize) {
        if let Some(team) = self.initial_team && self.ok() {
            reflect::set(self.pawn, "TargetingTeam", team);
        }
        if self.pc != 0 {
            reflect::set::<usize>(self.pc, "Pawn", 0);
            crate::probe::destroy_actor(self.pc);
        }
        if self.pawn != 0 {
            crate::probe::destroy_stand_ins(world);
        }
    }
}

/// The negative control (`freeze_wild 1`): a wild dino whose AI controller and movement component no
/// longer tick. Returns what it switched off, to switch back on at the end.
pub fn freeze(dino: usize) -> Vec<(usize, bool)> {
    let mut off = Vec::new();
    if let Some(c) = reflect::get::<usize>(dino, "Controller").filter(|&c| is_canonical_ptr(c))
        && set_actor_tick_enabled(c, false)
    {
        off.push((c, true));
    }
    if let Some(cm) = reflect::get::<usize>(dino, "CharacterMovement").filter(|&c| is_canonical_ptr(c))
        && set_component_tick_enabled(cm, false)
    {
        off.push((cm, false));
    }
    off
}

/// Switches back on what `freeze` switched off (`true`: an actor, `false`: a component).
pub fn thaw(off: &[(usize, bool)]) {
    for &(p, actor) in off {
        if actor {
            set_actor_tick_enabled(p, true);
        } else {
            set_component_tick_enabled(p, true);
        }
    }
}
