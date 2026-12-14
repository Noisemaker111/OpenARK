//! Server simulation controls and readers for A/B runs: the stasis wake a player's character makes,
//! the empty-map 3 Hz switch, arkfix's live fix mask, the world clock and an actor's stasis state.
use crate::offsets::{
    ACTOR_LAST_UNSTASIS_FRAME, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ALLOW_LOWER_FPS_WHEN_EMPTY,
    GUNSTASIS_FRAME_COUNTER, SET_ACTOR_TICK_ENABLED, SET_COMP_TICK_ENABLED, SET_COMP_TICK_ENABLED_PROLOGUE,
    SHOOTER_CHAR_TIME_SINCE_LAST_CONTROLLER, TICK_STASIS_FOR_CHARACTER, TICK_STASIS_FOR_CHARACTER_PROLOGUE,
    VSLOT_ACTOR_UNSTASIS, WORLD_TIME_SECONDS, prologue_ok,
};
use crate::ue::{FVector, is_canonical_ptr};
use std::sync::atomic::AtomicU64;

/// `TickStasisForCharacter` is the shipping function, or arkfix's `jmp` into its hook of it.
pub fn tick_stasis_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| unsafe {
        prologue_ok(TICK_STASIS_FOR_CHARACTER, TICK_STASIS_FOR_CHARACTER_PROLOGUE)
            || *(TICK_STASIS_FOR_CHARACTER as *const u8) == 0xE9
    })
}

/// Wakes the world around `at` the way a player's character does each tick: `character` is the
/// pawn whose tick this is (0 = a bare position, which measured inert live). Goes through arkfix's
/// hook when it has one, like a real player. Game thread only.
pub fn tick_stasis_at(world: usize, character: usize, at: FVector) -> bool {
    if !is_canonical_ptr(world) || !tick_stasis_ok() {
        return false;
    }
    let f: extern "C" fn(usize, usize, FVector) = unsafe { std::mem::transmute(TICK_STASIS_FOR_CHARACTER) };
    f(world, character, at);
    true
}

/// Stamps `character` as having had a controller at this world time, so
/// `AShooterCharacter::IsValidUnStasisCaster` holds for it (a player's character qualifies through
/// its controller; a stand-in pawn has none). Game thread only.
pub fn mark_controlled_now(world: usize, character: usize) -> bool {
    if !is_canonical_ptr(world) || !is_canonical_ptr(character) {
        return false;
    }
    unsafe { *((character + SHOOTER_CHAR_TIME_SINCE_LAST_CONTROLLER) as *mut f64) = world_time_seconds(world) };
    true
}

/// One way of standing in for a player at a spot, and what the wild dinos within 250 m did:
/// per-second averages over the mode's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WakeMeasure {
    pub mode: &'static str,
    pub how: &'static str,
    pub near: u32,
    pub awake: u32,
    pub moving: u32,
    pub targeting: u32,
}

/// What wakes wild AI on a dedicated server (measured 2026-12-14, testmap pwake1 from the live
/// TheIsland save, default arkfix mask, 115-119 Hz, 25-45 s per mode at seeded wild-dino spots;
/// `bun tools/parity/wake.ts <testmap>` re-measures it). A stasised wild dino has no AI controller.
/// `AWorldSettings::ShouldStasis` (Windows 0x27616c0) stasises an actor unless some player
/// controller in the world settings' controller list (`ActorLists[8]`, added by
/// `AShooterPlayerController::PostInitializeComponents`) has a pawn that is a valid unstasis caster
/// within the actor's range; `AShooterCharacter::IsValidUnStasisCaster` (Linux 0xd512f0) wants its
/// `LastController` to possess it or `TimeSinceLastController` to be recent. So a connectionless
/// player controller whose `Pawn` is the stand-in, plus the stand-in stamped as controlled every tick,
/// is a player as far as stasis goes; nothing less is.
pub const WILD_AI_WAKE: &[WakeMeasure] = &[
    WakeMeasure { mode: "none", how: "nothing", near: 70, awake: 0, moving: 0, targeting: 0 },
    WakeMeasure { mode: "bare", how: "TickStasisForCharacter(world, null, spot) every tick", near: 53, awake: 0, moving: 0, targeting: 0 },
    WakeMeasure { mode: "pawn", how: "stand-in pawn + TickStasisForCharacter(world, pawn, spot) (every parity record before Stage 105)", near: 129, awake: 0, moving: 0, targeting: 0 },
    WakeMeasure { mode: "caster", how: "pawn stamped as controlled + TickStasisForCharacter, no controller", near: 70, awake: 0, moving: 0, targeting: 0 },
    WakeMeasure { mode: "pc", how: "connectionless player controller, no pawn", near: 70, awake: 0, moving: 0, targeting: 0 },
    // Unstasised by hand every tick: the game stasises each one again ~10 times a second (520
    // re-stasised per second for 53 dinos), so they never get to move.
    WakeMeasure { mode: "direct", how: "every near dino and its controller unstasised every tick", near: 53, awake: 53, moving: 0, targeting: 0 },
    WakeMeasure { mode: "direct_pawn", how: "direct + stand-in pawn", near: 16, awake: 16, moving: 0, targeting: 2 },
    WakeMeasure { mode: "pc_pawn", how: "player controller whose Pawn is the stand-in, stand-in stamped as controlled", near: 61, awake: 61, moving: 50, targeting: 16 },
];

/// The measured way that keeps wild AI running ([`WILD_AI_WAKE`]).
pub fn wild_ai_wakes(mode: &str) -> bool {
    WILD_AI_WAKE.iter().any(|m| m.mode == mode && m.moving > 0)
}

/// `AActor::SetActorTickEnabled`. Game thread only.
pub fn set_actor_tick_enabled(actor: usize, on: bool) -> bool {
    if !is_canonical_ptr(actor) {
        return false;
    }
    let f: extern "C" fn(usize, bool) = unsafe { std::mem::transmute(SET_ACTOR_TICK_ENABLED) };
    f(actor, on);
    true
}

/// `UActorComponent::SetComponentTickEnabled`, refused when the prologue is not the shipping one.
/// Game thread only.
pub fn set_component_tick_enabled(component: usize, on: bool) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !is_canonical_ptr(component) || !*OK.get_or_init(|| unsafe { prologue_ok(SET_COMP_TICK_ENABLED, SET_COMP_TICK_ENABLED_PROLOGUE) }) {
        return false;
    }
    let f: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_COMP_TICK_ENABLED) };
    f(component, on as u8);
    true
}

/// `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected`; `None` when the byte is not 0/1 (wrong build).
pub fn low_fps_when_empty() -> Option<bool> {
    match unsafe { (ALLOW_LOWER_FPS_WHEN_EMPTY as *const u8).read_volatile() } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Sets the empty-map switch; refused unless the byte reads as a bool.
pub fn set_low_fps_when_empty(on: bool) -> bool {
    if low_fps_when_empty().is_none() {
        return false;
    }
    unsafe { (ALLOW_LOWER_FPS_WHEN_EMPTY as *mut u8).write_volatile(on as u8) };
    true
}

/// arkfix's exported per-fix mask (`arkfix_mask`, the gen-1 host copy every hot-swapped gen reads).
pub fn arkfix_mask() -> Option<&'static AtomicU64> {
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_mask".as_ptr()) } as *const AtomicU64;
    (!p.is_null()).then(|| unsafe { &*p })
}

/// `UWorld::TimeSeconds`.
pub fn world_time_seconds(world: usize) -> f64 {
    if !is_canonical_ptr(world) {
        return 0.0;
    }
    unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) }
}

/// `AActor` stasis bit: the actor is parked until a player comes near.
pub fn is_stasised(actor: usize) -> bool {
    is_canonical_ptr(actor) && unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT != 0
}

/// Wakes one actor the way census's viewer sweep does: stamps the unstasis frame, then calls the
/// actor's virtual unstasis if it is stasised. A null-character `TickStasisForCharacter` wakes
/// almost nothing (measured live: 100 dinos within 250 m of the hover spot, 1 awake), so the
/// parity probe unstasises the dinos near its viewer directly. Game thread only.
pub fn unstasis_actor(actor: usize) {
    if !is_canonical_ptr(actor) {
        return;
    }
    let frame = unsafe { *(GUNSTASIS_FRAME_COUNTER as *const i32) };
    unsafe { *((actor + ACTOR_LAST_UNSTASIS_FRAME) as *mut i32) = frame };
    if !is_stasised(actor) {
        return;
    }
    let vt = unsafe { *(actor as *const *const usize) };
    if vt.is_null() {
        return;
    }
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(*vt.byte_add(VSLOT_ACTOR_UNSTASIS)) };
    f(actor);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parity route's stand-in (livemods parity_probe/stand_in.rs) is the one measured way that
    /// keeps wild AI running; everything the probe tried before left the dinos parked.
    #[test]
    fn only_a_controller_with_a_caster_pawn_keeps_wild_ai_running() {
        let moving: Vec<&str> = WILD_AI_WAKE.iter().filter(|m| m.moving > 0).map(|m| m.mode).collect();
        assert_eq!(moving, ["pc_pawn"]);
        assert!(wild_ai_wakes("pc_pawn") && !wild_ai_wakes("pawn") && !wild_ai_wakes("direct"));
        assert!(WILD_AI_WAKE.iter().all(|m| m.awake <= m.near && m.moving <= m.awake));
    }
}
