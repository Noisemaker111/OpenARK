//! Wild dino fast-spawn timing controller, mode parser, and budgeted zone refill loop (`fast-spawns.mode`).
#[cfg(target_os = "linux")]
mod diag;
#[cfg(target_os = "linux")]
mod kill_test;

pub const DEFAULT_PLAYER_DIST_CAP: f32 = 8_000.0; // 80 m (down from 220 m; keeps 60 m base & 40 m tame exclusion intact)
/// Steady-state interval (ms) between full 839-zone scans in `livemods::spawns` (2 Hz vs 10 Hz:
/// 5x fewer cold `ANPCZoneVolume` DRAM chases while keeping <1 s wild dino replacement).
pub const STEADY_SCAN_INTERVAL_MS: u128 = 500;

/// Returns `true` when `spawns::tick` should run the full zone scan & refill pass.
/// Mode changes and active kill tests bypass the steady-state throttle immediately.
#[inline]
pub fn should_run_zone_scan(elapsed_ms: u128, mode_changed: bool, kill_test_active: bool) -> bool {
    mode_changed || kill_test_active || elapsed_ms >= STEADY_SCAN_INTERVAL_MS
}

/// Parses `<map>/fast-spawns.mode` into `(fast_enabled, player_dist_cap)`.
pub fn parse_mode(raw: Option<&str>) -> (bool, Option<f32>) {
    let Some(raw) = raw else {
        return (true, Some(DEFAULT_PLAYER_DIST_CAP));
    };
    let trimmed = raw.trim();
    let on = !trimmed.starts_with("off");
    let mut pdist: Option<f32> = if on { Some(DEFAULT_PLAYER_DIST_CAP) } else { None };
    for tok in trimmed.split_whitespace() {
        if let Some(v) = tok.strip_prefix("player_dist=") {
            pdist = if v == "orig" { None } else { v.parse::<f32>().ok().filter(|&x| x >= 0.0) };
        }
    }
    (on, pdist)
}

/// Exponential backoff duration (seconds) after consecutive empty `UpdateZone` attempts.
pub fn backoff_secs(fail_streak: u32) -> u64 {
    match fail_streak {
        0 => 0,
        1 => 2,
        2 => 5,
        3 => 15,
        _ => 30,
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{kill_test_step, tick};

#[cfg(target_os = "linux")]
pub(super) mod runtime {
    use super::diag::write_diag;
    use super::kill_test::{KillTest, poll_kill_test, start_kill_test};
    use super::{DEFAULT_PLAYER_DIST_CAP, backoff_secs, parse_mode, should_run_zone_scan};
    use ark_contracts::gate;
    use ark_contracts::kv::{atomic_write_logged, now_unix_s};
    use ark_contracts::paths::{
        FAST_SPAWNS_MODE, SPAWN_DIAG_REQ, SPAWN_KILL_TEST_JSON, SPAWN_KILL_TEST_REQ, is_prod_map,
    };
    use ark_server_abi::offsets::{
        LEVEL_ACTORS, UPDATE_ZONE, UPDATE_ZONE_PROLOGUE, VOL_COUNT_WEIGHTS, VOL_HIBERNATED_WEIGHTS,
        WORLD_GAME_STATE, WORLD_TIME_SECONDS, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::read_tarray;
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{clean_container_name, game_world, world_levels};
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::Path;
    use std::time::{Duration, Instant};

    // ANPCZoneManager verified Linux offsets (self-checked against reflected offsets before use).
    pub(super) const ZM_LINKED_VOLUMES_OFF: usize = 0x470;
    const ZM_ENABLED_OFF: usize = 0x4b8;
    pub(super) const ZM_MAX_WORLD_TIME_FULL_OFF: usize = 0x4f0;
    pub(super) const ZM_MIN_PLAYER_DIST_OFF: usize = 0x4f4;
    pub(super) const ZM_INC_INTERVAL_OFF: usize = 0x4f8;
    pub(super) const ZM_INC_INTERVAL_MAX_OFF: usize = 0x500;
    pub(super) const ZM_USES_MANUAL_OFF: usize = 0x515;
    pub(super) const ZM_FULL_MAX_ITERS_OFF: usize = 0x524;
    pub(super) const ZM_MIN_TAME_DIST_OFF: usize = 0x528;
    pub(super) const ZM_MIN_STRUCT_DIST_OFF: usize = 0x52c;
    pub(super) const ZM_USE_DESIRED_OFF: usize = 0x588;
    pub(super) const ZM_NUM_SPAWNED_OFF: usize = 0x58c;
    pub(super) const ZM_NUM_FAILURES_OFF: usize = 0x590;
    pub(super) const ZM_LAST_INC_TIME_OFF: usize = 0x598;
    pub(super) const ZM_FORCE_RESPAWN_OFF: usize = 0x5a8;
    pub(super) const ZM_TRIED_FULL_OFF: usize = 0x5a9;
    pub(super) const ZM_NEXT_INC_INTERVAL_OFF: usize = 0x5ac;
    pub(super) const ZM_CLOSE_STRUCT_DIST_OFF: usize = 0x5b0;
    pub(super) const ZM_DYN_MAX_ITERS_OFF: usize = 0x5f4;

    const FAST_DYN_MAX_ITERS: i32 = 1;
    const BUSY_BUDGET_US: u128 = 2_000;
    const EMPTY_BUDGET_US: u128 = 8_000;
    const MAX_SAMPLES: usize = 200;

    #[derive(Clone, Copy)]
    pub(super) struct OrigZone {
        pub inc_interval: f32,
        pub inc_interval_max: f32,
        pub dyn_max_iters: i32,
        pub min_player_dist: f32,
    }

    pub(super) struct ZoneMonitor {
        pub ptr: usize,
        pub name: String,
        pub container: String,
        pub orig: OrigZone,
        pub patched: bool,
        pub prev_touching: i32,
        pub prev_spawned: i32,
        pub deficit_since: Option<(Instant, f64, i32, i32)>,
        pub fail_streak: u32,
        pub backoff_until: Option<Instant>,
    }

    pub(super) struct ReplaceSample {
        pub ts_unix: u64,
        pub zone: String,
        pub container: String,
        pub fast_mode: bool,
        pub wall_ms: f64,
        pub world_dt_s: f64,
        pub count_at_drop: i32,
        pub count_after: i32,
        pub desired: i32,
        pub spawns_added: i32,
        pub world_time: f64,
    }

    pub(super) struct SpawnState {
        layout_verified: Option<bool>,
        pub enabled_spec: (usize, u8),
        player_array_off: Option<usize>,
        update_zone_ok: Option<bool>,
        pub apply_damage_ok: Option<bool>,
        levels_sig: (usize, i32),
        pub zones: Vec<ZoneMonitor>,
        pub zone_idx: HashMap<usize, usize>,
        under_buf: Vec<usize>,
        rr_cursor: usize,
        pub fast_enabled: bool,
        pub player_dist_cap: Option<f32>,
        last_mode_raw: Option<String>,
        pub samples: VecDeque<ReplaceSample>,
        pub total_fast_calls: u64,
        pub total_fast_spawns: u64,
        pub max_tick_us: u64,
        pub last_scan_us: u64,
        pub last_scan_at: Option<Instant>,
        pub kill_test: Option<KillTest>,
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
                last_scan_at: None,
                kill_test: None,
            }
        }
    }

    thread_local! {
        static STATE: RefCell<SpawnState> = RefCell::new(SpawnState::new());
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
        let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
        if !vdata_raw.is_null() && vnum > 0 {
            let vol = unsafe { *(vdata_raw as *const usize) };
            if vol >= 0x10000 && reflect::offset(vol, "HibernatedCountWeights") != Some(VOL_HIBERNATED_WEIGHTS) {
                ok = false;
            }
        }
        eprintln!("livemods/spawns: ANPCZoneManager layout verification: {ok}");
        st.layout_verified = Some(ok);
        ok
    }

    fn can_call_update_zone(st: &mut SpawnState) -> bool {
        *st.update_zone_ok.get_or_insert_with(|| unsafe { prologue_ok(UPDATE_ZONE, UPDATE_ZONE_PROLOGUE) })
    }

    #[inline]
    unsafe fn call_update_zone(zone: usize) -> bool {
        let f: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(UPDATE_ZONE) };
        f(zone)
    }

    #[inline]
    pub(super) unsafe fn zone_is_enabled(zone: usize, spec: (usize, u8)) -> bool {
        (unsafe { *((zone + spec.0) as *const u8) } & spec.1) != 0
    }

    #[inline]
    pub(super) fn zone_weight_and_touching_fast(zone: usize) -> (f32, i32) {
        let mut sum = 0.0f32;
        let (vdata_raw, vnum) = unsafe { read_tarray(zone + ZM_LINKED_VOLUMES_OFF) };
        if !vdata_raw.is_null() {
            let vdata = vdata_raw as *const usize;
            for vi in 0..vnum {
                let vol = unsafe { *vdata.add(vi) };
                if vol >= 0x10000 {
                    sum += unsafe { *((vol + VOL_COUNT_WEIGHTS) as *const f32) };
                    sum += unsafe { *((vol + VOL_HIBERNATED_WEIGHTS) as *const f32) };
                }
            }
        }
        (sum, (sum + 0.001).round() as i32)
    }

    pub(super) fn players_online_count(st: &mut SpawnState, world: usize) -> usize {
        let gs = unsafe { *((world + WORLD_GAME_STATE) as *const usize) };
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
            let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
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
        let path = dir.join(FAST_SPAWNS_MODE);
        let raw_opt = std::fs::read_to_string(&path).ok();
        if raw_opt == st.last_mode_raw {
            return;
        }
        if let Some(ref raw) = raw_opt
            && let Err(why) = gate::verify_spawns_mode(dir, raw)
        {
            eprintln!("livemods/spawns: GATE REFUSED fast-spawns.mode: {why}");
            st.last_mode_raw = raw_opt;
            return;
        }
        st.last_mode_raw = raw_opt.clone();
        let (want_on, want_pdist) = parse_mode(raw_opt.as_deref());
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

    pub fn kill_test_step(dir: &Path) {
        STATE.with(|cell| {
            let Ok(mut st) = cell.try_borrow_mut() else { return };
            if st.kill_test.as_ref().is_none_or(|kt| kt.done) {
                return;
            }
            let world = game_world();
            if world >= 0x10000 {
                poll_kill_test(&mut st, world, dir);
            }
        });
    }

    pub fn tick(dir: &Path, ch: &Changed) {
        let world = game_world();
        if world < 0x10000 {
            return;
        }
        let now = Instant::now();

        STATE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let st = &mut *guard;

            let mode_changed = ch.has(FAST_SPAWNS_MODE);
            if mode_changed {
                check_mode_file(st, dir);
            }

            let Some((levels, lnum)) = world_levels(world) else { return };
            let mut levels_changed = false;
            if st.levels_sig != (levels as usize, lnum as i32) || st.zones.is_empty() {
                refresh_zones(st, world);
                levels_changed = true;
            }
            if st.layout_verified != Some(true) || st.zones.is_empty() {
                return;
            }

            let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
            let fast_enabled = st.fast_enabled;
            let player_dist_cap = st.player_dist_cap;
            let enabled_spec = st.enabled_spec;

            let kill_active = st.kill_test.as_ref().is_some_and(|kt| !kt.done);
            let elapsed_ms = st.last_scan_at.map_or(u128::MAX, |t| now.duration_since(t).as_millis());
            let scan_due = should_run_zone_scan(elapsed_ms, mode_changed || levels_changed, kill_active);
            let scan = scan_due && (fast_enabled || st.zones.iter().any(|z| z.patched));
            if scan {
                st.last_scan_at = Some(now);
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
                    if spawned > zm.prev_spawned
                        && let Some((t0, wt0, c_drop, des0)) = zm.deficit_since.take()
                    {
                        if st.samples.len() >= MAX_SAMPLES {
                            st.samples.pop_front();
                        }
                        st.samples.push_back(ReplaceSample {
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
                        });
                    }
                    if touching >= desired {
                        zm.deficit_since = None;
                    }
                    zm.prev_touching = touching;
                    zm.prev_spawned = spawned;

                    if fast_enabled && touching < desired && !zm.backoff_until.is_some_and(|u| now < u) {
                        st.under_buf.push(idx);
                    }
                }
                st.last_scan_us = scan_t0.elapsed().as_micros() as u64;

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
                            if cur_t >= des || st.zones[zi].backoff_until.is_some_and(|u| Instant::now() < u) {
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
                                st.total_fast_spawns += (after_spawned - before_spawned) as u64;
                                zm.fail_streak = 0;
                                zm.backoff_until = None;
                                if let Some((t0, wt0, c_drop, des0)) = zm.deficit_since.take() {
                                    if st.samples.len() >= MAX_SAMPLES {
                                        st.samples.pop_front();
                                    }
                                    st.samples.push_back(ReplaceSample {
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
                                    });
                                }
                            } else {
                                zm.fail_streak = zm.fail_streak.saturating_add(1);
                                zm.backoff_until = Some(Instant::now() + Duration::from_secs(backoff_secs(zm.fail_streak)));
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

            if ch.has(SPAWN_DIAG_REQ) && std::fs::remove_file(dir.join(SPAWN_DIAG_REQ)).is_ok() {
                write_diag(st, world, dir);
            }
            let kill_req = dir.join(SPAWN_KILL_TEST_REQ);
            if let Some(spec) = ch.has(SPAWN_KILL_TEST_REQ).then(|| std::fs::read_to_string(&kill_req).ok()).flatten() {
                let _ = std::fs::remove_file(&kill_req);
                if is_prod_map(Some(dir)) {
                    let msg = "REFUSED: live kill tests are disabled on production maps; run on a staging testmap (ark testmap up)";
                    eprintln!("livemods/spawns: GATE {msg}");
                    gate::write_refusal(Some(dir), "kill_test", "", msg);
                    atomic_write_logged(
                        "livemods",
                        &dir.join(SPAWN_KILL_TEST_JSON),
                        &format!("{{\"error\":\"{msg}\"}}\n"),
                    );
                } else {
                    start_kill_test(st, world, &spec, dir);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_file_parser_handles_defaults_off_and_player_dist_overrides() {
        assert_eq!(parse_mode(None), (true, Some(DEFAULT_PLAYER_DIST_CAP)));
        assert_eq!(parse_mode(Some("on\n")), (true, Some(DEFAULT_PLAYER_DIST_CAP)));
        assert_eq!(parse_mode(Some("off\n")), (false, None));
        assert_eq!(parse_mode(Some("on player_dist=orig")), (true, None));
        assert_eq!(parse_mode(Some("on player_dist=12000")), (true, Some(12_000.0)));
        assert_eq!(parse_mode(Some("on player_dist=-5")), (true, None));
    }

    #[test]
    fn backoff_escalates_monotonically_and_caps_at_30s() {
        assert_eq!(backoff_secs(0), 0);
        assert_eq!(backoff_secs(1), 2);
        assert_eq!(backoff_secs(2), 5);
        assert_eq!(backoff_secs(3), 15);
        assert_eq!(backoff_secs(4), 30);
        assert_eq!(backoff_secs(100), 30);
    }

    #[test]
    fn zone_scan_throttles_steady_state_to_500ms_and_wakes_immediately_on_mode_or_kill_test() {
        assert!(!should_run_zone_scan(0, false, false));
        assert!(!should_run_zone_scan(499, false, false));
        assert!(should_run_zone_scan(500, false, false));
        assert!(should_run_zone_scan(0, true, false));
        assert!(should_run_zone_scan(0, false, true));
    }
}
