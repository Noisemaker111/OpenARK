//! A join that reaches a server needing a mod this client lacks fetches it and joins again,
//! instead of waiting on Steam until the connection times out.
//!
//! Why (ShooterGame.exe, 2026-12-13): `UEngine::TickWorldTravel` (0x2d7b9a0) walks the
//! pending game's needed mods; for one that `GetModInstallStatus` (subsystem slot 16,
//! 0x2d7bf79) doesn't report ready it calls `SubscribeAndInstall(id)` (slot 6, 0x2d7c07c),
//! sets `PendingNetGame+0xf0` and waits for Steam. With ARK uninstalled in Steam (Tiny)
//! Steam never downloads, so the join sat on "Installing 1 mod" until
//! `ConnectionTimeout ... Elapsed: 65.02` (Jon's Tiny log, The Island, mod 731604991 that
//! the server's A2S list left out).
//!
//! Fix: detour the default subsystem's `SubscribeAndInstall`. A call made by the engine
//! (not by modsync itself, see [`ours`]) while one of our joins is still connecting records
//! the mod. The join poll then takes the retry: it cancels the stuck travel, adds the mod to
//! what [`super::ready`] fetches for that server (anonymous SteamCMD on Tiny), and opens the
//! same address again once it is installed. A second miss of the same mods gives up and
//! lets the engine report the failure.
use core::ffi::c_void;
use std::cell::Cell;
use std::net::SocketAddrV4;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use game_toolkit::call::{GameFn, OrigSlot};

const SYM_ENGINE_SUBSCRIBE: &str = "?SubscribeAndInstall@FSteamEOSCompositeSubsystem@@UEAA_N_K@Z";
/// mov [rsp+8],rbx; push rdi; sub rsp,20h; cmp qword ptr [rcx+108h],0 (shipping exe 0x3af16c0).
const ENGINE_SUBSCRIBE_PROLOGUE: [u8; 18] =
    [0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0xb9, 0x08, 0x01, 0x00, 0x00, 0x00];
/// A join older than this is past the engine's 65 s connection timeout.
pub const WINDOW: Duration = Duration::from_secs(75);

type SubscribeFn = unsafe extern "system" fn(*mut c_void, u64) -> bool;
static ORIG: OrigSlot<SubscribeFn> = OrigSlot::new();
static HOOKED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static OURS: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with this thread's `SubscribeAndInstall` calls marked as modsync's own.
pub fn ours<R>(f: impl FnOnce() -> R) -> R {
    OURS.with(|c| c.set(true));
    let r = f();
    OURS.with(|c| c.set(false));
    r
}

struct Target {
    game: SocketAddrV4,
    line: String,
    opened: Instant,
}

#[derive(Default)]
struct State {
    target: Option<Target>,
    missing: Vec<u64>,
    /// Mods to fetch for a server on top of what its A2S rules list.
    extra: Vec<(SocketAddrV4, Vec<u64>)>,
    /// Mods already retried once per server.
    retried: Vec<(SocketAddrV4, Vec<u64>)>,
}

static STATE: Mutex<State> = Mutex::new(State { target: None, missing: Vec::new(), extra: Vec::new(), retried: Vec::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the join poll does with the mods the engine asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Nothing missing.
    None,
    /// Fetch these and join again.
    Retry(Vec<u64>),
    /// These were already retried once; leave the failure to the engine.
    GiveUp(Vec<u64>),
}

/// Pure: retry once per server for any mod not retried before.
pub fn decide(missing: &[u64], already_retried: &[u64]) -> Decision {
    if missing.is_empty() {
        Decision::None
    } else if missing.iter().any(|id| !already_retried.contains(id)) {
        Decision::Retry(missing.to_vec())
    } else {
        Decision::GiveUp(missing.to_vec())
    }
}

/// Pure: whether a `SubscribeAndInstall(id)` belongs to one of our joins still connecting.
pub fn counts_as_join_miss(ours: bool, join_age: Option<Duration>, connecting: bool, local: bool) -> bool {
    !ours && !local && connecting && join_age.is_some_and(|a| a < WINDOW)
}

/// Records the join our poll is about to `open` (`line` is the IPC join line to replay).
pub fn on_open(game: SocketAddrV4, line: &str) {
    let mut s = state();
    s.target = Some(Target { game, line: line.to_string(), opened: Instant::now() });
    s.missing.clear();
}

/// Mods the engine asked for on an earlier join to `game` that its rules didn't list.
pub fn extra_for(game: SocketAddrV4) -> Vec<u64> {
    state().extra.iter().find(|(g, _)| *g == game).map(|(_, ids)| ids.clone()).unwrap_or_default()
}

/// The join poll's step: `Some(line)` to cancel the stuck travel and queue this join again.
pub fn take_retry() -> Option<String> {
    let mut s = state();
    if s.missing.is_empty() {
        return None;
    }
    let missing = std::mem::take(&mut s.missing);
    let target = s.target.take()?;
    let done = s.retried.iter().find(|(g, _)| *g == target.game).map(|(_, ids)| ids.clone()).unwrap_or_default();
    match decide(&missing, &done) {
        Decision::None => None,
        Decision::GiveUp(ids) => {
            crate::log(&format!(
                "modsync: {} still wants [{}] after one retry; leaving the join to the engine",
                target.game,
                super::join(&ids)
            ));
            None
        }
        Decision::Retry(ids) => {
            merge(&mut s.extra, target.game, &ids);
            merge(&mut s.retried, target.game, &ids);
            crate::log(&format!(
                "modsync: {} needs [{}] that its server list left out; fetching it and joining again",
                target.game,
                super::join(&ids)
            ));
            crate::diag::event("modsync_rejoin", &super::join(&ids), "");
            Some(target.line)
        }
    }
}

fn merge(list: &mut Vec<(SocketAddrV4, Vec<u64>)>, game: SocketAddrV4, ids: &[u64]) {
    match list.iter_mut().find(|(g, _)| *g == game) {
        Some((_, have)) => have.extend(ids.iter().filter(|id| !have.contains(id)).copied().collect::<Vec<_>>()),
        None => list.push((game, ids.to_vec())),
    }
}

/// True while our last `open` is past the server query and not yet loading the map.
fn connecting() -> bool {
    use crate::join_overlay::JoinPhase;
    crate::join_overlay::snapshot(crate::diag::elapsed_ms()).is_some_and(|s| {
        s.hide_at_ms.is_none() && matches!(s.phase, JoinPhase::Connecting | JoinPhase::SigningSteamTicket | JoinPhase::LoadingMods { .. })
    })
}

unsafe extern "system" fn subscribe_hook(this: *mut c_void, id: u64) -> bool {
    let ours = OURS.with(Cell::get);
    if !ours {
        let age = state().target.as_ref().map(|t| t.opened.elapsed());
        if counts_as_join_miss(ours, age, connecting(), super::local_mod_installed(id)) {
            crate::log(&format!("modsync: the join is waiting on mod {id}, which this client lacks"));
            let mut s = state();
            if !s.missing.contains(&id) {
                s.missing.push(id);
            }
        }
    }
    ORIG.load().is_some_and(|f| unsafe { f(this, id) })
}

/// Hooks the engine's `SubscribeAndInstall`; installed with the other join mod-check hooks.
pub fn install() {
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(addr) = crate::ue::sym(SYM_ENGINE_SUBSCRIBE).filter(|a| GameFn::<SubscribeFn>::from_addr(*a).is_some()) else {
        HOOKED.store(false, Ordering::Release);
        crate::log("modsync: SubscribeAndInstall symbol missing; a mod missed at join stays stock");
        return;
    };
    let replacement = game_toolkit::call::fn_addr(subscribe_hook as SubscribeFn);
    if replacement == 0 {
        HOOKED.store(false, Ordering::Release);
        return;
    }
    match unsafe { crate::host::hook_detour(addr, &ENGINE_SUBSCRIBE_PROLOGUE, replacement, ORIG.slot()) } {
        Ok(orig) if orig != 0 && ORIG.load().is_some() => {
            crate::log("modsync: SubscribeAndInstall hooked (a mod missed at join is fetched, then the join retries)")
        }
        _ => {
            HOOKED.store(false, Ordering::Release);
            crate::log("modsync: SubscribeAndInstall hook failed; a mod missed at join stays stock");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_once_per_server_then_gives_up() {
        assert_eq!(decide(&[], &[]), Decision::None);
        assert_eq!(decide(&[731604991], &[]), Decision::Retry(vec![731604991]));
        assert_eq!(decide(&[731604991], &[731604991]), Decision::GiveUp(vec![731604991]));
        assert_eq!(
            decide(&[731604991, 1404697612], &[731604991]),
            Decision::Retry(vec![731604991, 1404697612]),
            "a new mod earns its own retry"
        );
    }

    #[test]
    fn only_the_engines_call_during_our_connecting_join_counts() {
        let fresh = Some(Duration::from_secs(10));
        assert!(counts_as_join_miss(false, fresh, true, false), "the Island S+ case");
        assert!(!counts_as_join_miss(true, fresh, true, false), "modsync's own subscribe");
        assert!(!counts_as_join_miss(false, None, true, false), "no join of ours");
        assert!(!counts_as_join_miss(false, Some(WINDOW), true, false), "past the 65 s timeout");
        assert!(!counts_as_join_miss(false, fresh, false, false), "in game: a live add, not a join");
        assert!(!counts_as_join_miss(false, fresh, true, true), "already on disk");
    }

    #[test]
    fn a_retry_adds_the_mod_to_what_ready_fetches_and_replays_the_join_line() {
        let game: SocketAddrV4 = "10.9.8.7:7777".parse().unwrap();
        let line = "10.9.8.7:7777|27015|pw";
        on_open(game, line);
        state().missing.push(731604991);
        assert_eq!(take_retry().as_deref(), Some(line));
        assert_eq!(extra_for(game), vec![731604991]);
        assert_eq!(take_retry(), None, "taken once");

        on_open(game, line);
        state().missing.push(731604991);
        assert_eq!(take_retry(), None, "same mod missed again: give up");
        assert_eq!(extra_for(game), vec![731604991]);
    }
}
