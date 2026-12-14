//! Registering the server's online session (Steam + EOS) from a handover standby's gate.
//!
//! `AShooterGameSession::RegisterServer` creates the online session; its Steam half queues the
//! online thread's CreateServer task, which calls `LogOnAnonymous`, and the Steam ID (A2S
//! OWNINGID, which reconnecting clients wait for) exists ~1 s later. The game never calls it
//! directly at boot: a game-session function (Linux `0x26414f0`) runs `ProcessAutoLogin` and then
//! arms a world timer for vtable slot `+0xac0` (`mov [rbx+0x18],0xac1` at `0x2641569`). World
//! timers only run in `UWorld::Tick`, so a standby parked at its first `GameMode::Tick` started
//! its logon only after the swap (testmap hspeed, Dec 14 2026: CreateServer queued from
//! `FTimerManager::Tick` 1.25 s after the swap, OWNINGID 3.7 s after it).
//!
//! [`register_early`] calls it at the gate instead; [`register_server_hook`] then skips the one
//! call the armed timer makes, so the session is created exactly once.
use crate::reflect;
use crate::ue::{is_canonical_ptr, is_valid_uobj};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// `AShooterGameSession::RegisterServer()` (vtable `+0xac0`).
pub const REGISTER_SERVER: usize = 0xec_1f30;
/// Whole instructions: `push rbp; mov rbp,rsp; push r15; push r14; push r12; push rbx`.
pub const REGISTER_SERVER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];

/// The original `RegisterServer` (trampoline), published by the hook install.
pub static ORIG_REGISTER_SERVER: AtomicUsize = AtomicUsize::new(0);
static SKIP_ARMED_CALL: AtomicBool = AtomicBool::new(false);

/// Hook replacement for `RegisterServer`: skips the first call after [`register_early`] (the
/// armed first-tick timer), passes every other call through.
pub extern "C" fn register_server_hook(session: usize) {
    if SKIP_ARMED_CALL.swap(false, Ordering::AcqRel) {
        eprintln!("ark-server-abi: RegisterServer already ran at the handover gate; skipping the first-tick call");
        return;
    }
    let orig = ORIG_REGISTER_SERVER.load(Ordering::Acquire);
    if orig != 0 {
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(session);
    }
}

/// Calls `RegisterServer` on `game_mode->GameSession` now. Game thread only; the hook must be
/// installed (`ORIG_REGISTER_SERVER` set) so the armed call is skipped.
pub fn register_early(game_mode: usize) -> Result<(), String> {
    let orig = ORIG_REGISTER_SERVER.load(Ordering::Acquire);
    if orig == 0 {
        return Err("RegisterServer hook not installed".into());
    }
    if !is_canonical_ptr(game_mode) {
        return Err("invalid GameMode pointer".into());
    }
    let Some(session) = reflect::get::<usize>(game_mode, "GameSession").filter(|&p| unsafe { is_valid_uobj(p) }) else {
        return Err("GameMode->GameSession is null or invalid".into());
    };
    SKIP_ARMED_CALL.store(true, Ordering::Release);
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(orig) };
    f(session);
    Ok(())
}
