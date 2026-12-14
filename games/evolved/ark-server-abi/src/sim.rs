//! Server simulation controls and readers for A/B runs: the stasis wake a player's character makes,
//! the empty-map 3 Hz switch, arkfix's live fix mask, the world clock and an actor's stasis state.
use crate::offsets::{
    ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ALLOW_LOWER_FPS_WHEN_EMPTY, TICK_STASIS_FOR_CHARACTER,
    TICK_STASIS_FOR_CHARACTER_PROLOGUE, WORLD_TIME_SECONDS, prologue_ok,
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

/// Wakes the world around `at` the way a player's character does each tick (no character: a
/// viewer only). Goes through arkfix's hook when it has one, like a real player. Game thread only.
pub fn tick_stasis_at(world: usize, at: FVector) -> bool {
    if !is_canonical_ptr(world) || !tick_stasis_ok() {
        return false;
    }
    let f: extern "C" fn(usize, usize, FVector) = unsafe { std::mem::transmute(TICK_STASIS_FOR_CHARACTER) };
    f(world, 0, at);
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
