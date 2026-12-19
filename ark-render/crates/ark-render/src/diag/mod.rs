//! Structured JSONL event bus, hitch/heartbeat worker, live PDB profiler, and F1 console hotkey.
mod crash;
mod failures;
pub mod liveprofile;
pub mod loadprofile;
pub mod report;
pub mod telemetry;

pub use loadprofile::LoadProfileScope;

pub use crate::ue::win::json_escape;
pub use failures::take_last_failure;

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::sampler::Counts;
use crate::ue::{FString, ark_has_focus, function_name, is_key_down, redact_secrets};

static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static BOOT: OnceLock<Instant> = OnceLock::new();
static DIAG_LOCK: Mutex<()> = Mutex::new(());
static LAST_HITCH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SNAPSHOT_MS: AtomicU64 = AtomicU64::new(0);
static HITCH_COUNT: AtomicU64 = AtomicU64::new(0);


#[derive(Clone, Default)]
struct GameContext {
    map: String,
    mode: String,
    loading: bool,
    in_body: bool,
}

static GAME_CTX: Mutex<GameContext> = Mutex::new(GameContext {
    map: String::new(),
    mode: String::new(),
    loading: false,
    in_body: false,
});

static PREV_RHI: Mutex<(u64, u64, u64, u64, u64)> = Mutex::new((0, 0, 0, 0, 0));
static IN_WORLD: AtomicBool = AtomicBool::new(false);
static IS_LOADING: AtomicBool = AtomicBool::new(false);
static WORLD_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Clean unpaused duration (seconds) before publishing a `WORLD_CLOCK_OR_SAVE_DRIFT` rate sample.
/// Longer than `invariants::WORLD_CLOCK_MIN_WINDOW_SECS` (2.0 s) so sub-millisecond frame-edge
/// jitter stays well below the ±0.005 conservation tolerance.
const CLOCK_PUBLISH_WINDOW_SECS: f64 = 3.0;
/// Single-frame duration above which UE4 `MaxDeltaTime` clamping or OS stalls may occur; reset
/// the window cleanly instead of emitting a false positive.
const CLOCK_MAX_CLEAN_FRAME_SECS: f64 = 0.15;

/// Lock-free Game Thread world-clock conservation tracker (`UWorld::TimeSeconds` vs monotonic
/// wall clock), feeding Layer-2 `WORLD_CLOCK_OR_SAVE_DRIFT`.
#[derive(Debug, Default)]
pub struct WorldClockTracker {
    world_ptr: usize,
    prev_game_s: f64,
    prev_real_s: f64,
    prev_wall_s: f64,
    has_prev: bool,
    accum_game_s: f64,
    accum_wall_s: f64,
    last_paused: Option<bool>,
}

impl WorldClockTracker {
    pub fn reset(&mut self) {
        self.has_prev = false;
        self.accum_game_s = 0.0;
        self.accum_wall_s = 0.0;
    }

    /// Feeds one `UGameEngine::Tick` observation and returns a `WorldClockSaveProbe` when either
    /// pause/loading state flips or a clean `>= 3.0 s` unpaused window completes.
    pub fn sample(
        &mut self,
        world_ptr: usize,
        game_s: f64,
        real_s: f64,
        wall_s: f64,
        in_world: bool,
        loading: bool,
        idle: bool,
    ) -> Option<crate::invariants::WorldClockSaveProbe> {
        if !in_world
            || loading
            || idle
            || world_ptr == 0
            || !game_s.is_finite()
            || !real_s.is_finite()
            || !wall_s.is_finite()
        {
            self.reset();
            if self.last_paused != Some(true) {
                self.last_paused = Some(true);
                return Some(crate::invariants::WorldClockSaveProbe {
                    active: in_world,
                    paused_or_loading: true,
                    clock_rate: 1.0,
                    ..Default::default()
                });
            }
            return None;
        }

        if !self.has_prev
            || self.world_ptr != world_ptr
            || game_s < self.prev_game_s
            || real_s < self.prev_real_s
            || wall_s <= self.prev_wall_s
        {
            self.world_ptr = world_ptr;
            self.prev_game_s = game_s;
            self.prev_real_s = real_s;
            self.prev_wall_s = wall_s;
            self.has_prev = true;
            self.accum_game_s = 0.0;
            self.accum_wall_s = 0.0;
            return None;
        }

        let d_game = game_s - self.prev_game_s;
        let d_real = real_s - self.prev_real_s;
        let d_wall = wall_s - self.prev_wall_s;
        self.prev_game_s = game_s;
        self.prev_real_s = real_s;
        self.prev_wall_s = wall_s;

        // Single-player Esc pause: RealTimeSeconds advances while TimeSeconds freezes.
        if d_game <= 1e-6 && d_real > 1e-6 {
            self.accum_game_s = 0.0;
            self.accum_wall_s = 0.0;
            if self.last_paused != Some(true) {
                self.last_paused = Some(true);
                return Some(crate::invariants::WorldClockSaveProbe {
                    active: true,
                    paused_or_loading: true,
                    clock_rate: 1.0,
                    ..Default::default()
                });
            }
            return None;
        }

        // Drop windows straddling >150 ms frame hitches / alt-tab / MaxDeltaTime clamps.
        if d_wall > CLOCK_MAX_CLEAN_FRAME_SECS
            || d_real > CLOCK_MAX_CLEAN_FRAME_SECS
            || d_game > CLOCK_MAX_CLEAN_FRAME_SECS
        {
            self.accum_game_s = 0.0;
            self.accum_wall_s = 0.0;
            return None;
        }

        self.accum_game_s += d_game;
        self.accum_wall_s += d_wall;
        self.last_paused = Some(false);

        if self.accum_wall_s >= CLOCK_PUBLISH_WINDOW_SECS {
            let probe = crate::invariants::WorldClockSaveProbe {
                active: true,
                paused_or_loading: false,
                sample_window_secs: self.accum_wall_s,
                clock_rate: self.accum_game_s / self.accum_wall_s,
                ..Default::default()
            };
            self.accum_game_s = 0.0;
            self.accum_wall_s = 0.0;
            return Some(probe);
        }
        None
    }
}

thread_local! {
    static WORLD_CLOCK: RefCell<WorldClockTracker> = RefCell::new(WorldClockTracker::default());
}

/// Lock-free `(in_world, world_frames)` state for Layer-2 conservation trap preconditions.
#[inline]
pub fn world_frame_state() -> (bool, u64) {
    (IN_WORLD.load(Relaxed), WORLD_FRAMES.load(Relaxed))
}

/// Feeds `UWorld::TimeSeconds` and `UWorld::RealTimeSeconds` against monotonic wall time on the
/// Game Thread to publish `WORLD_CLOCK_OR_SAVE_DRIFT` probes at ~3 s cadence (0 locks/frame).
pub fn record_world_clock(world_ptr: usize, game_s: f64, real_s: f64, wall_now: Instant, idle: bool) {
    let boot = *BOOT.get_or_init(Instant::now);
    let wall_s = wall_now.saturating_duration_since(boot).as_secs_f64();
    let in_world = IN_WORLD.load(Relaxed);
    let loading = IS_LOADING.load(Relaxed);
    let probe = WORLD_CLOCK.with(|c| {
        c.borrow_mut().sample(world_ptr, game_s, real_s, wall_s, in_world, loading, idle)
    });
    if let Some(p) = probe {
        crate::invariants::publish_clock_save(p);
    }
}

pub fn update_context(map: &str, mode: &str, loading: bool, in_body: bool) {
    crate::timeline::on_loading(map, loading);
    let in_world = !loading && in_body && !map.is_empty() && !map.eq_ignore_ascii_case("MainMenu");
    IS_LOADING.store(loading, Relaxed);
    let was_in_world = IN_WORLD.swap(in_world, Relaxed);
    let map_changed = GAME_CTX
        .try_lock()
        .map(|mut g| {
            let changed = !g.map.eq_ignore_ascii_case(map);
            g.map.clear();
            g.map.push_str(map);
            g.mode.clear();
            g.mode.push_str(mode);
            g.loading = loading;
            g.in_body = in_body;
            changed
        })
        .unwrap_or(false);
    if !in_world || !was_in_world || map_changed {
        WORLD_FRAMES.store(0, Relaxed);
        crate::invariants::add_asset_fallbacks(in_world, 0, 0, 0, 0, 0);
    }
}

/// Byte-precise process memory snapshot for the heartbeat/hitch events, so client RAM
/// claims are measured per scene (`map`/`mode`/`loading`/`in_body` ride in the same
/// JSON) instead of modelled. `ram_mb` keeps its legacy meaning (working set in whole
/// MiB) for existing consumers; the `*_bytes` fields lose nothing to truncation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub private_bytes: u64,
    pub pagefile_bytes: u64,
    pub peak_pagefile_bytes: u64,
}

impl ProcessMemory {
    /// Legacy whole-MiB working set (`ram_mb` in the heartbeat/hitch JSON and report).
    pub fn working_set_mb(&self) -> u64 {
        self.working_set_bytes / (1024 * 1024)
    }

    fn from_counters(m: &windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX) -> Self {
        Self {
            working_set_bytes: m.WorkingSetSize as u64,
            peak_working_set_bytes: m.PeakWorkingSetSize as u64,
            private_bytes: m.PrivateUsage as u64,
            pagefile_bytes: m.PagefileUsage as u64,
            peak_pagefile_bytes: m.PeakPagefileUsage as u64,
        }
    }

    /// Extra heartbeat fields (always emitted, zeros when the sample failed).
    fn json_fields(&self, sampled: bool) -> String {
        format!(
            ",\"ram_sampled\":{sampled},\"ram_ws_bytes\":{},\"ram_peak_ws_bytes\":{},\"ram_private_bytes\":{},\"ram_pagefile_bytes\":{},\"ram_peak_pagefile_bytes\":{}",
            self.working_set_bytes,
            self.peak_working_set_bytes,
            self.private_bytes,
            self.pagefile_bytes,
            self.peak_pagefile_bytes,
        )
    }
}

/// Samples the current process (the game, in production; the test runner under
/// `cargo test`) via PSAPI. `None` when the API fails — never a fabricated zero
/// presented as a measurement (callers emit `ram_sampled:false` instead).
pub fn current_process_memory() -> Option<ProcessMemory> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut m: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut m as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            m.cb,
        )
    };
    (ok != 0).then(|| ProcessMemory::from_counters(&m))
}

fn process_ram_mb() -> u64 {
    current_process_memory().map_or(0, |m| m.working_set_mb())
}

struct FrameContext {
    bottleneck: &'static str,
    map: String,
    loading: bool,
    in_body: bool,
    ram_mb: u64,
    rhi: (u64, u64, u64, u64),
    json: String,
}

fn capture_context_and_rhi(total_frames: u64, frame_ms: u64, gt_ms: f64, rt_ms: f64, gpu_ms: f64) -> FrameContext {
    let bottleneck = if frame_ms >= 100 && (frame_ms as f64) > gt_ms.max(rt_ms).max(gpu_ms) * 2.0 {
        "stalled_io_or_wait"
    } else if gpu_ms >= gt_ms && gpu_ms >= rt_ms {
        "gpu"
    } else if gt_ms >= rt_ms {
        "game_thread"
    } else {
        "render_thread"
    };
    let (map, mode, loading, in_body) = GAME_CTX
        .try_lock()
        .map(|g| (g.map.clone(), g.mode.clone(), g.loading, g.in_body))
        .unwrap_or_default();
    let (d, r, q, m) = crate::hooks::quick_rhi_counts();
    let (dpf, rpf, qpf, mpf) = PREV_RHI
        .try_lock()
        .map(|mut prev| {
            let df = total_frames.saturating_sub(prev.0).max(1);
            let res = (
                d.saturating_sub(prev.1) / df,
                r.saturating_sub(prev.2) / df,
                q.saturating_sub(prev.3) / df,
                m.saturating_sub(prev.4) / df,
            );
            *prev = (total_frames, d, r, q, m);
            res
        })
        .unwrap_or((0, 0, 0, 0));
    let mem_sample = current_process_memory();
    let (mem, ram_sampled) = match mem_sample {
        Some(m) => (m, true),
        None => (ProcessMemory::default(), false),
    };
    let ram_mb = mem.working_set_mb();
    let json = format!(
        ",\"bottleneck\":\"{bottleneck}\",\"map\":\"{}\",\"mode\":\"{}\",\"loading\":{loading},\"in_body\":{in_body},\"ram_mb\":{ram_mb}{},\"draws_pf\":{dpf},\"resolves_pf\":{rpf},\"queries_pf\":{qpf},\"mergeable_pf\":{mpf}",
        json_escape(&map),
        json_escape(&mode),
        mem.json_fields(ram_sampled),
    );
    FrameContext {
        bottleneck,
        map,
        loading,
        in_body,
        ram_mb,
        rhi: (dpf, rpf, qpf, mpf),
        json,
    }
}

type StartTypingFn = unsafe extern "system" fn(*mut c_void, *const FString);
static CONSOLE_START_TYPING: OnceLock<Option<StartTypingFn>> = OnceLock::new();
static F1_WAS_DOWN: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn elapsed_ms() -> u64 {
    if let Some(ms) = crate::host::elapsed_ms() {
        return ms;
    }
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn seen(kind: &str) -> bool {
    SEEN.lock().map(|s| s.iter().any(|k| k == kind)).unwrap_or(false)
}

pub fn event(kind: &str, msg: &str, extra_json_fields: &str) {
    if let Ok(mut s) = SEEN.lock() {
        if !s.iter().any(|k| k == kind) {
            s.push(kind.to_string());
        }
    }
    let ms = elapsed_ms();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let line = if extra_json_fields.is_empty() {
        format!(
            "{{\"t_ms\":{ms},\"ts\":{ts},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\"}}\n",
            json_escape(kind),
            json_escape(msg)
        )
    } else {
        format!(
            "{{\"t_ms\":{ms},\"ts\":{ts},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\",{extra_json_fields}}}\n",
            json_escape(kind),
            json_escape(msg)
        )
    };
    let name = if crate::exe() == Some(crate::Exe::Server) {
        "ark-render-server-diag.jsonl"
    } else {
        "ark-render-diag.jsonl"
    };
    if let Ok(_g) = DIAG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(crate::exe_dir().join(name))
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Time the profiler has held the sampled threads suspended so far.
fn sampler_cost_ns() -> u64 {
    loadprofile::sampler_cost_ns()
}

/// Called from `UGameEngine::Tick` on the game thread: starts the profiler when wanted
/// (see `loadprofile::maybe_start_from_tick`) and handles the `F1` console hotkey.
pub fn on_game_tick(engine: *mut c_void) {
    if IN_WORLD.load(Relaxed) {
        let frames = WORLD_FRAMES.fetch_add(1, Relaxed) + 1;
        if frames == crate::invariants::WORLD_MIN_FRAMES || frames % 60 == 0 {
            crate::invariants::add_asset_fallbacks(true, frames, 0, 0, 0, 0);
        }
    }
    if crate::in_shootergame() {
        crate::graphics::on_game_tick();
        crate::report::upload_pending();
    }
    loadprofile::maybe_start_from_tick();
    liveprofile::tick();

    // F1 (VK_F1 = 0x70) opens UConsole::StartTyping directly even when Slate menus swallow Tab.
    if crate::in_shootergame() && !engine.is_null() {
        let down = is_key_down(0x70) && ark_has_focus();
        let was_down = F1_WAS_DOWN.swap(down, Relaxed);
        if down && !was_down {
            open_console(engine);
        }
    }
}

fn open_console(engine: *mut c_void) {
    let start_typing = *CONSOLE_START_TYPING.get_or_init(|| {
        let s = crate::symbols()?;
        let base = crate::exe_base();
        let addr = base + s.rva("?StartTyping@UConsole@@UEAAXAEBVFString@@@Z")? as usize;
        Some(unsafe { std::mem::transmute::<usize, StartTypingFn>(addr) })
    });
    let (gv_off, vc_off) = (crate::game::field::UEngine_GameViewport, crate::game::field::UGameViewportClient_ViewportConsole);
    let Some(start_fn) = start_typing else {
        return;
    };
    let vp = unsafe { *((engine as *const u8).add(gv_off) as *const *mut u8) };
    if vp.is_null() {
        return;
    }
    let console = unsafe { *(vp.add(vc_off) as *const *mut c_void) };
    if console.is_null() {
        return;
    }
    // `UConsole::StartTyping(const FString&)`: by reference, so nothing is freed.
    let arg = FString::empty();
    unsafe { start_fn(console, &arg) };
    crate::log("diag: opened console via F1 hotkey");
}

const LONG_HITCH_THRESHOLD_MS: u64 = 2_000;

pub(crate) fn top_k_names(c: &Counts, k: usize) -> Vec<String> {
    if c.samples == 0 {
        return Vec::new();
    }
    let mut rows: Vec<(u32, u64)> = c.exclusive.iter().map(|(&r, &n)| (r, n)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.into_iter()
        .take(k)
        .map(|(rva, n)| {
            let pct = (n as f64 * 100.0) / c.samples as f64;
            format!("{} ({pct:.0}%)", function_name(rva))
        })
        .collect()
}

pub(crate) fn top_k_inclusive_names(c: &Counts, k: usize) -> Vec<String> {
    if c.samples == 0 {
        return Vec::new();
    }
    let mut rows: Vec<(u32, u64)> = c.inclusive.iter().map(|(&r, &n)| (r, n)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.into_iter()
        .take(k)
        .map(|(rva, n)| {
            let pct = (n as f64 * 100.0) / c.samples as f64;
            format!("{} ({pct:.0}%)", function_name(rva))
        })
        .collect()
}

/// Walks `Counts::calls` from the hottest top-level callers down through their dominant
/// callees so each entry reads `OuterMenu > MiddleFunc > HotLeaf (48%)`.
pub(crate) fn top_chains(c: &Counts, k: usize) -> Vec<String> {
    if c.samples == 0 {
        return Vec::new();
    }
    let mut called = std::collections::HashSet::new();
    let mut children: std::collections::HashMap<u32, Vec<(u32, u64)>> = Default::default();
    for (&(caller, callee), &n) in &c.calls {
        called.insert(callee);
        children.entry(caller).or_default().push((callee, n));
    }
    for v in children.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1));
    }
    // Prefer callers that hold real inclusive time; walk down dominant callees up to 32 deep
    // so chains reach the true leaf past `FEngineLoop::Tick`.
    let mut roots: Vec<(u32, u64)> = c
        .inclusive
        .iter()
        .filter(|(f, n)| !called.contains(f) && **n * 20 >= c.samples)
        .map(|(&f, &n)| (f, n))
        .collect();
    if roots.is_empty() {
        roots = c.exclusive.iter().map(|(&f, &n)| (f, n)).collect();
    }
    roots.sort_by(|a, b| b.1.cmp(&a.1));

    let mut out = Vec::new();
    for (root, n) in roots.into_iter().take(k) {
        let mut path = vec![root];
        let mut cur = root;
        for _ in 0..32 {
            let Some(&(next, cn)) = children
                .get(&cur)
                .and_then(|v| v.iter().find(|(id, _)| !path.contains(id)))
            else {
                break;
            };
            if cn * 3 < n {
                break;
            }
            path.push(next);
            cur = next;
        }
        // Keep the most specific 3 frames in the chain so the line stays crisp and actionable.
        let start = path.len().saturating_sub(3);
        let chain: Vec<String> = path[start..].iter().map(|&r| function_name(r)).collect();
        let pct = (n as f64 * 100.0) / c.samples as f64;
        out.push(format!("{} ({pct:.0}%)", chain.join(" > ")));
    }
    out
}

fn take_sampler_diff() -> (Counts, Counts) {
    loadprofile::take_sampler_diff()
}

pub(crate) fn flush_final_sample() {
    let (gt_diff, rt_diff) = take_sampler_diff();
    if gt_diff.samples == 0 && rt_diff.samples == 0 {
        return;
    }
    let (map, loading, in_body) = GAME_CTX
        .try_lock()
        .map(|g| (g.map.clone(), g.loading, g.in_body))
        .unwrap_or_default();
    crate::report::record_heartbeat(&map, loading, in_body, 0, 0.0, 0.0, 0.0, "unknown", process_ram_mb(), (0, 0, 0, 0), &gt_diff, &rt_diff);
}

fn format_hotspots(
    gt_diff: &Counts,
    rt_diff: &Counts,
    include_names: bool,
    frame_ms: u64,
) -> (String, String, String) {
    if !include_names {
        return (String::new(), String::new(), String::new());
    }
    let deep = frame_ms >= LONG_HITCH_THRESHOLD_MS;
    let gt_top = top_k_names(gt_diff, if deep { 20 } else { 5 });
    let gt_incl = if deep { top_k_inclusive_names(gt_diff, 15) } else { Vec::new() };
    let rt_top = top_k_names(rt_diff, if deep { 10 } else { 5 });
    let gt_chains = top_chains(gt_diff, if deep { 8 } else { 3 });
    let rt_chains = top_chains(rt_diff, 3);
    if gt_top.is_empty() && rt_top.is_empty() && gt_incl.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let fmt_arr = |v: &[String]| -> String {
        let items: Vec<String> = v.iter().map(|s| format!("\"{}\"", json_escape(s))).collect();
        format!("[{}]", items.join(","))
    };
    let incl_json = if gt_incl.is_empty() {
        String::new()
    } else {
        format!(",\"top_gt_incl\":{}", fmt_arr(&gt_incl))
    };
    let json = format!(
        ",\"top_gt\":{}{incl_json},\"top_rt\":{},\"gt_chains\":{},\"rt_chains\":{}",
        fmt_arr(&gt_top),
        fmt_arr(&rt_top),
        fmt_arr(&gt_chains),
        fmt_arr(&rt_chains),
    );
    let leaf_limit = if deep { 6 } else { 3 };
    let leaves = if gt_top.is_empty() {
        String::new()
    } else {
        format!(" | GT leaves: {}", gt_top.iter().take(leaf_limit).cloned().collect::<Vec<_>>().join(", "))
    };
    let incl_txt = if gt_incl.is_empty() {
        String::new()
    } else {
        format!(" | GT incl: {}", gt_incl.iter().take(5).cloned().collect::<Vec<_>>().join(", "))
    };
    let summary = format!(" | GT: {}{leaves}{incl_txt} | RT: {}", gt_chains.join("; "), rt_chains.join("; "));
    let primary_chain = gt_chains
        .first()
        .or_else(|| rt_chains.first())
        .or_else(|| gt_top.first())
        .or_else(|| rt_top.first())
        .cloned()
        .unwrap_or_default();
    (json, summary, primary_chain)
}

enum BgTask {
    Hitch {
        now: u64,
        hitch_num: u64,
        frame_ms: u64,
        gt_ms: f64,
        rt_ms: f64,
        gpu_ms: f64,
        total_frames: u64,
    },
    Heartbeat {
        hitches: u64,
        frame_ms: u64,
        gt_ms: f64,
        rt_ms: f64,
        gpu_ms: f64,
        total_frames: u64,
    },
    WriteProfile,
}

/// Bounded channel feeding a single background logger thread so `RHIEndFrame` on the RHI
/// thread never blocks on disk I/O, PDB symbol sorting/demangling, or sampler locks.
/// Spawned lazily on first telemetry/profile task (never inside `DllMain`).
static BG_TX: OnceLock<std::sync::mpsc::SyncSender<BgTask>> = OnceLock::new();

fn bg_sender() -> &'static std::sync::mpsc::SyncSender<BgTask> {
    BG_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<BgTask>(64);
        let _ = std::thread::Builder::new().name("ark-render-diag".into()).spawn(move || {
            for task in rx {
                if crate::host::is_deactivated() {
                    break;
                }
                handle_bg_task(task);
            }
        });
        tx
    })
}

fn handle_bg_task(task: BgTask) {
    match task {
        BgTask::Hitch { now, hitch_num, frame_ms, gt_ms, rt_ms, gpu_ms, total_frames } => {
            let ctx = capture_context_and_rhi(total_frames, frame_ms, gt_ms, rt_ms, gpu_ms);
            let (gt_diff, rt_diff) = take_sampler_diff();
            let (hot_json, hot_txt, primary_chain) = format_hotspots(&gt_diff, &rt_diff, true, frame_ms);
            crate::report::record_hitch(
                now,
                frame_ms,
                gt_ms,
                rt_ms,
                gpu_ms,
                &ctx.map,
                ctx.loading,
                ctx.in_body,
                ctx.bottleneck,
                &primary_chain,
                &gt_diff,
                &rt_diff,
            );
            let lf_json = if frame_ms >= LONG_HITCH_THRESHOLD_MS {
                let lf = crate::loadfix::file_index_stats();
                format!(
                    ",\"assets_opened\":{},\"unique_assets\":{},\"mem_cache_hits\":{},\"mem_cache_misses\":{},\"mem_cache_sync_reads\":{},\"mem_cache_mb\":{:.1},\"bytes_read_mb\":{:.1},\"finish_inc\":{},\"finish_full\":{}",
                    lf.assets_opened,
                    lf.unique_assets_opened,
                    lf.mem_cache_hits,
                    lf.mem_cache_misses,
                    lf.mem_cache_sync_reads,
                    lf.mem_cache_bytes as f64 / (1024.0 * 1024.0),
                    lf.total_bytes_read as f64 / (1024.0 * 1024.0),
                    lf.finish_incremental_sweeps,
                    lf.finish_full_sweeps,
                )
            } else {
                String::new()
            };
            let extra = format!(
                "\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"frames\":{total_frames},\"hitch_num\":{hitch_num}{}{lf_json}{hot_json}",
                ctx.json,
            );
            event(
                "hitch",
                &format!("frame hitch {frame_ms}ms (GT {gt_ms:.1}ms, RT {rt_ms:.1}ms, GPU {gpu_ms:.1}ms)"),
                &extra,
            );
            crate::log(&format!(
                "diag: HITCH #{hitch_num} {frame_ms}ms (GT {gt_ms:.1}ms, RT {rt_ms:.1}ms, GPU {gpu_ms:.1}ms){hot_txt}"
            ));
        }
        BgTask::Heartbeat { hitches, frame_ms, gt_ms, rt_ms, gpu_ms, total_frames } => {
            let ctx = capture_context_and_rhi(total_frames, frame_ms, gt_ms, rt_ms, gpu_ms);
            let (gt_diff, rt_diff) = take_sampler_diff();
            let (hot_json, hot_txt, _) = format_hotspots(&gt_diff, &rt_diff, gt_ms >= 5.0 || rt_ms >= 5.0, 0);
            crate::report::record_heartbeat(
                &ctx.map,
                ctx.loading,
                ctx.in_body,
                frame_ms,
                gt_ms,
                rt_ms,
                gpu_ms,
                ctx.bottleneck,
                ctx.ram_mb,
                ctx.rhi,
                &gt_diff,
                &rt_diff,
            );
            let extra = format!(
                "\"frames\":{total_frames},\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"hitches\":{hitches}{}{hot_json}",
                ctx.json,
            );
            event("heartbeat", "10s frame & thread telemetry", &extra);
            let phase = crate::report::Phase::from_flags(ctx.loading, ctx.in_body).name();
            crate::timeline::heartbeat(&ctx.map, phase, ctx.ram_mb, hitches, &gt_diff, &rt_diff, sampler_cost_ns());
            if !hot_txt.is_empty() {
                crate::log(&format!("diag: spike GT {gt_ms:.1}ms RT {rt_ms:.1}ms{hot_txt}"));
            }
        }
        BgTask::WriteProfile => {
            crate::hooks::write_profile();
        }
    }
}

/// Queues a periodic `ark-render-profile.txt` write on the background thread (non-blocking).
pub(crate) fn enqueue_profile_write() {
    let _ = bg_sender().try_send(BgTask::WriteProfile);
}

/// Queues a `hitch` event for >100 ms frames (after the first 15 s of boot) and a 10 s heartbeat
/// onto the background logger thread without touching disk or symbols on the RHI thread.
pub fn record_frame(frame_ms: u64, gt_ms: f64, rt_ms: f64, gpu_ms: f64, total_frames: u64) {
    if crate::host::is_deactivated() {
        return;
    }
    liveprofile::on_frame(frame_ms);
    let now = elapsed_ms();
    if now > 15_000 && frame_ms >= 100 {
        let prev = LAST_HITCH_MS.load(Relaxed);
        if now.saturating_sub(prev) >= 500
            && LAST_HITCH_MS.compare_exchange(prev, now, Relaxed, Relaxed).is_ok()
        {
            let hitch_num = HITCH_COUNT.fetch_add(1, Relaxed) + 1;
            let _ = bg_sender().try_send(BgTask::Hitch {
                now,
                hitch_num,
                frame_ms,
                gt_ms,
                rt_ms,
                gpu_ms,
                total_frames,
            });
        }
    }
    let prev_snap = LAST_SNAPSHOT_MS.load(Relaxed);
    if now.saturating_sub(prev_snap) >= 10_000
        && LAST_SNAPSHOT_MS.compare_exchange(prev_snap, now, Relaxed, Relaxed).is_ok()
    {
        let hitches = HITCH_COUNT.load(Relaxed);
        let _ = bg_sender().try_send(BgTask::Heartbeat {
            hitches,
            frame_ms,
            gt_ms,
            rt_ms,
            gpu_ms,
            total_frames,
        });
    }
}


pub fn on_deactivate() {
    crash::remove();
    IN_WORLD.store(false, Relaxed);
    IS_LOADING.store(false, Relaxed);
    WORLD_FRAMES.store(0, Relaxed);
    let _ = WORLD_CLOCK.try_with(|c| c.borrow_mut().reset());
    loadprofile::on_deactivate();
}

pub fn install() {
    BOOT.get_or_init(Instant::now);
    crash::install();
    let redacted_cmd = redact_secrets(&crate::command_line());
    let ver = crate::host::payload_version();
    let hotswap = crate::host::is_hotswap();
    // `exe_base` rebases UE4 `.crashstack` addresses to RVAs (installer `game_watch::crash`).
    event(
        if hotswap { "payload_boot" } else { "boot" },
        &format!("ark_payload v{ver} ({}) attached", crate::PAYLOAD_TAG),
        &format!(
            "\"exe\":\"{:?}\",\"exe_base\":{},\"payload_version\":{ver},\"payload_tag\":\"{}\",\"hotswap\":{hotswap},\"cmd\":\"{}\"",
            crate::exe(),
            crate::exe_base(),
            json_escape(crate::PAYLOAD_TAG),
            json_escape(&redacted_cmd)
        ),
    );
    if crate::exe().is_some() {
        if let Some(s) = crate::symbols() {
            let base = crate::exe_base();
            let at = |name: &str| s.addr_of(base, name);
            let mut hooked = 0;
            if let Some(f) = at("?HandleNetworkFailure@UShooterEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z")
                .or_else(|| at("?HandleNetworkFailure@UEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z"))
            {
                if crate::ue::patch_engine_vtables(&at, f, failures::diag_net_failure as failures::NetFailFn as usize, &failures::ORIG_NET_FAIL) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?HandleTravelFailure@UEngine@@UEAAXPEAVUWorld@@W4Type@ETravelFailure@@AEBVFString@@@Z") {
                if crate::ue::patch_engine_vtables(&at, f, failures::diag_travel_failure as failures::TravelFailFn as usize, &failures::ORIG_TRAVEL_FAIL) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?PreExit@UGameEngine@@UEAAXXZ").or_else(|| at("?PreExit@UEngine@@UEAAXXZ")) {
                if crate::ue::patch_engine_vtables(&at, f, failures::diag_pre_exit as failures::PreExitFn as usize, &failures::ORIG_PRE_EXIT) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at(failures::SYM_NET_CLOSE) {
                if unsafe {
                    crate::host::hook_detour(
                        f,
                        &failures::NET_CLOSE_PROLOGUE,
                        game_toolkit::call::fn_addr(failures::diag_net_close as failures::NetCloseFn),
                        failures::ORIG_NET_CLOSE.slot(),
                    )
                }.is_ok() {
                    crate::log("diag: UNetConnection::Close caller-stack hook active");
                }
            }
            if let Some(f) = at(failures::SYM_RECV_BUNCH_WRAPPED) {
                let _ = unsafe {
                    crate::host::hook_detour(
                        f,
                        &failures::RECV_BUNCH_WRAPPED_PROLOGUE,
                        game_toolkit::call::fn_addr(failures::diag_recv_bunch_wrapped as failures::RecvBunchWrappedFn),
                        failures::ORIG_RECV_BUNCH_WRAPPED.slot(),
                    )
                };
            }
            if let Some(f) = at(failures::SYM_RECV_BUNCH_OLD) {
                let _ = unsafe {
                    crate::host::hook_detour(
                        f,
                        &failures::RECV_BUNCH_OLD_PROLOGUE,
                        game_toolkit::call::fn_addr(failures::diag_recv_bunch_old as failures::RecvBunchOldFn),
                        failures::ORIG_RECV_BUNCH_OLD.slot(),
                    )
                };
            }
            if hooked > 0 {
                crate::log(&format!("diag: engine failure & exit hooks active ({hooked}/3)"));
            }
            if crate::bench::is_bench_mode() && !hotswap {
                if let Some(f) = at("?RequestExit@FWindowsPlatformMisc@@SAX_N@Z") {
                    for (slot, name) in [(&failures::ERROR_HIST, "?GErrorHist@@3PA_WA"), (&failures::ERROR_DESC, "?GErrorExceptionDescription@@3PA_WA")] {
                        slot.store(at(name).unwrap_or(0), Relaxed);
                    }
                    failures::exit_probe(f);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_chains_walks_past_four_hops_to_true_leaf_and_format_hotspots_includes_leaves() {
        let mut c = Counts {
            samples: 100,
            exclusive: Default::default(),
            inclusive: Default::default(),
            calls: Default::default(),
        };
        // Build a 10-deep call chain: 0x1000 -> 0x2000 -> ... -> 0xa000 (true leaf).
        let frames: Vec<u32> = (1..=10).map(|i| i * 0x1000).collect();
        for &rva in &frames {
            c.inclusive.insert(rva, 100);
        }
        for pair in frames.windows(2) {
            c.calls.insert((pair[0], pair[1]), 100);
        }
        c.exclusive.insert(0xa000, 95);
        c.exclusive.insert(0x9000, 5);

        let chains = top_chains(&c, 3);
        assert_eq!(chains.len(), 1);
        // Must traverse past 4 hops and report the deepest 3 frames ending at 0xa000.
        assert!(
            chains[0].contains("0x8000") && chains[0].contains("0x9000") && chains[0].contains("0xa000"),
            "expected deepest 3 frames of 10-hop chain, got: {}",
            chains[0]
        );

        let empty = Counts::default();
        let (_json, txt, _primary) = format_hotspots(&c, &empty, true, 500);
        assert!(txt.contains("GT leaves:"), "expected GT leaves in text summary: {txt}");
        assert!(txt.contains("0xa000 (95%)"), "expected top_gt leaf in text summary: {txt}");
    }

    #[test]
    fn long_hitch_emits_top_20_exclusive_and_top_15_inclusive_frames() {
        let mut c = Counts {
            samples: 1_000,
            exclusive: Default::default(),
            inclusive: Default::default(),
            calls: Default::default(),
        };
        for i in 1..=25u32 {
            c.exclusive.insert(i * 0x100, (30 - i) as u64);
        }
        for i in 1..=20u32 {
            c.inclusive.insert(0x10000 + i * 0x100, (50 - i) as u64 * 10);
        }
        let empty = Counts::default();

        // Short hitch (< 2 s): compact top-5 exclusive, no top_gt_incl.
        let (short_json, short_txt, _) = format_hotspots(&c, &empty, true, 500);
        assert!(!short_json.contains("\"top_gt_incl\":"));
        assert!(!short_txt.contains("GT incl:"));
        assert_eq!(top_k_names(&c, 5).len(), 5);

        // Long hitch (>= 2 s): top-20 exclusive + top-15 inclusive.
        let (long_json, long_txt, _) = format_hotspots(&c, &empty, true, 2_500);
        assert!(long_json.contains("\"top_gt_incl\":["), "missing top_gt_incl in {long_json}");
        assert!(long_txt.contains("GT incl:"), "missing GT incl summary in {long_txt}");
        assert_eq!(top_k_names(&c, 20).len(), 20);
        assert_eq!(top_k_inclusive_names(&c, 15).len(), 15);
        // Count comma-separated quoted items inside `"top_gt":[...]` and `"top_gt_incl":[...]`.
        let count_items = |hay: &str, key: &str| -> usize {
            let start = hay.find(key).unwrap() + key.len();
            let rest = &hay[start..];
            let end = rest.find(']').unwrap();
            let inner = &rest[..end];
            if inner.is_empty() { 0 } else { inner.split("\",\"").count() }
        };
        assert_eq!(count_items(&long_json, "\"top_gt\":["), 20);
        assert_eq!(count_items(&long_json, "\"top_gt_incl\":["), 15);
    }

    #[test]
    fn process_memory_maps_counters_verbatim_and_keeps_legacy_mb() {
        use windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX;
        let mut m: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        m.WorkingSetSize = 5_500 * 1024 + 123; // 5.5 MiB + slack: legacy mb truncates, bytes do not
        m.PeakWorkingSetSize = 6_000 * 1024;
        m.PrivateUsage = 4_900 * 1024;
        m.PagefileUsage = 4_800 * 1024;
        m.PeakPagefileUsage = 5_040 * 1024; // ~the 5.04 GB winclient OOM anchor scale
        let mem = ProcessMemory::from_counters(&m);
        assert_eq!(mem.working_set_bytes, 5_500 * 1024 + 123);
        assert_eq!(mem.peak_working_set_bytes, 6_000 * 1024);
        assert_eq!(mem.private_bytes, 4_900 * 1024);
        assert_eq!(mem.pagefile_bytes, 4_800 * 1024);
        assert_eq!(mem.peak_pagefile_bytes, 5_040 * 1024);
        assert_eq!(mem.working_set_mb(), 5);
        let json = mem.json_fields(true);
        assert!(json.contains("\"ram_sampled\":true"), "{json}");
        assert!(json.contains("\"ram_ws_bytes\":5632123"), "{json}");
        assert!(json.contains("\"ram_peak_ws_bytes\":6144000"), "{json}");
        assert!(json.contains("\"ram_private_bytes\":5017600"), "{json}");
        assert!(json.contains("\"ram_peak_pagefile_bytes\":5160960"), "{json}");
        assert!(ProcessMemory::default().json_fields(false).contains("\"ram_sampled\":false"));
        assert_eq!(ProcessMemory::default().working_set_mb(), 0);
    }

    #[test]
    fn current_process_memory_samples_this_dummy_process() {
        // No game run: the `cargo test` runner process is the dummy process. A real
        // PSAPI sample must succeed, be non-zero, sane, and peak >= current.
        let mem = current_process_memory().expect("PSAPI sample of the test process");
        assert!(mem.working_set_bytes > 0, "{mem:?}");
        assert!(mem.working_set_bytes < 64 * 1024 * 1024 * 1024, "{mem:?}");
        assert!(mem.peak_working_set_bytes >= mem.working_set_bytes, "{mem:?}");
        assert!(mem.private_bytes > 0, "{mem:?}");
        assert_eq!(process_ram_mb(), mem.working_set_mb());
        eprintln!("dummy-process memory: {mem:?} (ws_mb={})", mem.working_set_mb());
    }

    #[test]
    fn world_clock_tracker_stays_silent_on_healthy_paused_and_hitched_and_traps_drift() {
        use crate::invariants::{InvariantCode, UniversalConservationProbes, evaluate_invariants};

        let mut tr = WorldClockTracker::default();
        let dt = 1.0 / 60.0;
        let mut t_game = 10.0;
        let mut t_real = 10.0;
        let mut t_wall = 10.0;

        // 1. Healthy 60 FPS gameplay for 3.5 s -> emits 1 clean probe with clock_rate ≈ 1.000, 0 traps.
        let mut emitted = Vec::new();
        for _ in 0..210 {
            if let Some(p) = tr.sample(0x1234, t_game, t_real, t_wall, true, false, false) {
                emitted.push(p);
            }
            t_game += dt;
            t_real += dt;
            t_wall += dt;
        }
        assert_eq!(emitted.len(), 1);
        assert!((emitted[0].clock_rate - 1.0).abs() < 1e-6);
        let mut probes = UniversalConservationProbes::EMPTY;
        probes.clock_save = emitted[0];
        assert!(evaluate_invariants(&probes).is_empty(), "healthy 1.0x clock must not trip");

        // 2. Single-player Esc pause (RealTimeSeconds advances while TimeSeconds freezes) -> paused, 0 traps.
        let mut pause_probe = None;
        for _ in 0..180 {
            if let Some(p) = tr.sample(0x1234, t_game, t_real, t_wall, true, false, false) {
                pause_probe = Some(p);
            }
            t_real += dt;
            t_wall += dt;
        }
        let pp = pause_probe.expect("pause transition should publish paused_or_loading=true");
        assert!(pp.paused_or_loading);
        probes.clock_save = pp;
        assert!(evaluate_invariants(&probes).is_empty(), "paused clock must not trip");

        // 3. A 250 ms frame hitch resets the window cleanly -> 0 false positives.
        t_game += 0.10; // clamped below wall dt
        t_real += 0.25;
        t_wall += 0.25;
        assert!(tr.sample(0x1234, t_game, t_real, t_wall, true, false, false).is_none());

        // 4. Genuine 2% clock drift (game advances 1.02x wall time) over >= 3.0 s -> trips WORLD_CLOCK_OR_SAVE_DRIFT!
        let mut drift_probe = None;
        for _ in 0..210 {
            t_game += dt * 1.02;
            t_real += dt;
            t_wall += dt;
            if let Some(p) = tr.sample(0x1234, t_game, t_real, t_wall, true, false, false) {
                drift_probe = Some(p);
            }
        }
        let dp = drift_probe.expect("drifting clock must emit after 3.0 s window");
        assert!((dp.clock_rate - 1.02).abs() < 1e-4, "got {}", dp.clock_rate);
        probes.clock_save = dp;
        let codes: Vec<InvariantCode> = evaluate_invariants(&probes).into_iter().map(|f| f.code).collect();
        assert_eq!(codes, vec![InvariantCode::WorldClockOrSaveDrift]);
    }
}
