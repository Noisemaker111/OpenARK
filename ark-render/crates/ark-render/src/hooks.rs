//! Every slot of both RHI tables runs through a generated wrapper that reports here.
//! That gives two things on any normal play session, with nothing to start by hand:
//! - `ark-render-profile.txt`: frame times, and how much of each frame the renderer's
//!   own calls take, per method. If renderer calls are a small part of a slow frame,
//!   the time is in the game thread or the GPU, not here.
//! - `ark-render-shaders/`: every shader the game creates, as the DXBC it hands the
//!   driver. That set is what the DXBC -> SPIR-V translator has to cover.
use crate::rhi;
use crate::rhi_table::Swapped;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

const TABLES: [&[rhi::Slot]; 2] = [&rhi::dynamic_rhi::TABLE, &rhi::command_context::TABLE];
const MAX_SLOTS: usize = 256;

struct Stats {
    calls: [[AtomicU64; MAX_SLOTS]; 2],
    nanos: [[AtomicU64; MAX_SLOTS]; 2],
}

static ORIGINAL: [OnceLock<&'static [usize]>; 2] = [OnceLock::new(), OnceLock::new()];
static STATS: Stats = Stats {
    calls: [const { [const { AtomicU64::new(0) }; MAX_SLOTS] }; 2],
    nanos: [const { [const { AtomicU64::new(0) }; MAX_SLOTS] }; 2],
};
static START: OnceLock<Instant> = OnceLock::new();
static SHADER_SLOTS: OnceLock<Vec<bool>> = OnceLock::new();
static DUMP_SHADERS: OnceLock<bool> = OnceLock::new();
static END_FRAME_SLOT: OnceLock<usize> = OnceLock::new();
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_NS: AtomicU64 = AtomicU64::new(0);
/// Frame-time histogram in 1 ms buckets up to 250 ms (last bucket: slower).
static FRAME_MS: [AtomicU64; 251] = [const { AtomicU64::new(0) }; 251];
/// Lock-free ring buffer of recent per-frame durations in microseconds for 1%/0.1% low FPS,
/// p99.9, and >2x median stutter calculations on the diag thread.
const FRAME_RING_LEN: usize = 4096;
static FRAME_RING: [AtomicU32; FRAME_RING_LEN] = [const { AtomicU32::new(0) }; FRAME_RING_LEN];
static FRAME_RING_POS: AtomicU64 = AtomicU64::new(0);
static HITCHES_33MS: AtomicU64 = AtomicU64::new(0);
static HITCHES_100MS: AtomicU64 = AtomicU64::new(0);
static FREEZES_500MS: AtomicU64 = AtomicU64::new(0);

/// Frame-pacing metrics computed per 10 s stretch and per session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FramePacing {
    pub one_pct_low_fps: f64,
    pub point_one_pct_low_fps: f64,
    pub p99_9_ms: f64,
    pub stutter_frames: u64,
    pub hitches_33ms: u64,
    pub hitches_100ms: u64,
    pub freezes_500ms: u64,
}

/// Pure frame-pacing math from a slice of frame durations in microseconds.
pub fn compute_frame_pacing(
    frame_us: &[u32],
    hitches_33ms: u64,
    hitches_100ms: u64,
    freezes_500ms: u64,
) -> FramePacing {
    if frame_us.is_empty() {
        return FramePacing {
            hitches_33ms,
            hitches_100ms,
            freezes_500ms,
            ..Default::default()
        };
    }
    let mut s: Vec<u32> = frame_us.iter().copied().filter(|&v| v > 0).collect();
    if s.is_empty() {
        return FramePacing {
            hitches_33ms,
            hitches_100ms,
            freezes_500ms,
            ..Default::default()
        };
    }
    s.sort_unstable();
    let n = s.len();
    let median_us = s[n / 2] as u64;
    let p99_9_idx = ((n as f64) * 0.999) as usize;
    let p99_9_ms = s[p99_9_idx.min(n - 1)] as f64 / 1000.0;

    let k1 = ((n as f64) * 0.01).ceil().max(1.0) as usize;
    let slow_1_sum: u64 = s[n.saturating_sub(k1)..].iter().map(|&v| v as u64).sum();
    let slow_1_avg_ms = (slow_1_sum as f64 / k1 as f64) / 1000.0;
    let one_pct_low_fps = if slow_1_avg_ms > 0.0 { 1000.0 / slow_1_avg_ms } else { 0.0 };

    let k01 = ((n as f64) * 0.001).ceil().max(1.0) as usize;
    let slow_01_sum: u64 = s[n.saturating_sub(k01)..].iter().map(|&v| v as u64).sum();
    let slow_01_avg_ms = (slow_01_sum as f64 / k01 as f64) / 1000.0;
    let point_one_pct_low_fps = if slow_01_avg_ms > 0.0 { 1000.0 / slow_01_avg_ms } else { 0.0 };

    let stutter_frames = if median_us > 0 {
        s.iter().filter(|&&us| (us as u64) > median_us * 2).count() as u64
    } else {
        0
    };

    FramePacing {
        one_pct_low_fps,
        point_one_pct_low_fps,
        p99_9_ms,
        stutter_frames,
        hitches_33ms,
        hitches_100ms,
        freezes_500ms,
    }
}

fn read_ring_slice(start_pos: u64, end_pos: u64) -> Vec<u32> {
    let count = end_pos.saturating_sub(start_pos).min(FRAME_RING_LEN as u64) as usize;
    let from = end_pos.saturating_sub(count as u64);
    let mut out = Vec::with_capacity(count);
    for pos in from..end_pos {
        out.push(FRAME_RING[(pos as usize) & (FRAME_RING_LEN - 1)].load(Relaxed));
    }
    out
}

/// The engine's own `stat unit` numbers (game thread, render thread, GPU, in CPU
/// cycles of the last frame), read each frame so the profile says which one sets the
/// frame time without anyone typing a console command.
struct EngineTimes {
    cycles: [usize; 3],
    seconds_per_cycle: usize,
}
static ENGINE_TIMES: OnceLock<Option<EngineTimes>> = OnceLock::new();
static THREAD_NS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BOUND_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const THREAD_NAMES: [&str; 3] = ["game thread", "render thread", "GPU"];

/// What a draw is, for the instancing estimate: 1 = draw, 2 = only changes per-object
/// constants (uniform buffers, loose parameters), 0 = changes other state.
static DRAW_KIND: OnceLock<Vec<u8>> = OnceLock::new();
/// Draws whose only state change since the previous draw on that thread was per-object
/// constants: the ones one instanced draw could absorb.
static MERGEABLE: AtomicU64 = AtomicU64::new(0);
/// Consecutive draws with the same slot and same nonzero first (buffer) argument and no
/// intervening non-constant state change. Candidates only: `enter` carries no counts,
/// start offsets or instance counts, so this never proves a draw was avoidable.
static REPEAT_CANDIDATES: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static STATE_TOUCHED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// First argument of the draw currently inside `enter`/`leave` (0 = unavailable):
    /// the generated wrappers pass only it, and only when it is a pointer.
    static PENDING_DRAW_A0: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PREV_DRAW_SIG: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

/// Frames between profile writes: about 10 s at 60 fps, 60 s at 10 fps.
const WRITE_EVERY: u64 = 600;

pub fn now_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Fast atomic snapshot of key per-frame RHI counters: `(draws, resolves, queries, mergeable)`.
pub fn quick_rhi_counts() -> (u64, u64, u64, u64) {
    static SLOTS: OnceLock<(Vec<usize>, Option<usize>, Option<usize>)> = OnceLock::new();
    let (draw_slots, resolve_slot, query_slot) = SLOTS.get_or_init(|| {
        let mut draws = Vec::new();
        let mut res = None;
        let mut qry = None;
        for (i, s) in rhi::command_context::TABLE.iter().enumerate() {
            if s.name.starts_with("RHIDraw") {
                draws.push(i);
            } else if s.name == "RHICopyToResolveTarget" {
                res = Some(i);
            }
        }
        for (i, s) in rhi::dynamic_rhi::TABLE.iter().enumerate() {
            if s.name == "RHIGetRenderQueryResult" {
                qry = Some(i);
            }
        }
        (draws, res, qry)
    });
    let draws: u64 = draw_slots.iter().map(|&s| STATS.calls[1][s].load(Relaxed)).sum();
    let resolves = resolve_slot.map_or(0, |s| STATS.calls[1][s].load(Relaxed));
    let queries = query_slot.map_or(0, |s| STATS.calls[0][s].load(Relaxed));
    (draws, resolves, queries, MERGEABLE.load(Relaxed))
}

/// True once the command-context table copy is published. On normal D3D11 play the
/// tables are never swapped (`rhi_hooks_requested`), so every `STATS` counter stays
/// zero: callers must report counters as unavailable, not as measured zeros.
pub fn rhi_hooks_installed() -> bool {
    ORIGINAL[1].get().is_some()
}

/// Cumulative submitted-work counters for `diag::render_work` intervals. Only real
/// after [`rhi_hooks_installed`]; `draw_slots` is `(name, calls, ns)` in table order.
#[derive(Clone, Debug, Default)]
pub struct RenderWorkCumulative {
    pub at_ns: u64,
    pub frames: u64,
    pub hooks_installed: bool,
    pub draws: u64,
    pub dispatches: u64,
    pub resolves: u64,
    pub render_query_polls: u64,
    pub mergeable: u64,
    pub repeat_candidates: u64,
    pub rhi_calls: u64,
    pub rhi_ns: u64,
    pub draw_slots: Vec<(String, u64, u64)>,
}

pub fn render_work_cumulative() -> RenderWorkCumulative {
    let mut out = RenderWorkCumulative {
        at_ns: now_ns(),
        frames: FRAMES.load(Relaxed),
        hooks_installed: rhi_hooks_installed(),
        mergeable: MERGEABLE.load(Relaxed),
        repeat_candidates: REPEAT_CANDIDATES.load(Relaxed),
        ..Default::default()
    };
    for (t, table) in TABLES.iter().enumerate() {
        for s in table.iter() {
            let calls = STATS.calls[t][s.index].load(Relaxed);
            out.rhi_calls += calls;
            out.rhi_ns += STATS.nanos[t][s.index].load(Relaxed);
            if s.name == "RHIGetRenderQueryResult" {
                out.render_query_polls += calls;
            }
            if t == 1 && s.name.starts_with("RHIDraw") {
                out.draws += calls;
                out.draw_slots.push((s.name.to_string(), calls, STATS.nanos[t][s.index].load(Relaxed)));
            } else if t == 1 && s.name.starts_with("RHIDispatch") {
                out.dispatches += calls;
            } else if t == 1 && s.name == "RHICopyToResolveTarget" {
                out.resolves += calls;
            }
        }
    }
    out
}

/// Records timing for an RHI call overridden outside the generated wrappers (e.g. Vulkan
/// shader-bind remapping and auto-instanced draws) so `draws` and `rhi_ms` stay apples-to-apples.
#[inline]
pub fn record(table: usize, slot: usize, t0: u64) {
    let dt = now_ns().saturating_sub(t0);
    STATS.calls[table][slot].fetch_add(1, Relaxed);
    STATS.nanos[table][slot].fetch_add(dt, Relaxed);
}

fn engine_times() -> Option<&'static EngineTimes> {
    ENGINE_TIMES
        .get_or_init(|| {
            let s = crate::symbols()?;
            let at = |name: &str| s.rva(name).map(|r| crate::exe_base() + r as usize);
            Some(EngineTimes {
                cycles: [at("?GGameThreadTime@@3IA")?, at("?GRenderThreadTime@@3IA")?, at("?GGPUFrameTime@@3IA")?],
                seconds_per_cycle: at("?SecondsPerCycle@FGenericPlatformTime@@1NA")?,
            })
        })
        .as_ref()
}

fn record_frame_end(t1: u64, write_profile: bool) {
    let prev = LAST_FRAME_NS.swap(t1, Relaxed);
    let frame_us = if prev != 0 { (t1.saturating_sub(prev)) / 1_000 } else { 0 };
    let frame_ms = frame_us / 1_000;
    if prev != 0 {
        FRAME_MS[(frame_ms as usize).min(250)].fetch_add(1, Relaxed);
        let pos = FRAME_RING_POS.fetch_add(1, Relaxed);
        FRAME_RING[(pos as usize) & (FRAME_RING_LEN - 1)]
            .store(frame_us.min(u32::MAX as u64) as u32, Relaxed);
        if frame_us >= 33_000 {
            HITCHES_33MS.fetch_add(1, Relaxed);
            if frame_us >= 100_000 {
                HITCHES_100MS.fetch_add(1, Relaxed);
                if frame_us >= 500_000 {
                    FREEZES_500MS.fetch_add(1, Relaxed);
                }
            }
        }
    }
    let mut last_ns = [0u64; 3];
    if let Some(e) = engine_times() {
        let spc = unsafe { *(e.seconds_per_cycle as *const f64) };
        let ns = e.cycles.map(|a| (unsafe { *(a as *const u32) } as f64 * spc * 1e9) as u64);
        last_ns = ns;
        for (acc, v) in THREAD_NS.iter().zip(ns) {
            acc.fetch_add(v, Relaxed);
        }
        let slowest = (0..3).max_by_key(|&i| ns[i]).unwrap_or(0);
        BOUND_BY[slowest].fetch_add(1, Relaxed);
    }
    let n_frames = FRAMES.fetch_add(1, Relaxed) + 1;
    crate::diag::record_frame(
        frame_ms,
        last_ns[0] as f64 / 1e6,
        last_ns[1] as f64 / 1e6,
        last_ns[2] as f64 / 1e6,
        n_frames,
    );
    if write_profile && (n_frames - 1) % WRITE_EVERY == WRITE_EVERY - 1 {
        crate::diag::enqueue_profile_write();
    }
}

/// Normal D3D11 play leaves the RHI vtables untouched (zero per-draw overhead); drive the
/// per-frame counters and 10 s timeline heartbeats from `UGameEngine::Tick` instead.
pub fn on_engine_tick() {
    if ORIGINAL[1].get().is_some() {
        return;
    }
    record_frame_end(now_ns(), false);
}

pub fn install(d: Swapped, c: Swapped) {
    START.get_or_init(Instant::now);
    DUMP_SHADERS.get_or_init(|| crate::has_switch("-arkdumpshaders"));
    SHADER_SLOTS.get_or_init(|| {
        rhi::dynamic_rhi::TABLE
            .iter()
            .map(|s| s.name.starts_with("RHICreate") && s.name.contains("Shader") && s.signature.contains("TArray<unsigned char"))
            .collect()
    });
    END_FRAME_SLOT.get_or_init(|| rhi::command_context::slot::RHIEndFrame);
    DRAW_KIND.get_or_init(|| {
        rhi::command_context::TABLE
            .iter()
            .map(|s| {
                if s.name.starts_with("RHIDraw") {
                    1
                } else if s.name.starts_with("RHISetShaderUniformBuffer") || s.name.starts_with("RHISetShaderParameter") {
                    2
                } else {
                    0
                }
            })
            .collect()
    });
    let _ = engine_times();
    for (i, (sw, wrappers)) in [(d, &rhi::dynamic_rhi::wrap::all()[..]), (c, &rhi::command_context::wrap::all()[..])]
        .into_iter()
        .enumerate()
    {
        ORIGINAL[i].set(sw.original).ok();
        // A table may be shorter than the D3D11 one the wrappers come from (the null renderer's).
        sw.table.copy_from_slice(&wrappers[..sw.table.len()]);
    }
}

pub fn original(table: usize, slot: usize) -> usize {
    ORIGINAL[table].get().expect("hooks installed")[slot]
}

pub fn enter(table: usize, slot: usize, a0: *mut core::ffi::c_void) -> u64 {
    if table == 1 && crate::diag::render_work::enabled() && DRAW_KIND.get().is_some_and(|k| k[slot] == 1) {
        PENDING_DRAW_A0.set(a0 as usize);
    }
    if table == 1 && crate::vulkan::has_pending_batch() {
        crate::vulkan::flush_current_thread();
    }
    if table == 0 && DUMP_SHADERS.get().copied().unwrap_or(false) && SHADER_SLOTS.get().is_some_and(|s| s[slot]) && !a0.is_null() {
        save_shader(a0);
    }
    now_ns()
}

pub fn leave(table: usize, slot: usize, t0: u64) {
    let t1 = now_ns();
    STATS.calls[table][slot].fetch_add(1, Relaxed);
    STATS.nanos[table][slot].fetch_add(t1 - t0, Relaxed);
    if table == 1 {
        match DRAW_KIND.get().map_or(0, |k| k[slot]) {
            1 => {
                let was_touched = STATE_TOUCHED.replace(false);
                if !was_touched {
                    MERGEABLE.fetch_add(1, Relaxed);
                }
                if crate::diag::render_work::enabled() {
                    let a0 = PENDING_DRAW_A0.take();
                    let sig = if a0 != 0 { Some((slot, a0)) } else { None };
                    if crate::diag::render_work::is_repeat(PREV_DRAW_SIG.get(), (slot, a0), was_touched) {
                        REPEAT_CANDIDATES.fetch_add(1, Relaxed);
                    }
                    PREV_DRAW_SIG.set(sig);
                }
            }
            2 => {}
            _ => {
                STATE_TOUCHED.set(true);
                PREV_DRAW_SIG.set(None);
            }
        }
    }
    if table == 1 && END_FRAME_SLOT.get() == Some(&slot) {
        record_frame_end(t1, true);
    }
}

/// `TArray<uint8>`: data pointer, then element count.
fn save_shader(array: *mut core::ffi::c_void) {
    let (data, len) = unsafe { (*(array as *const *const u8), *((array as *const u8).add(8) as *const i32)) };
    if data.is_null() || len < 4 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len as usize) };
    let Some(start) = bytes.windows(4).position(|w| w == b"DXBC") else { return };
    // Only the container itself, so the name matches what the offline tools print.
    let Some(len) = dxbc::container_len(&bytes[start..]) else { return };
    let blob = &bytes[start..start + len];
    let hash = dxbc::hash(blob);
    let dir = crate::exe_dir().join("ark-render-shaders");
    let path = dir.join(format!("{hash:016x}.dxbc"));
    if !path.exists() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(path, blob);
    }
}

/// Every counter at one moment; the difference of two is one measured stretch.
pub struct Snapshot {
    at_ns: u64,
    frames: u64,
    ring_pos: u64,
    hist: Vec<u64>,
    thread_ns: [u64; 3],
    bound: [u64; 3],
    mergeable: u64,
    inst_batches: u64,
    inst_saved: u64,
    calls: [Vec<u64>; 2],
    nanos: [Vec<u64>; 2],
}

pub fn snapshot() -> Snapshot {
    let table = |a: &[AtomicU64; MAX_SLOTS]| a.iter().map(|v| v.load(Relaxed)).collect::<Vec<_>>();
    let (inst_batches, inst_saved) = crate::vulkan::instancing_stats();
    Snapshot {
        at_ns: now_ns(),
        frames: FRAMES.load(Relaxed),
        ring_pos: FRAME_RING_POS.load(Relaxed),
        hist: FRAME_MS.iter().map(|a| a.load(Relaxed)).collect(),
        thread_ns: THREAD_NS.each_ref().map(|a| a.load(Relaxed)),
        bound: BOUND_BY.each_ref().map(|a| a.load(Relaxed)),
        mergeable: MERGEABLE.load(Relaxed),
        inst_batches,
        inst_saved,
        calls: [table(&STATS.calls[0]), table(&STATS.calls[1])],
        nanos: [table(&STATS.nanos[0]), table(&STATS.nanos[1])],
    }
}

fn zero() -> Snapshot {
    Snapshot {
        at_ns: 0,
        frames: 0,
        ring_pos: 0,
        hist: vec![0; FRAME_MS.len()],
        thread_ns: [0; 3],
        bound: [0; 3],
        mergeable: 0,
        inst_batches: 0,
        inst_saved: 0,
        calls: [vec![0; MAX_SLOTS], vec![0; MAX_SLOTS]],
        nanos: [vec![0; MAX_SLOTS], vec![0; MAX_SLOTS]],
    }
}

/// Rendered frames between two snapshots (0 in the dedicated server, which never
/// creates a renderer).
pub fn frames_between(a: &Snapshot, b: &Snapshot) -> u64 {
    b.frames - a.frames
}

fn hist_percentile(hist: &[u64], p: f64) -> usize {
    let n: u64 = hist.iter().sum();
    if n == 0 {
        return 0;
    }
    let target = (n as f64 * p) as u64;
    let mut acc = 0;
    hist.iter()
        .position(|&c| {
            acc += c;
            acc > target
        })
        .unwrap_or(250)
}

/// What the renderer did between two snapshots: a readable report and `key=value`
/// fields for the benchmark's `result` line.
pub fn report(a: &Snapshot, b: &Snapshot) -> (String, Vec<(&'static str, String)>) {
    let frames = (b.frames - a.frames).max(1);
    let hist: Vec<u64> = b.hist.iter().zip(&a.hist).map(|(y, x)| y - x).collect();
    let pct = |p: f64| hist_percentile(&hist, p);
    let mut rows = vec![];
    let (mut rhi_ns, mut draws, mut queries, mut rhi_calls) = (0u64, 0u64, 0u64, 0u64);
    for (t, table) in TABLES.iter().enumerate() {
        for s in table.iter() {
            let ns = b.nanos[t][s.index] - a.nanos[t][s.index];
            let calls = b.calls[t][s.index] - a.calls[t][s.index];
            rhi_ns += ns;
            rhi_calls += calls;
            if t == 1 && s.name.starts_with("RHIDraw") {
                draws += calls;
            }
            if s.name == "RHIGetRenderQueryResult" {
                queries += calls;
            }
            rows.push((ns, calls, s.name));
        }
    }
    rows.sort_by(|x, y| y.0.cmp(&x.0));
    let wall_ms = (b.at_ns - a.at_ns) as f64 / 1e6;
    let fps_avg = if wall_ms > 0.0 { frames as f64 * 1000.0 / wall_ms } else { 0.0 };
    let ring = read_ring_slice(a.ring_pos, b.ring_pos);
    let gt25 = ring.iter().filter(|&&us| us > 25_000).count() as u64;
    let gt50 = ring.iter().filter(|&&us| us > 50_000).count() as u64;
    let gt100 = ring.iter().filter(|&&us| us > 100_000).count() as u64;
    let max_ms = ring.iter().copied().max().unwrap_or(0) as f64 / 1000.0;
    let pacing = compute_frame_pacing(&ring, 0, gt100, 0);
    let per_frame = |v: u64| v as f64 / frames as f64;
    let thread_ms: [f64; 3] = std::array::from_fn(|i| per_frame(b.thread_ns[i] - a.thread_ns[i]) / 1e6);
    let inst_batches = b.inst_batches - a.inst_batches;
    let inst_saved = b.inst_saved - a.inst_saved;
    let mut out = format!(
        "frames {frames}, over {:.0} s\nframe time: median {} ms, 95th {} ms, 99th {} ms, 99.9th {:.1} ms, max {:.1} ms (fps avg {fps_avg:.1}, median {:.0}, 1% low {:.1}; >25ms: {gt25}, >50ms: {gt50}, >100ms: {gt100})\n\
         renderer calls: {:.2} ms per frame of {:.2} ms per frame, {:.0} draws per frame\n\
         {:.0} draws per frame change only per-object constants since the draw before (what instancing could merge)\n\
         auto-instancing: {:.1} batches/frame, {:.1} draws saved/frame ({inst_batches} batches, {inst_saved} draws saved)\n",
        wall_ms / 1000.0,
        pct(0.5),
        pct(0.95),
        pct(0.99),
        pacing.p99_9_ms,
        max_ms,
        1000.0 / pct(0.5).max(1) as f64,
        pacing.one_pct_low_fps,
        per_frame(rhi_ns) / 1e6,
        wall_ms / frames as f64,
        per_frame(draws),
        per_frame(b.mergeable - a.mergeable),
        per_frame(inst_batches),
        per_frame(inst_saved),
    );
    if matches!(ENGINE_TIMES.get(), Some(Some(_))) {
        out += "\nengine's own split (what `stat unit` shows), average ms and share of frames it was the slowest:\n";
        for i in 0..3 {
            out += &format!("{}  {:.2} ms  {:.0}%\n", THREAD_NAMES[i], thread_ms[i], per_frame(b.bound[i] - a.bound[i]) * 100.0);
        }
    }
    out += "\nmethod  calls/frame  us/frame\n";
    for (ns, calls, name) in rows.iter().take(40) {
        out += &format!("{name}  {:.1}  {:.1}\n", per_frame(*calls), per_frame(*ns) / 1e3);
    }
    let fields = vec![
        ("renderer", crate::ue::renderer_name().to_string()),
        ("frames", frames.to_string()),
        ("fps_avg", format!("{fps_avg:.1}")),
        ("fps_median", format!("{:.1}", 1000.0 / pct(0.5).max(1) as f64)),
        ("fps_1pct_low", format!("{:.1}", pacing.one_pct_low_fps)),
        ("ms_p50", pct(0.5).to_string()),
        ("ms_p95", pct(0.95).to_string()),
        ("ms_p99", pct(0.99).to_string()),
        ("ms_p99_9", format!("{:.1}", pacing.p99_9_ms)),
        ("ms_max", format!("{max_ms:.1}")),
        ("gt25ms", gt25.to_string()),
        ("gt50ms", gt50.to_string()),
        ("gt100ms", gt100.to_string()),
        ("game_ms", format!("{:.2}", thread_ms[0])),
        ("render_ms", format!("{:.2}", thread_ms[1])),
        ("gpu_ms", format!("{:.2}", thread_ms[2])),
        ("draws", format!("{:.0}", per_frame(draws))),
        ("queries", format!("{:.0}", per_frame(queries))),
        ("rhi_calls", format!("{:.0}", per_frame(rhi_calls))),
        ("mergeable", format!("{:.0}", per_frame(b.mergeable - a.mergeable))),
        ("inst_batches", format!("{:.1}", per_frame(inst_batches))),
        ("draws_saved", format!("{:.0}", per_frame(inst_saved))),
        ("rhi_ms", format!("{:.2}", per_frame(rhi_ns) / 1e6)),
    ];
    (out, fields)
}

pub struct SessionRhiSummary {
    pub renderer: &'static str,
    pub frames: u64,
    pub ms_p50: usize,
    pub ms_p95: usize,
    pub ms_p99: usize,
    pub fps_median: f64,
    pub game_ms: f64,
    pub render_ms: f64,
    pub gpu_ms: f64,
    pub bound_pct: [f64; 3],
    pub draws_pf: f64,
    pub mergeable_pf: f64,
    pub queries_pf: f64,
    pub rhi_ms: f64,
    pub pacing: FramePacing,
    pub top_rhi: Vec<(String, f64, f64)>,
}

/// Full-session RHI summary (percentiles, thread split, draws, top 10 slowest RHI methods).
pub fn session_rhi_summary() -> SessionRhiSummary {
    let b = snapshot();
    let frames = b.frames.max(1);
    let pct = |p: f64| hist_percentile(&b.hist, p);
    let mut rows = vec![];
    let (mut rhi_ns, mut draws, mut queries) = (0u64, 0u64, 0u64);
    for (t, table) in TABLES.iter().enumerate() {
        for s in table.iter() {
            let ns = b.nanos[t][s.index];
            let calls = b.calls[t][s.index];
            rhi_ns += ns;
            if t == 1 && s.name.starts_with("RHIDraw") {
                draws += calls;
            }
            if s.name == "RHIGetRenderQueryResult" {
                queries += calls;
            }
            if ns > 0 {
                rows.push((ns, calls, s.name));
            }
        }
    }
    rows.sort_by(|x, y| y.0.cmp(&x.0));
    let pf = |v: u64| v as f64 / frames as f64;
    let p50 = pct(0.5);
    let ring_end = FRAME_RING_POS.load(Relaxed);
    let ring_samples = read_ring_slice(0, ring_end);
    let pacing = compute_frame_pacing(
        &ring_samples,
        HITCHES_33MS.load(Relaxed),
        HITCHES_100MS.load(Relaxed),
        FREEZES_500MS.load(Relaxed),
    );
    SessionRhiSummary {
        renderer: crate::ue::renderer_name(),
        frames: b.frames,
        ms_p50: p50,
        ms_p95: pct(0.95),
        ms_p99: pct(0.99),
        fps_median: if p50 > 0 { 1000.0 / p50 as f64 } else { 0.0 },
        game_ms: pf(b.thread_ns[0]) / 1e6,
        render_ms: pf(b.thread_ns[1]) / 1e6,
        gpu_ms: pf(b.thread_ns[2]) / 1e6,
        bound_pct: std::array::from_fn(|i| pf(b.bound[i]) * 100.0),
        draws_pf: pf(draws),
        mergeable_pf: pf(b.mergeable),
        queries_pf: pf(queries),
        rhi_ms: pf(rhi_ns) / 1e6,
        pacing,
        top_rhi: rows
            .into_iter()
            .take(10)
            .map(|(ns, calls, name)| (name.to_string(), pf(calls), pf(ns) / 1e3))
            .collect(),
    }
}

pub(crate) fn write_profile() {
    let _ = std::fs::write(crate::exe_dir().join("ark-render-profile.txt"), report(&zero(), &snapshot()).0);
}

/// Frame counters at the start of a stretch of play (`window`).
pub struct WindowBase {
    at_ns: u64,
    frames: u64,
    hist: [u64; 251],
    thread_ns: [u64; 3],
    bound: [u64; 3],
    ring_pos: u64,
    hitches_33ms: u64,
    hitches_100ms: u64,
    freezes_500ms: u64,
}

/// How the frames went since `base`: (seconds, frames, p50/p95/p99/max frame ms, average
/// game/render/GPU ms per frame, frames bound by each of the three, and Wave 1B pacing).
pub struct Window {
    pub secs: f64,
    pub frames: u64,
    pub pct: [u64; 4],
    pub thread_ms: [f64; 3],
    pub bound: [u64; 3],
    pub pacing: FramePacing,
}

fn window_base() -> WindowBase {
    WindowBase {
        at_ns: now_ns(),
        frames: FRAMES.load(Relaxed),
        hist: std::array::from_fn(|i| FRAME_MS[i].load(Relaxed)),
        thread_ns: THREAD_NS.each_ref().map(|a| a.load(Relaxed)),
        bound: BOUND_BY.each_ref().map(|a| a.load(Relaxed)),
        ring_pos: FRAME_RING_POS.load(Relaxed),
        hitches_33ms: HITCHES_33MS.load(Relaxed),
        hitches_100ms: HITCHES_100MS.load(Relaxed),
        freezes_500ms: FREEZES_500MS.load(Relaxed),
    }
}

/// The stretch since the last call (None the first time), from the same counters the
/// profile uses; reads atomics only, so any thread may call it.
pub fn window(prev: &mut Option<WindowBase>) -> Option<Window> {
    let now = window_base();
    let Some(p) = prev.replace(now) else { return None };
    let now = prev.as_ref().unwrap();
    let hist: [u64; 251] = std::array::from_fn(|i| now.hist[i] - p.hist[i]);
    let has_samples = hist.iter().any(|&c| c > 0);
    let max = hist.iter().rposition(|&c| c > 0).unwrap_or(0) as u64;
    let frames = now.frames - p.frames;
    let per = |i: usize| if frames == 0 { 0.0 } else { (now.thread_ns[i] - p.thread_ns[i]) as f64 / frames as f64 / 1e6 };
    let samples = read_ring_slice(p.ring_pos, now.ring_pos);
    let pacing = compute_frame_pacing(
        &samples,
        now.hitches_33ms.saturating_sub(p.hitches_33ms),
        now.hitches_100ms.saturating_sub(p.hitches_100ms),
        now.freezes_500ms.saturating_sub(p.freezes_500ms),
    );
    Some(Window {
        secs: (now.at_ns - p.at_ns) as f64 / 1e9,
        frames,
        pct: if !has_samples {
            [0; 4]
        } else {
            [hist_percentile(&hist, 0.5) as u64, hist_percentile(&hist, 0.95) as u64, hist_percentile(&hist, 0.99) as u64, max]
        },
        thread_ms: [per(0), per(1), per(2)],
        bound: std::array::from_fn(|i| now.bound[i] - p.bound[i]),
        pacing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_frame_pacing_calculates_1pct_01pct_lows_p999_and_stutters() {
        // 990 smooth 10 ms frames + 9 hitches at 50 ms + 1 freeze at 600 ms = 1000 frames.
        let mut samples = vec![10_000u32; 990];
        samples.extend(std::iter::repeat(50_000u32).take(9));
        samples.push(600_000u32);

        let p = compute_frame_pacing(&samples, 10, 1, 1);
        // Slowest 1% (10 frames) = 9*50ms + 1*600ms = 1050ms -> avg 105ms -> ~9.52 FPS
        assert!((p.one_pct_low_fps - (1000.0 / 105.0)).abs() < 0.05, "1% low: {}", p.one_pct_low_fps);
        // Slowest 0.1% (1 frame) = 600ms -> ~1.67 FPS
        assert!((p.point_one_pct_low_fps - (1000.0 / 600.0)).abs() < 0.05, "0.1% low: {}", p.point_one_pct_low_fps);
        assert!((p.p99_9_ms - 600.0).abs() < 0.1, "p99.9: {}", p.p99_9_ms);
        // Stutter (> 2x median 10ms = >20ms): all 10 slow frames.
        assert_eq!(p.stutter_frames, 10);
        assert_eq!(p.hitches_33ms, 10);
        assert_eq!(p.hitches_100ms, 1);
        assert_eq!(p.freezes_500ms, 1);

        // Empty slice returns clean zeros without NaN/div-by-zero.
        let empty = compute_frame_pacing(&[], 0, 0, 0);
        assert_eq!(empty.one_pct_low_fps, 0.0);
        assert_eq!(empty.point_one_pct_low_fps, 0.0);
        assert_eq!(empty.stutter_frames, 0);
    }
}
