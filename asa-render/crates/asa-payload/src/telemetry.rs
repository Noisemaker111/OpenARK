// telemetry.rs — Lightweight runtime telemetry hooks on OverlappingActorsTraceBP, PrimalDino::Destroy,
// Chaos PreFilter, ANPCZoneManager::CheckIncreaseNPC, and GeneTraits BPGetCustomBlueprintData.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use asa_abi::{globals, hooks, HostApi};
use asa_sdk::classes::NPCZoneManager;

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(NPCZoneManager::LINKED_ZONE_SPAWN_VOLUME_ENTRIES == 0x04A8);
const _: () = assert!(NPCZoneManager::B_ENABLED == 0x0520);
const _: () = assert!(NPCZoneManager::USE_DESIRED_NUMBER_OF_NPC == 0x0610);
const _: () = assert!(NPCZoneManager::NUM_NPC_SPAWNED == 0x0620);
const _: () = assert!(NPCZoneManager::NUM_SPAWN_FAILURES == 0x0624);

use crate::uobject_census::resolve_fname;
use crate::{host, log};

static ORIG_OVERLAP_BP: AtomicUsize = AtomicUsize::new(0);
static ORIG_DINO_DESTROY: AtomicUsize = AtomicUsize::new(0);
static ORIG_CHAOS_PREFILTER: AtomicUsize = AtomicUsize::new(0);
static ORIG_CHECK_INCREASE_NPC: AtomicUsize = AtomicUsize::new(0);
static ORIG_GM_CUSTOM_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_DINO_CUSTOM_DATA: AtomicUsize = AtomicUsize::new(0);

static PREFILTER_CALLS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_MAX_IGNORED_ACTORS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_MAX_IGNORED_COMPS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_SUM_IGNORED_ACTORS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_SUM_IGNORED_COMPS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct OverlapStat {
    calls: u64,
    hits: u64,
    total_us: u64,
    max_us: u64,
    sum_results: u64,
    max_results: u64,
    last_radius: f32,
    last_channel: u32,
    last_complex: u8,
    last_tag: String,
    sample_actor: String,
    sample_hit_classes: String,
}

#[derive(Default)]
struct SpawnerStat {
    calls: u64,
    total_us: u64,
    max_us: u64,
    last_desired: i32,
    last_cur: i32,
    last_fails: i32,
    last_enabled: u8,
    max_ignore_len: i32,
    sample_ignore_cls: String,
}

#[derive(Default)]
struct CustomDataStat {
    calls: u64,
    ret_true: u64,
    out_bool_true: u64,
    total_us: u64,
    last_out_i32: i32,
    sample_target_cls: String,
}

#[derive(Default)]
struct TelemetryState {
    overlaps_by_class: HashMap<String, OverlapStat>,
    destroys_by_class: HashMap<String, u64>,
    spawners_by_name: HashMap<String, SpawnerStat>,
    gm_custom_by_name: HashMap<String, CustomDataStat>,
    dino_custom_by_name: HashMap<String, CustomDataStat>,
    last_dump: Option<Instant>,
}

static STATE: Mutex<Option<TelemetryState>> = Mutex::new(None);

fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

fn read_uobject_class_and_name(exe_base: usize, obj: usize) -> (String, String) {
    if !valid_ptr(obj) {
        return ("<null>".into(), "<null>".into());
    }
    let cls = unsafe { *((obj + 0x10) as *const usize) };
    let name_idx = unsafe { *((obj + 0x18) as *const u32) };
    let obj_name = resolve_fname(exe_base, name_idx).unwrap_or_else(|| format!("0x{obj:X}"));
    let cls_name = if valid_ptr(cls) {
        let cidx = unsafe { *((cls + 0x18) as *const u32) };
        resolve_fname(exe_base, cidx).unwrap_or_else(|| format!("cls@0x{cls:X}"))
    } else {
        "<bad_cls>".into()
    };
    (cls_name, obj_name)
}

fn lookup_uobject_by_index(exe_base: usize, idx: i32) -> Option<usize> {
    if idx < 0 {
        return None;
    }
    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    if !valid_ptr(chunks_ptr) || idx >= num_elements {
        return None;
    }
    let chunk_idx = (idx as usize) >> 16;
    let in_chunk = (idx as usize) & 0xFFFF;
    let chunk = unsafe { *((chunks_ptr + chunk_idx * 8) as *const usize) };
    if !valid_ptr(chunk) {
        return None;
    }
    let obj = unsafe { *((chunk + in_chunk * 0x18 + 0x08) as *const usize) };
    if valid_ptr(obj) {
        Some(obj)
    } else {
        None
    }
}

type FnOverlappingActorsTraceBp = unsafe extern "C" fn(
    world_ctx: usize,
    out_overlaps: usize,
    pos: *const [f64; 3],
    radius: f32,
    channel: u32,
    ignored_actor: usize,
    trace_tag: u64,
    trace_complex: u8,
) -> u8;

unsafe extern "C" fn hook_overlapping_actors_trace_bp(
    world_ctx: usize,
    out_overlaps: usize,
    pos: *const [f64; 3],
    radius: f32,
    channel: u32,
    ignored_actor: usize,
    trace_tag: u64,
    trace_complex: u8,
) -> u8 {
    let orig: FnOverlappingActorsTraceBp =
        unsafe { std::mem::transmute(ORIG_OVERLAP_BP.load(Ordering::Acquire)) };
    let t0 = Instant::now();
    let res = unsafe {
        orig(
            world_ctx,
            out_overlaps,
            pos,
            radius,
            channel,
            ignored_actor,
            trace_tag,
            trace_complex,
        )
    };
    let us = t0.elapsed().as_micros() as u64;

    if let Some(h) = host() {
        let (cls_name, obj_name) = read_uobject_class_and_name(h.exe_base, world_ctx);
        let tag_str = resolve_fname(h.exe_base, trace_tag as u32).unwrap_or_default();
        let num_res = if valid_ptr(out_overlaps) {
            unsafe { *((out_overlaps + 8) as *const i32) }.max(0) as u64
        } else {
            0
        };
        if let Ok(mut g) = STATE.try_lock() {
            let st = g.get_or_insert_with(TelemetryState::default);
            let e = st.overlaps_by_class.entry(cls_name).or_default();
            e.calls += 1;
            if res != 0 {
                e.hits += 1;
            }
            e.total_us += us;
            if us > e.max_us {
                e.max_us = us;
            }
            e.sum_results += num_res;
            if num_res > e.max_results {
                e.max_results = num_res;
            }
            e.last_radius = radius;
            e.last_channel = channel;
            e.last_complex = trace_complex;
            if !tag_str.is_empty() {
                e.last_tag = tag_str;
            }
            if e.sample_actor.is_empty() {
                e.sample_actor = obj_name;
            }
            if e.sample_hit_classes.is_empty() && num_res > 0 && valid_ptr(out_overlaps) {
                let data_ptr = unsafe { *(out_overlaps as *const usize) };
                if valid_ptr(data_ptr) {
                    let mut counts: HashMap<String, u32> = HashMap::new();
                    let sample_n = (num_res as usize).min(64);
                    for i in 0..sample_n {
                        let elem = data_ptr + i * 0x48;
                        // UE5 FOverlapResult: +0x00 FActorInstanceHandle (ObjectIndex at +0x00, or Component TWeakObjectPtr at +0x18/+0x20)
                        let mut found = false;
                        for off in [0usize, 0x08, 0x10, 0x18, 0x20, 0x28] {
                            let idx = unsafe { *((elem + off) as *const i32) };
                            if idx > 0 && idx < 2_000_000 {
                                if let Some(obj) = lookup_uobject_by_index(h.exe_base, idx) {
                                    let (c, _) = read_uobject_class_and_name(h.exe_base, obj);
                                    if !c.starts_with('<') {
                                        *counts.entry(format!("{c}@{off:x}")).or_insert(0) += 1;
                                        found = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if !found {
                            *counts.entry("unknown".into()).or_insert(0) += 1;
                        }
                    }
                    let mut v: Vec<(String, u32)> = counts.into_iter().collect();
                    v.sort_by(|a, b| b.1.cmp(&a.1));
                    e.sample_hit_classes = v
                        .into_iter()
                        .take(5)
                        .map(|(k, n)| format!("{k}:{n}"))
                        .collect::<Vec<_>>()
                        .join(",");
                }
            }
            maybe_dump_locked(st);
        }
    }
    res
}

type FnPrimalDinoDestroy = unsafe extern "C" fn(this: usize, net_force: u8, modify_level: u8) -> u8;

unsafe extern "C" fn hook_primal_dino_destroy(
    this: usize,
    net_force: u8,
    modify_level: u8,
) -> u8 {
    if let Some(h) = host() {
        let (cls_name, _) = read_uobject_class_and_name(h.exe_base, this);
        if let Ok(mut g) = STATE.try_lock() {
            let st = g.get_or_insert_with(TelemetryState::default);
            *st.destroys_by_class.entry(cls_name).or_insert(0) += 1;
            maybe_dump_locked(st);
        }
    }
    let orig: FnPrimalDinoDestroy =
        unsafe { std::mem::transmute(ORIG_DINO_DESTROY.load(Ordering::Acquire)) };
    unsafe { orig(this, net_force, modify_level) }
}

type FnChaosPreFilter = unsafe extern "C" fn(this: usize, a2: usize, a3: usize, a4: usize) -> u8;

unsafe extern "C" fn hook_chaos_prefilter(this: usize, a2: usize, a3: usize, a4: usize) -> u8 {
    PREFILTER_CALLS.fetch_add(1, Ordering::Relaxed);
    if valid_ptr(this) {
        // Verified via disassembly of 0x02DF6C60:
        //   [this + 0x18] = IgnoreActors (TInlineAllocator<4>, ArrayNum at +0x18)
        //   [this + 0x10] = IgnoreComponents (TInlineAllocator<8>, ArrayNum at +0x28)
        let ignored_actors_box = unsafe { *((this + 0x18) as *const usize) };
        if valid_ptr(ignored_actors_box) {
            let n = unsafe { *((ignored_actors_box + 0x18) as *const i32) }.max(0) as u64;
            PREFILTER_SUM_IGNORED_ACTORS.fetch_add(n, Ordering::Relaxed);
            PREFILTER_MAX_IGNORED_ACTORS.fetch_max(n, Ordering::Relaxed);
        }
        let ignored_comps_box = unsafe { *((this + 0x10) as *const usize) };
        if valid_ptr(ignored_comps_box) {
            let n = unsafe { *((ignored_comps_box + 0x28) as *const i32) }.max(0) as u64;
            PREFILTER_SUM_IGNORED_COMPS.fetch_add(n, Ordering::Relaxed);
            PREFILTER_MAX_IGNORED_COMPS.fetch_max(n, Ordering::Relaxed);
        }
    }
    let orig: FnChaosPreFilter =
        unsafe { std::mem::transmute(ORIG_CHAOS_PREFILTER.load(Ordering::Acquire)) };
    unsafe { orig(this, a2, a3, a4) }
}

type FnCheckIncreaseNpc = unsafe extern "C" fn(this: usize) -> u8;

unsafe extern "C" fn hook_check_increase_npc(this: usize) -> u8 {
    let orig: FnCheckIncreaseNpc =
        unsafe { std::mem::transmute(ORIG_CHECK_INCREASE_NPC.load(Ordering::Acquire)) };
    let t0 = Instant::now();
    let res = unsafe { orig(this) };
    let us = t0.elapsed().as_micros() as u64;

    if valid_ptr(this) {
        if let Some(h) = host() {
            // Only lock on slow (>200us) or sampled calls to keep overhead near zero
            if us >= 200 {
                let (_, obj_name) = read_uobject_class_and_name(h.exe_base, this);
                let spawner_ptr = this as *const u8;
                let enabled = u8::from(unsafe { NPCZoneManager::b_enabled(spawner_ptr) }.unwrap_or(false));
                let desired = unsafe { NPCZoneManager::use_desired_number_of_npc(spawner_ptr) }.unwrap_or(0);
                let cur = unsafe { NPCZoneManager::num_npc_spawned(spawner_ptr) }.unwrap_or(0);
                let fails = unsafe { NPCZoneManager::num_spawn_failures(spawner_ptr) }.unwrap_or(0);

                // Inspect LinkedZoneSpawnVolumeEntries (`TArrayRaw`, stride 0x50, IgnoreActors TArray at +0x18)
                let locs = unsafe { NPCZoneManager::linked_zone_spawn_volume_entries(spawner_ptr) }
                    .unwrap_or_default();
                let locs_ptr = locs.data as usize;
                let locs_num = locs.count.clamp(0, 64);
                let mut max_ign = 0i32;
                let mut sample_ign_actor = 0usize;
                if valid_ptr(locs_ptr) {
                    for i in 0..locs_num as usize {
                        let entry = locs_ptr + i * 0x50;
                        let ign_ptr = unsafe { *((entry + 0x18) as *const usize) };
                        let ign_num = unsafe { *((entry + 0x20) as *const i32) };
                        if ign_num > max_ign {
                            max_ign = ign_num;
                            if valid_ptr(ign_ptr) && ign_num > 0 {
                                sample_ign_actor = unsafe { *(ign_ptr as *const usize) };
                            }
                        }
                    }
                }
                let sample_cls = if valid_ptr(sample_ign_actor) {
                    read_uobject_class_and_name(h.exe_base, sample_ign_actor).0
                } else {
                    String::new()
                };

                if let Ok(mut g) = STATE.try_lock() {
                    let st = g.get_or_insert_with(TelemetryState::default);
                    let e = st.spawners_by_name.entry(obj_name).or_default();
                    e.calls += 1;
                    e.total_us += us;
                    if us > e.max_us {
                        e.max_us = us;
                    }
                    e.last_desired = desired;
                    e.last_cur = cur;
                    e.last_fails = fails;
                    e.last_enabled = enabled;
                    if max_ign > e.max_ignore_len {
                        e.max_ignore_len = max_ign;
                    }
                    if e.sample_ignore_cls.is_empty() && !sample_cls.is_empty() {
                        e.sample_ignore_cls = sample_cls;
                    }
                    maybe_dump_locked(st);
                }
            }
        }
    }
    res
}

type FnBpCustomData = unsafe extern "C" fn(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8;

unsafe extern "C" fn hook_gm_custom_data(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8 {
    let orig: FnBpCustomData =
        unsafe { std::mem::transmute(ORIG_GM_CUSTOM_DATA.load(Ordering::Acquire)) };
    let t0 = Instant::now();
    let res = unsafe { orig(this, query_name, in_data, out_data) };
    let us = t0.elapsed().as_micros() as u64;

    if let Some(h) = host() {
        let qname = resolve_fname(h.exe_base, query_name as u32)
            .unwrap_or_else(|| format!("fn_{}", query_name as u32));
        let out_b = if valid_ptr(out_data) {
            unsafe { *(out_data as *const u8) }
        } else {
            0
        };
        let out_i = if valid_ptr(out_data) {
            unsafe { *((out_data + 8) as *const i32) }
        } else {
            0
        };
        if let Ok(mut g) = STATE.try_lock() {
            let st = g.get_or_insert_with(TelemetryState::default);
            let e = st.gm_custom_by_name.entry(qname).or_default();
            e.calls += 1;
            if res != 0 {
                e.ret_true += 1;
            }
            if out_b != 0 {
                e.out_bool_true += 1;
            }
            e.total_us += us;
            e.last_out_i32 = out_i;
            if e.sample_target_cls.is_empty() {
                e.sample_target_cls = read_uobject_class_and_name(h.exe_base, this).0;
            }
            maybe_dump_locked(st);
        }
    }
    res
}

unsafe extern "C" fn hook_dino_custom_data(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8 {
    let orig: FnBpCustomData =
        unsafe { std::mem::transmute(ORIG_DINO_CUSTOM_DATA.load(Ordering::Acquire)) };
    let t0 = Instant::now();
    let res = unsafe { orig(this, query_name, in_data, out_data) };
    let us = t0.elapsed().as_micros() as u64;

    if let Some(h) = host() {
        let qname = resolve_fname(h.exe_base, query_name as u32)
            .unwrap_or_else(|| format!("fn_{}", query_name as u32));
        let out_b = if valid_ptr(out_data) {
            unsafe { *(out_data as *const u8) }
        } else {
            0
        };
        let out_i = if valid_ptr(out_data) {
            unsafe { *((out_data + 8) as *const i32) }
        } else {
            0
        };
        if let Ok(mut g) = STATE.try_lock() {
            let st = g.get_or_insert_with(TelemetryState::default);
            let e = st.dino_custom_by_name.entry(qname).or_default();
            e.calls += 1;
            if res != 0 {
                e.ret_true += 1;
            }
            if out_b != 0 {
                e.out_bool_true += 1;
            }
            e.total_us += us;
            e.last_out_i32 = out_i;
            if e.sample_target_cls.is_empty() {
                e.sample_target_cls = read_uobject_class_and_name(h.exe_base, this).0;
            }
            maybe_dump_locked(st);
        }
    }
    res
}

fn maybe_dump_locked(st: &mut TelemetryState) {
    let should = match st.last_dump {
        None => {
            st.last_dump = Some(Instant::now());
            false
        }
        Some(t) => t.elapsed().as_secs() >= 10,
    };
    if !should {
        return;
    }
    st.last_dump = Some(Instant::now());
    dump_locked(st);
}

fn dump_locked(st: &TelemetryState) {
    let pf_calls = PREFILTER_CALLS.load(Ordering::Relaxed);
    let pf_max_a = PREFILTER_MAX_IGNORED_ACTORS.load(Ordering::Relaxed);
    let pf_max_c = PREFILTER_MAX_IGNORED_COMPS.load(Ordering::Relaxed);
    let pf_avg_a = if pf_calls > 0 {
        PREFILTER_SUM_IGNORED_ACTORS.load(Ordering::Relaxed) as f64 / pf_calls as f64
    } else {
        0.0
    };
    log(&format!(
        "TELEMETRY PreFilter: calls={pf_calls} max_ignored_actors={pf_max_a} avg_ignored_actors={pf_avg_a:.1} max_ignored_comps={pf_max_c}"
    ));

    let mut ov: Vec<(&String, &OverlapStat)> = st.overlaps_by_class.iter().collect();
    ov.sort_by(|a, b| b.1.total_us.cmp(&a.1.total_us));
    for (cls, s) in ov.iter().take(6) {
        let avg_res = if s.calls > 0 {
            s.sum_results as f64 / s.calls as f64
        } else {
            0.0
        };
        log(&format!(
            "TELEMETRY OverlapBP: class={cls} calls={} hits={} total={:.1}ms max={:.2}ms rad={:.1} ch={} avg_res={:.1} max_res={} hit_cls=[{}]",
            s.calls,
            s.hits,
            s.total_us as f64 / 1000.0,
            s.max_us as f64 / 1000.0,
            s.last_radius,
            s.last_channel,
            avg_res,
            s.max_results,
            s.sample_hit_classes
        ));
    }

    let mut dst: Vec<(&String, &u64)> = st.destroys_by_class.iter().collect();
    dst.sort_by(|a, b| b.1.cmp(a.1));
    if !dst.is_empty() {
        let top: Vec<String> = dst
            .iter()
            .take(8)
            .map(|(c, n)| format!("{c}={n}"))
            .collect();
        log(&format!("TELEMETRY DinoDestroy top: {}", top.join(", ")));
    }

    let mut sp: Vec<(&String, &SpawnerStat)> = st.spawners_by_name.iter().collect();
    sp.sort_by(|a, b| b.1.total_us.cmp(&a.1.total_us));
    for (name, s) in sp.iter().take(8) {
        log(&format!(
            "TELEMETRY Spawner: {name} calls={} total={:.1}ms max={:.1}ms cur={}/{} fails={} en={} max_ign={} ign_cls={}",
            s.calls,
            s.total_us as f64 / 1000.0,
            s.max_us as f64 / 1000.0,
            s.last_cur,
            s.last_desired,
            s.last_fails,
            s.last_enabled,
            s.max_ignore_len,
            s.sample_ignore_cls
        ));
    }

    let mut gm: Vec<(&String, &CustomDataStat)> = st.gm_custom_by_name.iter().collect();
    gm.sort_by(|a, b| b.1.total_us.cmp(&a.1.total_us));
    for (name, s) in gm.iter().take(6) {
        log(&format!(
            "TELEMETRY GMCustomData: {name} calls={} retT={} outBoolT={} outI32={} total={:.1}ms cls={}",
            s.calls,
            s.ret_true,
            s.out_bool_true,
            s.last_out_i32,
            s.total_us as f64 / 1000.0,
            s.sample_target_cls
        ));
    }

    let mut dc: Vec<(&String, &CustomDataStat)> = st.dino_custom_by_name.iter().collect();
    dc.sort_by(|a, b| b.1.total_us.cmp(&a.1.total_us));
    for (name, s) in dc.iter().take(6) {
        log(&format!(
            "TELEMETRY DinoCustomData: {name} calls={} retT={} outBoolT={} outI32={} total={:.1}ms cls={}",
            s.calls,
            s.ret_true,
            s.out_bool_true,
            s.last_out_i32,
            s.total_us as f64 / 1000.0,
            s.sample_target_cls
        ));
    }
}

pub fn install(h: &HostApi, hook_custom_data: bool) {
    let hook = |spec: asa_abi::TargetSpec, repl: usize, slot: &AtomicUsize| -> i32 {
        unsafe {
            (h.hook_detour)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl,
                slot,
            )
        }
    };
    let rc1 = hook(
        hooks::OVERLAPPING_ACTORS_TRACE_BP,
        hook_overlapping_actors_trace_bp as *const () as usize,
        &ORIG_OVERLAP_BP,
    );
    let rc2 = hook(
        hooks::PRIMAL_DINO_DESTROY,
        hook_primal_dino_destroy as *const () as usize,
        &ORIG_DINO_DESTROY,
    );
    let rc3 = hook(
        hooks::CHAOS_PREFILTER,
        hook_chaos_prefilter as *const () as usize,
        &ORIG_CHAOS_PREFILTER,
    );
    let rc4 = if hook_custom_data {
        hook(
            hooks::CHECK_INCREASE_NPC,
            hook_check_increase_npc as *const () as usize,
            &ORIG_CHECK_INCREASE_NPC,
        )
    } else {
        99
    };
    let (rc5, rc6) = if hook_custom_data {
        (
            hook(
                hooks::GAMEMODE_BP_CUSTOM_DATA,
                hook_gm_custom_data as *const () as usize,
                &ORIG_GM_CUSTOM_DATA,
            ),
            hook(
                hooks::DINO_BP_CUSTOM_DATA,
                hook_dino_custom_data as *const () as usize,
                &ORIG_DINO_CUSTOM_DATA,
            ),
        )
    } else {
        (99, 99)
    };
    log(&format!(
        "telemetry hooks installed: OverlapBP={rc1} DinoDestroy={rc2} PreFilter={rc3} CheckIncNPC={rc4} GMCustom={rc5} DinoCustom={rc6}"
    ));
}

pub fn flush() {
    if let Ok(g) = STATE.lock() {
        if let Some(st) = g.as_ref() {
            dump_locked(st);
        }
    }
}
