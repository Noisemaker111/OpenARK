// telemetry.rs — Lightweight runtime telemetry hooks on OverlappingActorsTraceBP, PrimalDino::Destroy, and Chaos PreFilter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use asa_abi::{hooks, HostApi};

use crate::uobject_census::resolve_fname;
use crate::{host, log};

static ORIG_OVERLAP_BP: AtomicUsize = AtomicUsize::new(0);
static ORIG_DINO_DESTROY: AtomicUsize = AtomicUsize::new(0);
static ORIG_CHAOS_PREFILTER: AtomicUsize = AtomicUsize::new(0);

static PREFILTER_CALLS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_MAX_IGNORED_ACTORS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_MAX_IGNORED_COMPS: AtomicU64 = AtomicU64::new(0);
static PREFILTER_SUM_IGNORED_ACTORS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct OverlapStat {
    calls: u64,
    hits: u64,
    total_us: u64,
    max_us: u64,
    last_radius: f32,
    last_channel: u32,
    last_complex: u8,
    last_tag: String,
    sample_actor: String,
}

#[derive(Default)]
struct TelemetryState {
    overlaps_by_class: HashMap<String, OverlapStat>,
    destroys_by_class: HashMap<String, u64>,
    last_dump: Option<Instant>,
}

static STATE: Mutex<Option<TelemetryState>> = Mutex::new(None);

fn read_uobject_class_and_name(exe_base: usize, obj: usize) -> (String, String) {
    if obj < 0x10000 || obj >= 0x0000_7FFF_FFFF_0000 || (obj & 7) != 0 {
        return ("<null>".into(), "<null>".into());
    }
    let cls = unsafe { *((obj + 0x10) as *const usize) };
    let name_idx = unsafe { *((obj + 0x18) as *const u32) };
    let obj_name = resolve_fname(exe_base, name_idx).unwrap_or_else(|| format!("0x{obj:X}"));
    let cls_name = if cls > 0x10000 && cls < 0x0000_7FFF_FFFF_0000 && (cls & 7) == 0 {
        let cidx = unsafe { *((cls + 0x18) as *const u32) };
        resolve_fname(exe_base, cidx).unwrap_or_else(|| format!("cls@0x{cls:X}"))
    } else {
        "<bad_cls>".into()
    };
    (cls_name, obj_name)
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
            e.last_radius = radius;
            e.last_channel = channel;
            e.last_complex = trace_complex;
            if !tag_str.is_empty() {
                e.last_tag = tag_str;
            }
            if e.sample_actor.is_empty() {
                e.sample_actor = obj_name;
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
    if this > 0x10000 {
        let ignored_actors_box = unsafe { *((this + 0x10) as *const usize) };
        if ignored_actors_box > 0x10000 {
            let n = unsafe { *((ignored_actors_box + 0x28) as *const i32) }.max(0) as u64;
            PREFILTER_SUM_IGNORED_ACTORS.fetch_add(n, Ordering::Relaxed);
            PREFILTER_MAX_IGNORED_ACTORS.fetch_max(n, Ordering::Relaxed);
        }
        let ignored_comps_box = unsafe { *((this + 0x18) as *const usize) };
        if ignored_comps_box > 0x10000 {
            let n = unsafe { *((ignored_comps_box + 0x18) as *const i32) }.max(0) as u64;
            PREFILTER_MAX_IGNORED_COMPS.fetch_max(n, Ordering::Relaxed);
        }
    }
    let orig: FnChaosPreFilter =
        unsafe { std::mem::transmute(ORIG_CHAOS_PREFILTER.load(Ordering::Acquire)) };
    unsafe { orig(this, a2, a3, a4) }
}

fn maybe_dump_locked(st: &mut TelemetryState) {
    let should = match st.last_dump {
        None => {
            st.last_dump = Some(Instant::now());
            false
        }
        Some(t) => t.elapsed().as_secs() >= 8,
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
    for (cls, s) in ov.iter().take(12) {
        log(&format!(
            "TELEMETRY OverlapBP: class={cls} calls={} hits={} total={:.1}ms max={:.2}ms rad={:.1} ch={} complex={} tag='{}' actor='{}'",
            s.calls,
            s.hits,
            s.total_us as f64 / 1000.0,
            s.max_us as f64 / 1000.0,
            s.last_radius,
            s.last_channel,
            s.last_complex,
            s.last_tag,
            s.sample_actor
        ));
    }

    let mut dst: Vec<(&String, &u64)> = st.destroys_by_class.iter().collect();
    dst.sort_by(|a, b| b.1.cmp(a.1));
    if !dst.is_empty() {
        let top: Vec<String> = dst
            .iter()
            .take(10)
            .map(|(c, n)| format!("{c}={n}"))
            .collect();
        log(&format!("TELEMETRY DinoDestroy top: {}", top.join(", ")));
    }
}

pub fn install(h: &HostApi) {
    let t1 = hooks::OVERLAPPING_ACTORS_TRACE_BP;
    let rc1 = unsafe {
        (h.hook_detour)(
            h.exe_base + t1.rva as usize,
            t1.expected_bytes.as_ptr(),
            t1.expected_bytes.len(),
            hook_overlapping_actors_trace_bp as *const () as usize,
            &ORIG_OVERLAP_BP,
        )
    };
    let t2 = hooks::PRIMAL_DINO_DESTROY;
    let rc2 = unsafe {
        (h.hook_detour)(
            h.exe_base + t2.rva as usize,
            t2.expected_bytes.as_ptr(),
            t2.expected_bytes.len(),
            hook_primal_dino_destroy as *const () as usize,
            &ORIG_DINO_DESTROY,
        )
    };
    let t3 = hooks::CHAOS_PREFILTER;
    let rc3 = unsafe {
        (h.hook_detour)(
            h.exe_base + t3.rva as usize,
            t3.expected_bytes.as_ptr(),
            t3.expected_bytes.len(),
            hook_chaos_prefilter as *const () as usize,
            &ORIG_CHAOS_PREFILTER,
        )
    };
    log(&format!(
        "telemetry hooks installed: OverlapBP={rc1} DinoDestroy={rc2} PreFilter={rc3}"
    ));
}

pub fn flush() {
    if let Ok(g) = STATE.lock() {
        if let Some(st) = g.as_ref() {
            dump_locked(st);
        }
    }
}
