// visibility.rs — Server-side unified `[!CanSee] -> Zero Work` module for ArkAscendedServer.exe (UE 5.8.3).
// Eliminates invisible/headless server work across Data, Position, Computations, and VFX:
//   1. Native `StructureHibernation` gate (`0x05B47C07`): hibernates unseen stasised structures with tiered wakeup.
//   2. `AShooterGameState::UpdatePlayerHeatMap` (`0x0558CEB0`): dirty-clean skip when `NumPlayers == 0` (eliminates 30 Hz 2D grid zeroing).
//   3. `FNiagaraWorldManager::Tick` (`0x04959840`): skips headless dedicated-server VFX ticks (zero cameras on dedicated server).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use asa_abi::{funcs, hooks, HostApi};

use crate::{host, log};

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_HEATMAP: AtomicUsize = AtomicUsize::new(0);
static ORIG_NIAGARA_TICK: AtomicUsize = AtomicUsize::new(0);

static SKIP_NIAGARA_ACTIVE: AtomicBool = AtomicBool::new(false);
static STRUCT_HIBER_RC: AtomicU64 = AtomicU64::new(99);

static STAT_HEATMAP_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_HEATMAP_SKIPS: AtomicU64 = AtomicU64::new(0);
static STAT_HEATMAP_CLEARS: AtomicU64 = AtomicU64::new(0);
static STAT_NIAGARA_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_NIAGARA_SKIPS: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Pure, offline-testable `[!CanSee]` server decision functions
// ---------------------------------------------------------------------------

/// Pure policy deciding whether to unlock Wildcard's compiled-in `StructureHibernation`.
/// Respects explicit opt-out env var and engine `-preventhibernation` / `-preventstructurehibernation` flags.
pub fn should_enable_structure_hibernation(cmdline: &str, env_disable: bool) -> bool {
    if env_disable {
        return false;
    }
    let lower = cmdline.to_ascii_lowercase();
    !lower.contains("preventhibernation") && !lower.contains("preventstructurehibernation")
}

/// Pure policy deciding whether `FNiagaraWorldManager::Tick` should be short-circuited
/// on a headless dedicated server (zero cameras/renderers -> VFX simulation is never visible).
#[inline]
pub fn should_skip_niagara_tick(is_dedicated_server: bool, env_disable: bool) -> bool {
    is_dedicated_server && !env_disable
}

/// Exact state machine for `AShooterGameState::UpdatePlayerHeatMap` (`0x0558CEB0`).
/// Guarantees 100% bit-exact heat map state:
/// - While `num_players > 0`: always runs original update and marks grid dirty (`clean = false`).
/// - When `num_players == 0` and grid is dirty: runs original ONCE to zero both 2D arrays, then marks `clean = true`.
/// - When `num_players == 0` and grid is already clean: skips in O(1) (`0` bytes cleared, `0` iterator allocations).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeatMapZeroState {
    pub clean_when_empty: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeatMapAction {
    /// Active players present: run full heat map update.
    RunActive,
    /// Transitioned to 0 players (or first empty tick): run original once to guarantee clean zeroed grids.
    RunFinalClear,
    /// Already clean with 0 players: skip completely (`[!CanSee] -> Zero Work`).
    SkipCleanEmpty,
}

impl HeatMapZeroState {
    #[inline]
    pub fn evaluate(&mut self, num_players: i32) -> HeatMapAction {
        if num_players > 0 {
            self.clean_when_empty = false;
            HeatMapAction::RunActive
        } else if !self.clean_when_empty {
            self.clean_when_empty = true;
            HeatMapAction::RunFinalClear
        } else {
            HeatMapAction::SkipCleanEmpty
        }
    }
}

static HEATMAP_STATES: Mutex<Option<HashMap<usize, HeatMapZeroState>>> = Mutex::new(None);

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

type FnGetCustomListOwner = unsafe extern "C" fn(actor: usize) -> usize;
type FnGetNumCustomActors = unsafe extern "C" fn(owner: usize, list_type: u32) -> i32;
type FnUpdatePlayerHeatMap = unsafe extern "C" fn(this: usize);
type FnNiagaraWorldManagerTick = unsafe extern "C" fn(
    world_mgr: usize,
    tick_pass: i32,
    tick_group: i32,
    delta_seconds: f32,
    completion_event: usize,
);

#[inline]
unsafe fn query_live_player_count(actor: usize) -> Option<i32> {
    let base = EXE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let get_owner: FnGetCustomListOwner =
        unsafe { std::mem::transmute(base + funcs::ACTOR_GET_CUSTOM_LIST_OWNER as usize) };
    let owner = unsafe { get_owner(actor) };
    if !valid_ptr(owner) {
        return None;
    }
    let get_num: FnGetNumCustomActors =
        unsafe { std::mem::transmute(base + funcs::GET_NUM_CUSTOM_ACTORS as usize) };
    Some(unsafe { get_num(owner, 8) })
}

unsafe extern "C" fn hook_update_player_heatmap_vis(this: usize) {
    let orig: FnUpdatePlayerHeatMap =
        unsafe { std::mem::transmute(ORIG_UPDATE_HEATMAP.load(Ordering::Acquire)) };
    if !valid_ptr(this) {
        unsafe { orig(this) };
        return;
    }
    STAT_HEATMAP_CALLS.fetch_add(1, Ordering::Relaxed);

    if let Some(num_players) = unsafe { query_live_player_count(this) } {
        let action = if let Ok(mut g) = HEATMAP_STATES.lock() {
            let map = g.get_or_insert_with(|| HashMap::with_capacity(4));
            map.entry(this).or_default().evaluate(num_players)
        } else {
            HeatMapAction::RunActive
        };
        match action {
            HeatMapAction::SkipCleanEmpty => {
                STAT_HEATMAP_SKIPS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            HeatMapAction::RunFinalClear => {
                STAT_HEATMAP_CLEARS.fetch_add(1, Ordering::Relaxed);
                unsafe { orig(this) };
                return;
            }
            HeatMapAction::RunActive => {
                unsafe { orig(this) };
                return;
            }
        }
    }
    unsafe { orig(this) };
}

unsafe extern "C" fn hook_niagara_world_manager_tick_vis(
    world_mgr: usize,
    tick_pass: i32,
    tick_group: i32,
    delta_seconds: f32,
    completion_event: usize,
) {
    STAT_NIAGARA_CALLS.fetch_add(1, Ordering::Relaxed);
    if SKIP_NIAGARA_ACTIVE.load(Ordering::Relaxed) {
        STAT_NIAGARA_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let orig: FnNiagaraWorldManagerTick =
        unsafe { std::mem::transmute(ORIG_NIAGARA_TICK.load(Ordering::Acquire)) };
    unsafe { orig(world_mgr, tick_pass, tick_group, delta_seconds, completion_event) };
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);

    let cmdline: String = std::env::args().collect::<Vec<_>>().join(" ");
    let no_struct_hiber =
        std::env::var("ASA_NO_STRUCTURE_HIBERNATION").ok().as_deref() == Some("1");
    let no_heatmap_skip = std::env::var("ASA_NO_HEATMAP_SKIP").ok().as_deref() == Some("1");
    let no_niagara_skip = std::env::var("ASA_NO_NIAGARA_SKIP").ok().as_deref() == Some("1");

    // 1. Unlock native StructureHibernation (`IsStructureHibernationEnabled` @ 0x05B47C07)
    let rc_sh = if should_enable_structure_hibernation(&cmdline, no_struct_hiber) {
        let spec = hooks::STRUCTURE_HIBERNATION_GATE;
        // mov al, 1; nop; nop; nop (5B)
        let repl: [u8; 5] = [0xB0, 0x01, 0x90, 0x90, 0x90];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };
    STRUCT_HIBER_RC.store(rc_sh as u64, Ordering::Relaxed);

    // 2. Dirty-clean `[!CanSee]` skip for `AShooterGameState::UpdatePlayerHeatMap`
    let rc_hm = if !no_heatmap_skip {
        let spec = hooks::UPDATE_PLAYER_HEATMAP;
        unsafe {
            (h.hook_detour)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                hook_update_player_heatmap_vis as *const () as usize,
                &ORIG_UPDATE_HEATMAP,
            )
        }
    } else {
        99
    };

    // 3. Dedicated-server `[!CanSee]` skip for `FNiagaraWorldManager::Tick`
    // (`asa-payload` only attaches to `ArkAscendedServer.exe`, confirmed by `build_match == true`).
    let skip_niagara = should_skip_niagara_tick(true, no_niagara_skip);
    SKIP_NIAGARA_ACTIVE.store(skip_niagara, Ordering::Release);
    let rc_ni = if skip_niagara {
        let spec = hooks::NIAGARA_WORLD_MANAGER_TICK;
        unsafe {
            (h.hook_detour)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                hook_niagara_world_manager_tick_vis as *const () as usize,
                &ORIG_NIAGARA_TICK,
            )
        }
    } else {
        99
    };

    log(&format!(
        "visibility [!CanSee] installed: StructHiber={rc_sh} HeatMapVis={rc_hm} NiagaraSrvSkip={rc_ni}"
    ));
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "VIS_STATS StructHiberRc={} | HeatMap calls={} skips={} clears={} | Niagara calls={} skips={}",
        STRUCT_HIBER_RC.load(Ordering::Relaxed),
        STAT_HEATMAP_CALLS.load(Ordering::Relaxed),
        STAT_HEATMAP_SKIPS.load(Ordering::Relaxed),
        STAT_HEATMAP_CLEARS.load(Ordering::Relaxed),
        STAT_NIAGARA_CALLS.load(Ordering::Relaxed),
        STAT_NIAGARA_SKIPS.load(Ordering::Relaxed),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_hibernation_policy_honors_prevent_flags_and_env() {
        assert!(should_enable_structure_hibernation(
            "ArkAscendedServer.exe TheIsland_WP?listen -NoBattlEye",
            false
        ));
        assert!(!should_enable_structure_hibernation(
            "ArkAscendedServer.exe TheIsland_WP -preventhibernation",
            false
        ));
        assert!(!should_enable_structure_hibernation(
            "ArkAscendedServer.exe TheIsland_WP -PreventStructureHibernation",
            false
        ));
        assert!(!should_enable_structure_hibernation(
            "ArkAscendedServer.exe TheIsland_WP",
            true
        ));
    }

    #[test]
    fn niagara_skip_only_runs_on_headless_dedicated_server() {
        assert!(should_skip_niagara_tick(true, false));
        assert!(!should_skip_niagara_tick(true, true));
        assert!(!should_skip_niagara_tick(false, false));
    }

    #[test]
    fn heatmap_zero_state_guarantees_bit_exact_clear_on_empty_and_disconnect() {
        let mut st = HeatMapZeroState::default();
        // First empty tick: must run once to guarantee grids start cleanly zeroed
        assert_eq!(st.evaluate(0), HeatMapAction::RunFinalClear);
        // Subsequent empty ticks: skip completely (0 grid writes)
        assert_eq!(st.evaluate(0), HeatMapAction::SkipCleanEmpty);
        assert_eq!(st.evaluate(0), HeatMapAction::SkipCleanEmpty);
        // Player connects: immediately run active heat map update
        assert_eq!(st.evaluate(1), HeatMapAction::RunActive);
        assert_eq!(st.evaluate(4), HeatMapAction::RunActive);
        // Last player disconnects: run ONE final clear pass so stale player heat is erased
        assert_eq!(st.evaluate(0), HeatMapAction::RunFinalClear);
        // Now clean again: skip all subsequent empty ticks
        assert_eq!(st.evaluate(0), HeatMapAction::SkipCleanEmpty);
        assert_eq!(st.evaluate(0), HeatMapAction::SkipCleanEmpty);
    }

    #[test]
    fn verified_visibility_patch_lengths_are_safe() {
        // StructureHibernation call replacement is exact 5-byte `call rel32` -> `mov al, 1; nop*3`
        assert_eq!(hooks::STRUCTURE_HIBERNATION_GATE.expected_bytes.len(), 5);
        // HeatMap & Niagara detours have >= 14 RIP-independent prologue bytes
        assert!(hooks::UPDATE_PLAYER_HEATMAP.expected_bytes.len() >= 14);
        assert!(hooks::NIAGARA_WORLD_MANAGER_TICK.expected_bytes.len() >= 14);
    }
}
