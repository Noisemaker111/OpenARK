//! Live wild dino spawn timing controller and kill-to-replacement profiler for Linux ARK servers.
//!
//! Runs inside hot-swappable `liblivemods.so` on the game thread (`AShooterGameMode::Tick`)
//! so changes deploy live without a restart.
//!
//! Binary-proven spawn delays removed when fast-spawns are active:
//! 1. Per-zone increase cooldown (`TheIncreaseNPCInterval`, `TheIncreaseNPCIntervalMax`,
//!    `TheNextIncreaseNPCInterval`, 45 s on 798 Island zones and up to 4.5-7.2 h on Giga,
//!    Rhynio, Bee, Beaver, Titano, Unicorn zones) -> 0 s.
//! 2. Post-120 s world-age throttle (`TheMaximumWorldTimeForFullIncrease = 120 s`, after which
//!    `CheckIncreaseNPC` enforces the cooldown and caps to 1 spawn per pass; on an empty 3 Hz
//!    server with 839 zones, 479 zones never even tick once inside the 120 s window) -> bypassed
//!    via zero cooldown + budgeted immediate refill while keeping `TheMaximumWorldTimeForFullIncrease`
//!    untouched so `GetValidSpawnPoint` preserves base/structure (60 m / 10 m) and tame (40 m) safety.
//! 3. Round-robin zone tick wait (`AShooterGameMode::Tick` updates only 1 zone per tick:
//!    ~7 s/sweep at 120 Hz, ~28 s at 30 Hz, ~280 s at 3 Hz empty across 839 Island zones) ->
//!    all under-count enabled zones are driven immediately inside a strict per-tick CPU budget
//!    (2 ms busy / 8 ms empty) with per-zone failure backoff so broken/limit-capped zones never burn CPU.
//! 4. Excessive player exclusion radius (`TheMinimumPlayerDistanceFromSpawnPoint = 22,000 cm` = 220 m
//!    on all 839 Island zones) -> capped to 8,000 cm (80 m, outside aggro/pop-in and larger than the
//!    60 m structure radius) so hunting in a zone still lets replacements spawn elsewhere in that zone.
//!
//! Species mix, spawn limits, and level distributions are untouched because every spawn goes
//! through ARK's own `ANPCZoneManager::UpdateZone` -> `CheckIncreaseNPC` -> `SpawnNPCs`.

use crate::reflect::{self, WeakPtr};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Verified Linux ShooterGameServer (v361.7) addresses & prologues.
const UPDATE_ZONE_ADDR: usize = 0x970e30;
const UPDATE_ZONE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50];

const APPLY_DAMAGE_ADDR: usize = 0x263a100;
const APPLY_DAMAGE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x58];

// UWorld / ULevel offsets (Linux x86-64).
const WORLD_GAME_STATE_OFF: usize = 0x128;
const WORLD_AUTH_GAME_MODE_OFF: usize = 0x250;
const WORLD_LEVELS_OFF: usize = 0x270;
const WORLD_TIME_SECONDS_OFF: usize = 0xad0;
const WORLD_LOADED_AT_TIME_OFF: usize = 0xad8;
const LEVEL_ACTORS_OFF: usize = 0x88;

// ANPCZoneManager verified Linux offsets (self-checked against reflected offsets before use).
const ZM_LINKED_VOLUMES_OFF: usize = 0x470; // TArray<ANPCZoneVolume*> LinkedZoneVolumes
const ZM_ENABLED_OFF: usize = 0x4b8; // u8  bEnabled (verified via reflect::bool_spec)
const ZM_MAX_WORLD_TIME_FULL_OFF: usize = 0x4f0; // f32 TheMaximumWorldTimeForFullIncrease
const ZM_MIN_PLAYER_DIST_OFF: usize = 0x4f4; // f32 TheMinimumPlayerDistanceFromSpawnPoint
const ZM_INC_INTERVAL_OFF: usize = 0x4f8; // f32 TheIncreaseNPCInterval
const ZM_INC_INTERVAL_MAX_OFF: usize = 0x500; // f32 TheIncreaseNPCIntervalMax
const ZM_USES_MANUAL_OFF: usize = 0x515; // u8  bUsesManualSpawning
const ZM_FULL_MAX_ITERS_OFF: usize = 0x524; // i32 TheNPCFullIncreaseMaximumIterations
const ZM_MIN_TAME_DIST_OFF: usize = 0x528; // f32 TheMinimumTamedDinoDistanceFromSpawnPoint
const ZM_MIN_STRUCT_DIST_OFF: usize = 0x52c; // f32 TheMinimumStructureDistanceFromSpawnPoint
const ZM_USE_DESIRED_OFF: usize = 0x588; // i32 UseDesiredNumberOfNPC
const ZM_NUM_SPAWNED_OFF: usize = 0x58c; // i32 NumNPCSpawned
const ZM_NUM_FAILURES_OFF: usize = 0x590; // i32 NumSpawnFailures
const ZM_LAST_INC_TIME_OFF: usize = 0x598; // f64 LastIncreaseNPCTime
const ZM_FORCE_RESPAWN_OFF: usize = 0x5a8; // u8  bForceRespawnDinos
const ZM_TRIED_FULL_OFF: usize = 0x5a9; // u8  bTriedFullIncrease
const ZM_NEXT_INC_INTERVAL_OFF: usize = 0x5ac; // f32 TheNextIncreaseNPCInterval
const ZM_CLOSE_STRUCT_DIST_OFF: usize = 0x5b0; // f32 CloseStructureDistanceFromSpawnPoint
const ZM_DYN_MAX_ITERS_OFF: usize = 0x5f4; // i32 TheNPCDynamicIncreaseMaximumIterations

// ANPCZoneVolume verified Linux offsets (self-checked against reflected HibernatedCountWeights == 0x4e0).
const ZV_HIBERNATED_WEIGHTS_OFF: usize = 0x4e0; // f32 HibernatedCountWeights
const ZV_OVERLAPPED_DINOS_OFF: usize = 0x4e8; // TArray<FWeakObjectPtr> OverlappedDinos
const ZV_COUNT_WEIGHTS_OFF: usize = 0x4f8; // f32 CountWeights

const WILD_TEAM_MAX: i32 = 50_000;
const FAST_DYN_MAX_ITERS: i32 = 1;
const DEFAULT_PLAYER_DIST_CAP: f32 = 8_000.0; // 80 m (down from 220 m; keeps 60 m base & 40 m tame exclusion intact)
const BUSY_BUDGET_US: u128 = 2_000;
const EMPTY_BUDGET_US: u128 = 8_000;
const MAX_SAMPLES: usize = 200;

#[derive(Clone, Copy)]
struct OrigZone {
    inc_interval: f32,
    inc_interval_max: f32,
    dyn_max_iters: i32,
    min_player_dist: f32,
}

struct ZoneMonitor {
    ptr: usize,
    name: String,
    container: String,
    orig: OrigZone,
    patched: bool,
    prev_touching: i32,
    prev_spawned: i32,
    deficit_since: Option<(Instant, f64, i32, i32)>,
    fail_streak: u32,
    backoff_until: Option<Instant>,
}

struct ReplaceSample {
    ts_unix: u64,
    zone: String,
    container: String,
    fast_mode: bool,
    wall_ms: f64,
    world_dt_s: f64,
    count_at_drop: i32,
    count_after: i32,
    desired: i32,
    spawns_added: i32,
    world_time: f64,
}

struct KillTest {
    zone_ptr: usize,
    zone_name: String,
    container: String,
    fast_mode: bool,
    method: &'static str,
    killed_species: String,
    killed_level: i32,
    desired: i32,
    count_before: i32,
    weight_before: f32,
    spawned_before: i32,
    started: Instant,
    started_world_time: f64,
    weight_dropped_ms: Option<f64>,
    count_after_kill: i32,
    weight_after_kill: f32,
    spawned_ms: Option<f64>,
    spawned_world_dt_s: Option<f64>,
    count_after_spawn: i32,
    done: bool,
    error: Option<String>,
}

struct SpawnState {
    layout_verified: Option<bool>,
    enabled_spec: (usize, u8),
    player_array_off: Option<usize>,
    update_zone_ok: Option<bool>,
    apply_damage_ok: Option<bool>,
    levels_sig: (usize, i32),
    zones: Vec<ZoneMonitor>,
    zone_idx: HashMap<usize, usize>,
    under_buf: Vec<usize>,
    rr_cursor: usize,
    fast_enabled: bool,
    player_dist_cap: Option<f32>,
    last_mode_raw: Option<String>,
    samples: VecDeque<ReplaceSample>,
    total_fast_calls: u64,
    total_fast_spawns: u64,
    max_tick_us: u64,
    last_scan_us: u64,
    kill_test: Option<KillTest>,
}

impl SpawnState {
    fn new() -> Self {
        Self {
            layout_verified: None,
            enabled_spec: (ZM_ENABLED_OFF, 1),
            player_array_off: None,
            update_zone_ok: None,
            apply_damage_ok: None,
            levels_sig: (0, -1),
            zones: Vec::new(),
            zone_idx: HashMap::new(),
            under_buf: Vec::with_capacity(64),
            rr_cursor: 0,
            fast_enabled: true,
            player_dist_cap: Some(DEFAULT_PLAYER_DIST_CAP),
            last_mode_raw: None,
            samples: VecDeque::with_capacity(MAX_SAMPLES),
            total_fast_calls: 0,
            total_fast_spawns: 0,
            max_tick_us: 0,
            last_scan_us: 0,
            kill_test: None,
        }
    }
}

thread_local! {
    static STATE: RefCell<SpawnState> = RefCell::new(SpawnState::new());
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[inline]
unsafe fn prologue_ok(addr: usize, expected: &[u8]) -> bool {
    unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) == expected }
}

#[inline]
unsafe fn read_tarray(base: usize) -> (*const u8, usize) {
    let data = unsafe { *(base as *const *const u8) };
    let num = unsafe { *((base + 8) as *const i32) };
    if data.is_null() || num <= 0 || num > 2_000_000 {
        (std::ptr::null(), 0)
    } else {
        (data, num as usize)
    }
}

fn verify_layout(st: &mut SpawnState, zone: usize) -> bool {
    if let Some(v) = st.layout_verified {
        return v;
    }
    let mut ok = reflect::offset(zone, "LinkedZoneVolumes") == Some(ZM_LINKED_VOLUMES_OFF)
        && reflect::offset(zone, "LastIncreaseNPCTime") == Some(ZM_LAST_INC_TIME_OFF)
        && reflect::offset(zone, "TheIncreaseNPCIntervalMax") == Some(ZM_INC_INTERVAL_MAX_OFF)
        && reflect::offset(zone, "TheNPCDynamicIncreaseMaximumIterations") == Some(ZM_DYN_MAX_ITERS_OFF)
        && reflect::offset(zone, "TheMinimumPlayerDistanceFromSpawnPoint") == Some(ZM_MIN_PLAYER_DIST_OFF)
        && reflect::offset(zone, "NumNPCSpawned") == Some(ZM_NUM_SPAWNED_OFF);
    if let Some(spec) = reflect::bool_spec(zone, "bEnabled") {
        st.enabled_spec = spec;
    } else {
        ok = false;
    }
    // Verify ANPCZoneVolume::HibernatedCountWeights on the first linked volume if present.
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
    if !vdata_raw.is_null() && vnum > 0 {
        let vol = unsafe { *(vdata_raw as *const usize) };
        if vol >= 0x10000 && reflect::offset(vol, "HibernatedCountWeights") != Some(ZV_HIBERNATED_WEIGHTS_OFF) {
            ok = false;
        }
    }
    eprintln!("livemods/spawns: ANPCZoneManager layout verification: {ok}");
    st.layout_verified = Some(ok);
    ok
}

fn can_call_update_zone(st: &mut SpawnState) -> bool {
    *st.update_zone_ok.get_or_insert_with(|| unsafe { prologue_ok(UPDATE_ZONE_ADDR, UPDATE_ZONE_PROLOGUE) })
}

fn can_call_apply_damage(st: &mut SpawnState) -> bool {
    *st.apply_damage_ok.get_or_insert_with(|| unsafe { prologue_ok(APPLY_DAMAGE_ADDR, APPLY_DAMAGE_PROLOGUE) })
}

#[inline]
unsafe fn call_update_zone(zone: usize) -> bool {
    let f: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(UPDATE_ZONE_ADDR) };
    f(zone)
}

#[inline]
unsafe fn call_apply_damage(actor: usize, dmg: f32) {
    let f: extern "C" fn(usize, f32, usize, usize, usize, f32) = unsafe { std::mem::transmute(APPLY_DAMAGE_ADDR) };
    f(actor, dmg, 0, 0, 0, 0.0);
}

#[inline]
unsafe fn zone_is_enabled(zone: usize, spec: (usize, u8)) -> bool {
    (unsafe { *((zone + spec.0) as *const u8) } & spec.1) != 0
}

/// Zero-lock mirror of `ANPCZoneManager::GetNumberOfNPCTouching` (`0x970f60..0x970fb4`).
#[inline]
fn zone_weight_and_touching_fast(zone: usize) -> (f32, i32) {
    let mut sum = 0.0f32;
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
    if !vdata_raw.is_null() {
        let vdata = vdata_raw as *const usize;
        for vi in 0..vnum {
            let vol = unsafe { *vdata.add(vi) };
            if vol >= 0x10000 {
                sum += unsafe { *((vol + ZV_COUNT_WEIGHTS_OFF) as *const f32) };
                sum += unsafe { *((vol + ZV_HIBERNATED_WEIGHTS_OFF) as *const f32) };
            }
        }
    }
    let touching = (sum + 0.001).round() as i32;
    (sum, touching)
}

fn clean_container_name(zone: usize) -> String {
    let Some(cls) = reflect::get::<usize>(zone, "NPCSpawnEntriesContainerObject").filter(|&c| c != 0) else {
        return String::new();
    };
    let raw = reflect::obj_name(cls);
    let trimmed = raw
        .strip_prefix("DinoSpawnEntries_")
        .or_else(|| raw.strip_prefix("DinoSpawnEntries"))
        .unwrap_or(&raw);
    trimmed.strip_suffix("_C").unwrap_or(trimmed).to_string()
}

fn world_levels(world: usize) -> Option<(*const usize, usize)> {
    if world < 0x10000 {
        return None;
    }
    let (data, num) = unsafe { read_tarray(world + WORLD_LEVELS_OFF) };
    if data.is_null() || num == 0 {
        return None;
    }
    Some((data as *const usize, num))
}

fn players_online_count(st: &mut SpawnState, world: usize) -> usize {
    let gs = unsafe { *((world + WORLD_GAME_STATE_OFF) as *const usize) };
    if gs < 0x10000 {
        return 0;
    }
    let off = match st.player_array_off {
        Some(o) => o,
        None => {
            let Some(o) = reflect::offset(gs, "PlayerArray") else { return 0 };
            st.player_array_off = Some(o);
            o
        }
    };
    let (_, num) = unsafe { read_tarray(gs + off) };
    num
}

fn refresh_zones(st: &mut SpawnState, world: usize) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    st.levels_sig = (levels as usize, lnum as i32);
    let mut found = Vec::with_capacity(900);
    let mut active = HashSet::with_capacity(900);
    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level < 0x10000 {
            continue;
        }
        let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS_OFF) };
        if actors_raw.is_null() {
            continue;
        }
        let actors = actors_raw as *const usize;
        for ai in 0..anum {
            let actor = unsafe { *actors.add(ai) };
            if actor < 0x10000 || reflect::get_bool(actor, "bPendingKillPending").unwrap_or(false) {
                continue;
            }
            if reflect::is_a(actor, "NPCZoneManager") {
                if !verify_layout(st, actor) {
                    return;
                }
                found.push(actor);
                active.insert(actor);
            }
        }
    }

    let mut old_by_ptr: HashMap<usize, ZoneMonitor> = st.zones.drain(..).map(|zm| (zm.ptr, zm)).collect();
    st.zone_idx.clear();
    for z in found {
        let idx = st.zones.len();
        if let Some(zm) = old_by_ptr.remove(&z) {
            st.zones.push(zm);
        } else {
            let (_, touching) = zone_weight_and_touching_fast(z);
            let orig = unsafe {
                OrigZone {
                    inc_interval: *((z + ZM_INC_INTERVAL_OFF) as *const f32),
                    inc_interval_max: *((z + ZM_INC_INTERVAL_MAX_OFF) as *const f32),
                    dyn_max_iters: *((z + ZM_DYN_MAX_ITERS_OFF) as *const i32),
                    min_player_dist: *((z + ZM_MIN_PLAYER_DIST_OFF) as *const f32),
                }
            };
            let spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
            st.zones.push(ZoneMonitor {
                ptr: z,
                name: reflect::obj_name(z),
                container: clean_container_name(z),
                orig,
                patched: false,
                prev_touching: touching,
                prev_spawned: spawned,
                deficit_since: None,
                fail_streak: 0,
                backoff_until: None,
            });
        }
        st.zone_idx.insert(z, idx);
    }
}

fn check_mode_file(st: &mut SpawnState, dir: &Path) {
    let path = dir.join("fast-spawns.mode");
    let raw_opt = std::fs::read_to_string(&path).ok();
    if raw_opt == st.last_mode_raw {
        return;
    }
    if let Some(ref raw) = raw_opt {
        if let Err(why) = crate::gate::verify_spawns_mode(dir, raw) {
            eprintln!("livemods/spawns: GATE REFUSED fast-spawns.mode: {why}");
            st.last_mode_raw = raw_opt;
            return;
        }
    }
    st.last_mode_raw = raw_opt.clone();
    let (want_on, want_pdist) = match raw_opt {
        Some(raw) => {
            let trimmed = raw.trim();
            let on = !trimmed.starts_with("off");
            let mut pdist: Option<f32> = if on { Some(DEFAULT_PLAYER_DIST_CAP) } else { None };
            for tok in trimmed.split_whitespace() {
                if let Some(v) = tok.strip_prefix("player_dist=") {
                    if v == "orig" {
                        pdist = None;
                    } else {
                        pdist = v.parse::<f32>().ok().filter(|&x| x >= 0.0);
                    }
                }
            }
            (on, pdist)
        }
        None => (true, Some(DEFAULT_PLAYER_DIST_CAP)),
    };
    if want_on != st.fast_enabled || want_pdist != st.player_dist_cap {
        st.fast_enabled = want_on;
        st.player_dist_cap = want_pdist;
        for zm in &mut st.zones {
            zm.patched = false;
            zm.fail_streak = 0;
            zm.backoff_until = None;
        }
        eprintln!(
            "livemods/spawns: mode updated -> fast_enabled={}, player_dist_cap={:?}",
            st.fast_enabled, st.player_dist_cap
        );
    }
}

#[inline]
fn sync_zone_params(zm: &mut ZoneMonitor, enabled_spec: (usize, u8), fast_enabled: bool, player_dist_cap: Option<f32>) {
    let z = zm.ptr;
    let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
    let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
    if !enabled || manual {
        return;
    }
    if fast_enabled {
        if !zm.patched {
            unsafe {
                *((z + ZM_INC_INTERVAL_OFF) as *mut f32) = 0.0;
                *((z + ZM_INC_INTERVAL_MAX_OFF) as *mut f32) = 0.0;
                *((z + ZM_NEXT_INC_INTERVAL_OFF) as *mut f32) = 0.0;
                let full_iters = *((z + ZM_FULL_MAX_ITERS_OFF) as *const i32);
                let target_iters = FAST_DYN_MAX_ITERS.min(full_iters.max(1)).max(zm.orig.dyn_max_iters);
                *((z + ZM_DYN_MAX_ITERS_OFF) as *mut i32) = target_iters;
                if let Some(cap) = player_dist_cap {
                    *((z + ZM_MIN_PLAYER_DIST_OFF) as *mut f32) = zm.orig.min_player_dist.min(cap);
                } else {
                    *((z + ZM_MIN_PLAYER_DIST_OFF) as *mut f32) = zm.orig.min_player_dist;
                }
            }
            zm.patched = true;
        }
    } else if zm.patched {
        unsafe {
            *((z + ZM_INC_INTERVAL_OFF) as *mut f32) = zm.orig.inc_interval;
            *((z + ZM_INC_INTERVAL_MAX_OFF) as *mut f32) = zm.orig.inc_interval_max;
            *((z + ZM_NEXT_INC_INTERVAL_OFF) as *mut f32) = -1.0;
            *((z + ZM_DYN_MAX_ITERS_OFF) as *mut i32) = zm.orig.dyn_max_iters;
            *((z + ZM_MIN_PLAYER_DIST_OFF) as *mut f32) = zm.orig.min_player_dist;
        }
        zm.patched = false;
    }
}

fn find_live_wild_dino_in_zone(zone: usize) -> Option<(usize, String, i32)> {
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
    if vdata_raw.is_null() {
        return None;
    }
    let vdata = vdata_raw as *const usize;
    for vi in 0..vnum {
        let vol = unsafe { *vdata.add(vi) };
        if vol < 0x10000 {
            continue;
        }
        let (odata_raw, onum) = unsafe { read_tarray(vol + ZV_OVERLAPPED_DINOS_OFF) };
        if odata_raw.is_null() {
            continue;
        }
        let odata = odata_raw as *const WeakPtr;
        for oi in 0..onum {
            let wp = unsafe { *odata.add(oi) };
            let ptr = reflect::weak_get(&wp);
            if ptr < 0x10000 {
                continue;
            }
            if reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
                || reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
            {
                continue;
            }
            let team = reflect::get::<i32>(ptr, "TargetingTeam").unwrap_or(0);
            if team >= WILD_TEAM_MAX {
                continue;
            }
            let tamer = reflect::get_fstring(ptr, "TamerString").unwrap_or_default();
            if !tamer.is_empty() {
                continue;
            }
            let species = reflect::get_fstring(ptr, "DescriptiveName")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| reflect::class_name(ptr));
            let level = reflect::get::<usize>(ptr, "MyCharacterStatusComponent")
                .filter(|&sc| sc >= 0x10000)
                .map(|sc| {
                    let b = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
                    let e = reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0) as i32;
                    (b + e).max(1)
                })
                .unwrap_or(1);
            return Some((ptr, species, level));
        }
    }
    None
}

fn start_kill_test(st: &mut SpawnState, world: usize, spec: &str, dir: &Path) {
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS_OFF) as *const f64) };
    let parts: Vec<&str> = spec.trim().split_whitespace().collect();
    let method = if parts.first().copied() == Some("destroy") { "destroy" } else { "die" };
    let filter = parts.get(1).copied().unwrap_or("");
    let enabled_spec = st.enabled_spec;

    let mut best: Option<(usize, i32, i32, f32)> = None;
    for zm in &st.zones {
        let z = zm.ptr;
        let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
        let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
        let desired = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
        if !enabled || manual || desired <= 1 {
            continue;
        }
        if !filter.is_empty()
            && !zm.name.to_ascii_lowercase().contains(&filter.to_ascii_lowercase())
            && !zm.container.to_ascii_lowercase().contains(&filter.to_ascii_lowercase())
        {
            continue;
        }
        let (weight, touching) = zone_weight_and_touching_fast(z);
        if touching > 0 && touching <= desired {
            let score = desired - touching;
            if best.is_none_or(|(_, b_score, _, _)| score < b_score) {
                if find_live_wild_dino_in_zone(z).is_some() {
                    best = Some((z, score, touching, weight));
                    if score == 0 {
                        break;
                    }
                }
            }
        }
    }

    let Some((z, _, count_before, weight_before)) = best else {
        let msg = "{\"error\":\"no suitable full/near-full zone with a live wild dino found\"}\n";
        let _ = std::fs::write(dir.join("spawn-kill-test.json"), msg);
        return;
    };
    let Some((dino, species, level)) = find_live_wild_dino_in_zone(z) else {
        let msg = "{\"error\":\"live wild dino vanished before kill\"}\n";
        let _ = std::fs::write(dir.join("spawn-kill-test.json"), msg);
        return;
    };

    let desired = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
    let spawned_before = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
    let (zname, zcont) = st
        .zone_idx
        .get(&z)
        .and_then(|&i| st.zones.get(i))
        .map(|m| (m.name.clone(), m.container.clone()))
        .unwrap_or_default();

    let started = Instant::now();
    if method == "die" && can_call_apply_damage(st) {
        unsafe { call_apply_damage(dino, 1_000_000.0) };
    } else {
        let _ = call_k2_destroy(dino);
    }

    let (w_after, c_after) = zone_weight_and_touching_fast(z);
    let dropped_immediately = if c_after < count_before || w_after < weight_before - 0.01 {
        Some(started.elapsed().as_secs_f64() * 1000.0)
    } else {
        None
    };

    let kt = KillTest {
        zone_ptr: z,
        zone_name: zname.clone(),
        container: zcont,
        fast_mode: st.fast_enabled,
        method,
        killed_species: species.clone(),
        killed_level: level,
        desired,
        count_before,
        weight_before,
        spawned_before,
        started,
        started_world_time: world_time,
        weight_dropped_ms: dropped_immediately,
        count_after_kill: c_after,
        weight_after_kill: w_after,
        spawned_ms: None,
        spawned_world_dt_s: None,
        count_after_spawn: c_after,
        done: false,
        error: None,
    };
    eprintln!(
        "livemods/spawns: kill test started ({method}) on {zname}: killed {species} Lv{level}, count {count_before}->{c_after}/{desired} (fast={})",
        st.fast_enabled
    );
    write_kill_test(&kt, dir);
    st.kill_test = Some(kt);
}

fn call_k2_destroy(actor: usize) -> bool {
    const CALL_BY_NAME_ADDR: usize = 0x1d33bc0;
    const CALL_BY_NAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];
    const GWARN_PTR_ADDR: usize = 0x59202c8;
    if !unsafe { prologue_ok(CALL_BY_NAME_ADDR, CALL_BY_NAME_PROLOGUE) } {
        return false;
    }
    let f: extern "C" fn(usize, *const u32, usize, usize, bool) -> bool = unsafe { std::mem::transmute(CALL_BY_NAME_ADDR) };
    let wide: Vec<u32> = "K2_DestroyActor".chars().map(|c| c as u32).chain([0]).collect();
    let gwarn = unsafe { *(GWARN_PTR_ADDR as *const usize) };
    f(actor, wide.as_ptr(), gwarn, 0, true)
}

fn poll_kill_test(st: &mut SpawnState, world: usize, dir: &Path) {
    let Some(kt) = st.kill_test.as_mut() else { return };
    if kt.done {
        return;
    }
    let z = kt.zone_ptr;
    let elapsed_ms = kt.started.elapsed().as_secs_f64() * 1000.0;
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS_OFF) as *const f64) };
    let (w_now, c_now) = zone_weight_and_touching_fast(z);
    let spawned_now = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };

    let mut changed = false;
    if kt.weight_dropped_ms.is_none() && (c_now < kt.count_before || w_now < kt.weight_before - 0.01) {
        kt.weight_dropped_ms = Some(elapsed_ms);
        kt.count_after_kill = c_now;
        kt.weight_after_kill = w_now;
        changed = true;
    }
    if spawned_now > kt.spawned_before {
        kt.spawned_ms = Some(elapsed_ms);
        kt.spawned_world_dt_s = Some(world_time - kt.started_world_time);
        kt.count_after_spawn = c_now;
        kt.done = true;
        changed = true;
        eprintln!(
            "livemods/spawns: kill test DONE on {}: weight_drop={:?} ms, replacement_spawn={:.1} ms (world_dt={:.2} s, fast={})",
            kt.zone_name,
            kt.weight_dropped_ms,
            elapsed_ms,
            world_time - kt.started_world_time,
            kt.fast_mode
        );
    } else if elapsed_ms > 300_000.0 {
        kt.done = true;
        kt.error = Some("timeout after 300 s waiting for replacement spawn".into());
        changed = true;
    }
    if changed {
        write_kill_test(kt, dir);
    }
}

fn write_kill_test(kt: &KillTest, dir: &Path) {
    let wdrop = kt.weight_dropped_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "null".into());
    let spms = kt.spawned_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "null".into());
    let wdt = kt.spawned_world_dt_s.map(|v| format!("{v:.3}")).unwrap_or_else(|| "null".into());
    let err = kt.error.as_deref().map(jstr).unwrap_or_else(|| "null".into());
    let elapsed = kt.started.elapsed().as_secs_f64() * 1000.0;
    let body = format!(
        "{{\"done\":{},\"fast_mode\":{},\"method\":{},\"zone\":{},\"container\":{},\"killed_species\":{},\"killed_level\":{},\"desired\":{},\"count_before\":{},\"weight_before\":{:.2},\"count_after_kill\":{},\"weight_after_kill\":{:.2},\"count_after_spawn\":{},\"weight_dropped_ms\":{wdrop},\"replacement_spawn_ms\":{spms},\"world_dt_s\":{wdt},\"elapsed_ms\":{elapsed:.2},\"error\":{err}}}\n",
        kt.done,
        kt.fast_mode,
        jstr(kt.method),
        jstr(&kt.zone_name),
        jstr(&kt.container),
        jstr(&kt.killed_species),
        kt.killed_level,
        kt.desired,
        kt.count_before,
        kt.weight_before,
        kt.count_after_kill,
        kt.weight_after_kill,
        kt.count_after_spawn,
    );
    let tmp = dir.join("spawn-kill-test.json.tmp");
    let dst = dir.join("spawn-kill-test.json");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}

fn write_diag(st: &mut SpawnState, world: usize, dir: &Path) {
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS_OFF) as *const f64) };
    let loaded_at = unsafe { *((world + WORLD_LOADED_AT_TIME_OFF) as *const f64) };
    let gs = unsafe { *((world + WORLD_GAME_STATE_OFF) as *const usize) };
    let gm = unsafe { *((world + WORLD_AUTH_GAME_MODE_OFF) as *const usize) };
    let day_num = if gs >= 0x10000 { reflect::get::<i32>(gs, "DayNumber").unwrap_or(-1) } else { -1 };
    let day_time = if gs >= 0x10000 { reflect::get::<f32>(gs, "DayTime").unwrap_or(0.0) } else { 0.0 };
    let dino_mult = if gm >= 0x10000 { reflect::get::<f32>(gm, "DinoCountMultiplier").unwrap_or(1.0) } else { 1.0 };
    let players_on = players_online_count(st, world);
    let enabled_spec = st.enabled_spec;

    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str(&format!("  \"generated_at\": {},\n", now_unix_s()));
    out.push_str(&format!("  \"fast_enabled\": {},\n", st.fast_enabled));
    out.push_str(&format!(
        "  \"player_dist_cap\": {},\n",
        st.player_dist_cap.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into())
    ));
    out.push_str(&format!("  \"world_time_s\": {world_time:.2},\n"));
    out.push_str(&format!("  \"world_time_h\": {:.4},\n", world_time / 3600.0));
    out.push_str(&format!("  \"loaded_at_time_s\": {loaded_at:.2},\n"));
    out.push_str(&format!("  \"day_number\": {day_num},\n"));
    out.push_str(&format!("  \"day_time\": {day_time:.2},\n"));
    out.push_str(&format!("  \"dino_count_multiplier\": {dino_mult:.3},\n"));
    out.push_str(&format!("  \"players_online\": {players_on},\n"));
    out.push_str(&format!("  \"total_fast_calls\": {},\n", st.total_fast_calls));
    out.push_str(&format!("  \"total_fast_spawns\": {},\n", st.total_fast_spawns));
    out.push_str(&format!("  \"last_scan_us\": {},\n", st.last_scan_us));
    out.push_str(&format!("  \"max_tick_us\": {},\n", st.max_tick_us));

    out.push_str("  \"zones\": [\n");
    for (i, zm) in st.zones.iter().enumerate() {
        let z = zm.ptr;
        let comma = if i + 1 < st.zones.len() { "," } else { "" };
        let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
        let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
        let min_des = reflect::get::<i32>(z, "MinDesiredNumberOfNPC").unwrap_or(0);
        let des_mult = reflect::get::<f32>(z, "DesiredNumberOfNPCMultiplier").unwrap_or(1.0);
        let max_npc = reflect::get::<i32>(z, "MaxNumberOfNPC").unwrap_or(0);
        let use_des = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
        let max_wt_full = unsafe { *((z + ZM_MAX_WORLD_TIME_FULL_OFF) as *const f32) };
        let min_pdist = unsafe { *((z + ZM_MIN_PLAYER_DIST_OFF) as *const f32) };
        let min_tdist = unsafe { *((z + ZM_MIN_TAME_DIST_OFF) as *const f32) };
        let min_sdist = unsafe { *((z + ZM_MIN_STRUCT_DIST_OFF) as *const f32) };
        let close_sdist = unsafe { *((z + ZM_CLOSE_STRUCT_DIST_OFF) as *const f32) };
        let inc_int = unsafe { *((z + ZM_INC_INTERVAL_OFF) as *const f32) };
        let inc_max = unsafe { *((z + ZM_INC_INTERVAL_MAX_OFF) as *const f32) };
        let next_int = unsafe { *((z + ZM_NEXT_INC_INTERVAL_OFF) as *const f32) };
        let full_iters = unsafe { *((z + ZM_FULL_MAX_ITERS_OFF) as *const i32) };
        let dyn_iters = unsafe { *((z + ZM_DYN_MAX_ITERS_OFF) as *const i32) };
        let num_spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
        let num_fail = unsafe { *((z + ZM_NUM_FAILURES_OFF) as *const i32) };
        let last_inc = unsafe { *((z + ZM_LAST_INC_TIME_OFF) as *const f64) };
        let force_resp = unsafe { *((z + ZM_FORCE_RESPAWN_OFF) as *const u8) } != 0;
        let tried_full = unsafe { *((z + ZM_TRIED_FULL_OFF) as *const u8) } != 0;
        let (weight, touching) = zone_weight_and_touching_fast(z);

        out.push_str(&format!(
            "    {{\"name\":{},\"container\":{},\"enabled\":{enabled},\"manual\":{manual},\"touching\":{touching},\"weight\":{weight:.2},\"desired\":{use_des},\"min_desired\":{min_des},\"des_mult\":{des_mult:.3},\"max_npc\":{max_npc},\"max_world_time_full\":{max_wt_full:.1},\"inc_interval\":{inc_int:.1},\"inc_interval_max\":{inc_max:.1},\"next_inc_interval\":{next_int:.1},\"orig_inc_interval\":{:.1},\"orig_inc_interval_max\":{:.1},\"full_max_iters\":{full_iters},\"dyn_max_iters\":{dyn_iters},\"orig_dyn_max_iters\":{},\"min_player_dist\":{min_pdist:.0},\"orig_min_player_dist\":{:.0},\"min_tame_dist\":{min_tdist:.0},\"min_struct_dist\":{min_sdist:.0},\"close_struct_dist\":{close_sdist:.0},\"last_inc_time\":{last_inc:.2},\"force_respawn\":{force_resp},\"tried_full\":{tried_full},\"num_spawned\":{num_spawned},\"num_failures\":{num_fail},\"fail_streak\":{}}}{comma}\n",
            jstr(&zm.name),
            jstr(&zm.container),
            zm.orig.inc_interval,
            zm.orig.inc_interval_max,
            zm.orig.dyn_max_iters,
            zm.orig.min_player_dist,
            zm.fail_streak,
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"replace_samples\": [\n");
    for (i, s) in st.samples.iter().enumerate() {
        let comma = if i + 1 < st.samples.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"ts\":{},\"zone\":{},\"container\":{},\"fast_mode\":{},\"wall_ms\":{:.2},\"world_dt_s\":{:.3},\"count_at_drop\":{},\"count_after\":{},\"desired\":{},\"spawns_added\":{},\"world_time\":{:.2}}}{comma}\n",
            s.ts_unix,
            jstr(&s.zone),
            jstr(&s.container),
            s.fast_mode,
            s.wall_ms,
            s.world_dt_s,
            s.count_at_drop,
            s.count_after,
            s.desired,
            s.spawns_added,
            s.world_time,
        ));
    }
    out.push_str("  ]\n");
    out.push_str("}\n");

    let tmp = dir.join("spawn-diag.json.tmp");
    let dst = dir.join("spawn-diag.json");
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}

/// Every game-mode tick while a kill test runs: it times a replacement to the millisecond.
pub fn kill_test_step(dir: &Path) {
    STATE.with(|cell| {
        let Ok(mut st) = cell.try_borrow_mut() else { return };
        if st.kill_test.as_ref().is_none_or(|kt| kt.done) {
            return;
        }
        let world = reflect::game_world();
        if world >= 0x10000 {
            poll_kill_test(&mut st, world, dir);
        }
    });
}

/// Each livemods pass: the mode file and requests when they changed, then one look at
/// every zone (replacement timing, and the refill when fast spawns are on).
pub fn tick(dir: &Path, ch: &crate::watch::Changed) {
    let world = reflect::game_world();
    if world < 0x10000 {
        return;
    }
    let now = Instant::now();

    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = &mut *guard;

        if ch.has("fast-spawns.mode") {
            check_mode_file(st, dir);
        }

        let Some((levels, lnum)) = world_levels(world) else { return };
        if st.levels_sig != (levels as usize, lnum as i32) || st.zones.is_empty() {
            refresh_zones(st, world);
        }
        if st.layout_verified != Some(true) || st.zones.is_empty() {
            return;
        }

        let world_time = unsafe { *((world + WORLD_TIME_SECONDS_OFF) as *const f64) };
        let fast_enabled = st.fast_enabled;
        let player_dist_cap = st.player_dist_cap;
        let enabled_spec = st.enabled_spec;

        // With fast spawns off the game refills zones itself and this look would only time
        // replacements for a diagnostic, so it runs only while fast spawns are on (and once
        // after, to put the zones' own settings back).
        let scan = fast_enabled || st.zones.iter().any(|z| z.patched);
        if scan {
            // 1. Zero-lock, zero-allocation pass over all cached zones (~5-15 us for 839 zones).
            let scan_t0 = Instant::now();
            st.under_buf.clear();
            for idx in 0..st.zones.len() {
                let zm = &mut st.zones[idx];
                let z = zm.ptr;
                sync_zone_params(zm, enabled_spec, fast_enabled, player_dist_cap);

                let enabled = unsafe { zone_is_enabled(z, enabled_spec) };
                let manual = unsafe { *((z + ZM_USES_MANUAL_OFF) as *const u8) } != 0;
                let desired = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
                if !enabled || manual || desired <= 0 {
                    continue;
                }

                let (_, touching) = zone_weight_and_touching_fast(z);
                let spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };

                if touching < zm.prev_touching {
                    zm.fail_streak = 0;
                    zm.backoff_until = None;
                    if touching < desired && zm.deficit_since.is_none() {
                        zm.deficit_since = Some((now, world_time, touching, desired));
                    }
                }
                if spawned > zm.prev_spawned {
                    if let Some((t0, wt0, c_drop, des0)) = zm.deficit_since.take() {
                        let sample = ReplaceSample {
                            ts_unix: now_unix_s(),
                            zone: zm.name.clone(),
                            container: zm.container.clone(),
                            fast_mode: fast_enabled,
                            wall_ms: now.duration_since(t0).as_secs_f64() * 1000.0,
                            world_dt_s: (world_time - wt0).max(0.0),
                            count_at_drop: c_drop,
                            count_after: touching,
                            desired: des0,
                            spawns_added: spawned - zm.prev_spawned,
                            world_time,
                        };
                        if st.samples.len() >= MAX_SAMPLES {
                            st.samples.pop_front();
                        }
                        st.samples.push_back(sample);
                    }
                }
                if touching >= desired {
                    zm.deficit_since = None;
                }

                zm.prev_touching = touching;
                zm.prev_spawned = spawned;

                if fast_enabled && touching < desired {
                    let blocked = zm.backoff_until.is_some_and(|u| now < u);
                    if !blocked {
                        st.under_buf.push(idx);
                    }
                }
            }
            st.last_scan_us = scan_t0.elapsed().as_micros() as u64;

            // 2. Drive immediate refill of under-count zones inside a strict per-tick CPU budget.
            if fast_enabled && !st.under_buf.is_empty() && can_call_update_zone(st) {
                let budget_us = if players_online_count(st, world) > 0 { BUSY_BUDGET_US } else { EMPTY_BUDGET_US };
                let t_start = Instant::now();
                let n = st.under_buf.len();
                let start_idx = st.rr_cursor % n;
                let mut visited = 0usize;
                let mut rounds = 0usize;

                while rounds < 8 && t_start.elapsed().as_micros() < budget_us {
                    let mut any_eligible = false;
                    let mut step = 0usize;
                    while step < n && t_start.elapsed().as_micros() < budget_us {
                        let zi = st.under_buf[(start_idx + visited) % n];
                        visited += 1;
                        step += 1;

                        let z = st.zones[zi].ptr;
                        let (_, cur_t) = zone_weight_and_touching_fast(z);
                        let des = unsafe { *((z + ZM_USE_DESIRED_OFF) as *const i32) };
                        let blk = st.zones[zi].backoff_until.is_some_and(|u| Instant::now() < u);
                        if cur_t >= des || blk {
                            continue;
                        }
                        any_eligible = true;

                        let before_spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
                        unsafe { call_update_zone(z) };
                        let after_spawned = unsafe { *((z + ZM_NUM_SPAWNED_OFF) as *const i32) };
                        let (_, after_touching) = zone_weight_and_touching_fast(z);
                        st.total_fast_calls += 1;

                        let zm = &mut st.zones[zi];
                        if after_spawned > before_spawned {
                            let added = (after_spawned - before_spawned) as u64;
                            st.total_fast_spawns += added;
                            zm.fail_streak = 0;
                            zm.backoff_until = None;
                            if let Some((t0, wt0, c_drop, des0)) = zm.deficit_since.take() {
                                let sample = ReplaceSample {
                                    ts_unix: now_unix_s(),
                                    zone: zm.name.clone(),
                                    container: zm.container.clone(),
                                    fast_mode: true,
                                    wall_ms: Instant::now().duration_since(t0).as_secs_f64() * 1000.0,
                                    world_dt_s: (world_time - wt0).max(0.0),
                                    count_at_drop: c_drop,
                                    count_after: after_touching,
                                    desired: des0,
                                    spawns_added: after_spawned - before_spawned,
                                    world_time,
                                };
                                if st.samples.len() >= MAX_SAMPLES {
                                    st.samples.pop_front();
                                }
                                st.samples.push_back(sample);
                            }
                        } else {
                            zm.fail_streak = zm.fail_streak.saturating_add(1);
                            let secs = match zm.fail_streak {
                                1 => 2,
                                2 => 5,
                                3 => 15,
                                _ => 30,
                            };
                            zm.backoff_until = Some(Instant::now() + Duration::from_secs(secs));
                        }
                        zm.prev_touching = after_touching;
                        zm.prev_spawned = after_spawned;
                    }
                    if !any_eligible {
                        break;
                    }
                    rounds += 1;
                }
                st.rr_cursor = (start_idx + visited) % n.max(1);
                let used_us = t_start.elapsed().as_micros() as u64;
                if used_us > st.max_tick_us {
                    st.max_tick_us = used_us;
                }
            }
        }

        // 3. On-demand diagnostic & kill-test triggers.
        if ch.has("spawn-diag.req") && std::fs::remove_file(dir.join("spawn-diag.req")).is_ok() {
            write_diag(st, world, dir);
        }
        let kill_req = dir.join("spawn-kill-test.req");
        if let Some(spec) = ch.has("spawn-kill-test.req").then(|| std::fs::read_to_string(&kill_req).ok()).flatten() {
            let _ = std::fs::remove_file(&kill_req);
            if crate::gate::is_prod_map(dir) {
                let msg = "REFUSED: live kill tests are disabled on production maps; run on a staging testmap (ark testmap up)";
                eprintln!("livemods/spawns: GATE {msg}");
                crate::gate::write_refusal(dir, "kill_test", "", msg);
                let _ = std::fs::write(dir.join("spawn-kill-test.json"), format!("{{\"error\":\"{msg}\"}}\n"));
            } else {
                start_kill_test(st, world, &spec, dir);
            }
        }
    });
}

fn jstr(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
