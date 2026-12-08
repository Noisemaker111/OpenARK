//! Structured diagnostics, hitch detection, F1 console unlocker and network-error
//! capture. The 50 Hz sampling profiler (it suspends the game and render threads to walk
//! their stacks) only runs with `-arkprofile`; normal play pays nothing for it. Crashes
//! are left to the engine's and Windows' own handlers: a filter of ours would run inside
//! a crashed process and could hang it instead of letting the dump be written.
//!
//! Writes JSONL events to `ark-render-diag.jsonl` (or `ark-render-server-diag.jsonl`)
//! next to the exe, and captures UE4 network/travel failures once for both normal play
//! and `-arkbench`/`-arkjoin`.

use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
}

/// True when the focused window is ARK's, so a key pressed in another app is ignored.
fn ark_has_focus() -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() }
}

use crate::sampler::{Counts, Sampler};
use crate::ue::{FString, function_name, patch_engine_vtables, read_fstring, redact_secrets};

static BOOT: OnceLock<Instant> = OnceLock::new();
static DIAG_LOCK: Mutex<()> = Mutex::new(());
static LAST_HITCH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SNAPSHOT_MS: AtomicU64 = AtomicU64::new(0);
static HITCH_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAILURE: Mutex<Option<String>> = Mutex::new(None);

struct LiveSampler {
    sampler: Sampler,
    prev: Vec<Counts>,
}

static LIVE_SAMPLER: Mutex<Option<LiveSampler>> = Mutex::new(None);
static LIVE_SAMPLER_INIT: AtomicBool = AtomicBool::new(false);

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

pub fn update_context(map: &str, mode: &str, loading: bool, in_body: bool) {
    crate::timeline::on_loading(map, loading);
    if let Ok(mut g) = GAME_CTX.try_lock() {
        g.map.clear();
        g.map.push_str(map);
        g.mode.clear();
        g.mode.push_str(mode);
        g.loading = loading;
        g.in_body = in_body;
    }
}

fn process_ram_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut m: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    (m.WorkingSetSize as u64) / (1024 * 1024)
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
    let ram_mb = process_ram_mb();
    let json = format!(
        ",\"bottleneck\":\"{bottleneck}\",\"map\":\"{}\",\"mode\":\"{}\",\"loading\":{loading},\"in_body\":{in_body},\"ram_mb\":{ram_mb},\"draws_pf\":{dpf},\"resolves_pf\":{rpf},\"queries_pf\":{qpf},\"mergeable_pf\":{mpf}",
        json_escape(&map),
        json_escape(&mode),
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

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Every event kind reported so far, for scripts that wait on one (`wait-event`).
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether an event of `kind` has been reported in this process.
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
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let line = if extra_json_fields.is_empty() {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\"}}\n",
            json_escape(kind),
            json_escape(msg)
        )
    } else {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\",{extra_json_fields}}}\n",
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

/// How often the profiler samples the game and render threads: 50 Hz with `-arkprofile`;
/// 10 Hz whenever the play-session timeline is sent (`ark-telemetry.txt`), so each slow
/// stretch on the Analytics page names its hottest functions (`profile=0` in that file
/// turns it off); otherwise not at all. Its cost is reported with every stretch
/// (`prof_us_per_s`, time the two threads spent suspended).
fn sampler_period_ms() -> Option<u32> {
    static P: OnceLock<Option<u32>> = OnceLock::new();
    *P.get_or_init(|| {
        if crate::has_switch("-arkprofile") {
            return Some(20);
        }
        let off = std::fs::read_to_string(crate::exe_dir().join("ark-telemetry.txt")).is_ok_and(|t| t.lines().any(|l| l.trim().replace(' ', "") == "profile=0"));
        (crate::report::telemetry_url("client-timeline").is_some() && !off).then_some(100)
    })
}

/// Time the profiler has held the sampled threads suspended so far.
fn sampler_cost_ns() -> u64 {
    LIVE_SAMPLER.try_lock().ok().and_then(|g| g.as_ref().map(|s| s.sampler.suspended_ns())).unwrap_or(0)
}

/// Called from `UGameEngine::Tick` on the game thread: starts the profiler when
/// `sampler_period_ms` asks for it and handles the `F1` console hotkey.
pub fn on_game_tick(engine: *mut c_void) {
    if crate::in_shootergame() {
        crate::report::upload_pending();
    }
    if crate::in_shootergame()
        && sampler_period_ms().is_some()
        && (!crate::bench::is_bench_mode() || crate::has_switch("-arktimeline"))
        && !LIVE_SAMPLER_INIT.swap(true, Relaxed)
    {
        if let Some(s) = crate::symbols() {
            let base = crate::exe_base();
            let size = unsafe {
                let pe = base + *((base + 0x3c) as *const u32) as usize;
                *((pe + 24 + 56) as *const u32) as u64
            };
            let gt = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            let mut ids = vec![gt];
            if let Some(r) = s.rva("?GRenderThreadId@@3IA") {
                let rt = unsafe { *((base + r as usize) as *const u32) };
                if rt != 0 && rt != gt {
                    ids.push(rt);
                }
            }
            let period = sampler_period_ms().unwrap_or(20);
            if let Some(sampler) = Sampler::start(&ids, base as u64, base as u64 + size, period) {
                let prev = sampler.counts();
                if let Ok(mut g) = LIVE_SAMPLER.lock() {
                    *g = Some(LiveSampler { sampler, prev });
                }
                crate::log(&format!("diag: live {}Hz PDB profiler active ({} thread(s))", 1000 / period, ids.len()));
            }
        }
    }

    // F1 (VK_F1 = 0x70) opens UConsole::StartTyping directly even when Slate menus swallow Tab.
    if crate::in_shootergame() && !engine.is_null() {
        let down = (unsafe { GetAsyncKeyState(0x70) } as u16 & 0x8000) != 0 && ark_has_focus();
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
    let mut empty = [0u16; 1];
    let arg = FString { data: empty.as_mut_ptr(), num: 1, max: 1 };
    unsafe { start_fn(console, &arg) };
    crate::log("diag: opened console via F1 hotkey");
}

pub(crate) fn top_k_names(c: &Counts, k: usize) -> Vec<String> {
    if c.samples == 0 {
        return Vec::new();
    }
    let mut rows: Vec<(u32, u64)> = c.exclusive.iter().map(|(&r, &n)| (r, n)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1));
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
    // Prefer callers that hold real inclusive time; walk down dominant callees up to 4 deep.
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
        for _ in 0..4 {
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
    let Ok(mut g) = LIVE_SAMPLER.try_lock() else {
        return (Counts::default(), Counts::default());
    };
    let Some(ls) = g.as_mut() else {
        return (Counts::default(), Counts::default());
    };
    let now = ls.sampler.counts();
    let prev = std::mem::replace(&mut ls.prev, now.clone());
    let empty = Counts::default();
    let gt_diff = now.first().map(|c| c.since(prev.first().unwrap_or(&empty))).unwrap_or_default();
    let rt_diff = now.get(1).map(|c| c.since(prev.get(1).unwrap_or(&empty))).unwrap_or_default();
    (gt_diff, rt_diff)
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

fn format_hotspots(gt_diff: &Counts, rt_diff: &Counts, include_names: bool) -> (String, String, String) {
    if !include_names {
        return (String::new(), String::new(), String::new());
    }
    let gt_top = top_k_names(gt_diff, 5);
    let rt_top = top_k_names(rt_diff, 5);
    let gt_chains = top_chains(gt_diff, 3);
    let rt_chains = top_chains(rt_diff, 3);
    if gt_top.is_empty() && rt_top.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let fmt_arr = |v: &[String]| -> String {
        let items: Vec<String> = v.iter().map(|s| format!("\"{}\"", json_escape(s))).collect();
        format!("[{}]", items.join(","))
    };
    let json = format!(
        ",\"top_gt\":{},\"top_rt\":{},\"gt_chains\":{},\"rt_chains\":{}",
        fmt_arr(&gt_top),
        fmt_arr(&rt_top),
        fmt_arr(&gt_chains),
        fmt_arr(&rt_chains),
    );
    let summary = format!(" | GT: {} | RT: {}", gt_chains.join("; "), rt_chains.join("; "));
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
            let (hot_json, hot_txt, primary_chain) = format_hotspots(&gt_diff, &rt_diff, true);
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
            let extra = format!(
                "\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"frames\":{total_frames},\"hitch_num\":{hitch_num}{}{hot_json}",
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
            let (hot_json, hot_txt, _) = format_hotspots(&gt_diff, &rt_diff, gt_ms >= 5.0 || rt_ms >= 5.0);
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

pub fn take_last_failure() -> Option<String> {
    LAST_FAILURE.lock().ok().and_then(|mut g| g.take())
}

type NetFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const FString);
type TravelFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const FString);
type PreExitFn = unsafe extern "system" fn(*mut c_void);

static ORIG_NET_FAIL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ORIG_TRAVEL_FAIL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ORIG_PRE_EXIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

const NET_FAIL_NAMES: [&str; 14] = [
    "NetDriverAlreadyExists", "NetDriverCreateFailure", "NetDriverListenFailure", "ConnectionLost",
    "ConnectionTimeout", "FailureReceived", "BuildIdMismatch", "OutdatedClient", "OutdatedServer",
    "PendingConnectionFailure", "TotalConversionIDMismatch", "ModMisMatch", "ModDLCNotInstalled",
    "PGTerrainMismatch",
];
const TRAVEL_FAIL_NAMES: [&str; 12] = [
    "NoLevel", "LoadMapFailure", "InvalidURL", "PackageMissing", "PackageVersion", "NoDownload",
    "TravelFailure", "CheatCommands", "PendingNetGameCreateFailure", "CloudSaveFailure",
    "ServerTravelFailure", "ClientTravelFailure",
];

fn record_failure(event_kind: &str, code: i32, kname: &str, error: *const FString) {
    let summary = redact_secrets(&format!("{kname}: {}", read_fstring(error)));
    crate::log(&format!("diag: {} {summary}", event_kind.to_ascii_uppercase()));
    crate::report::record_error(&format!("{event_kind}: {summary}"));
    event(event_kind, &summary, &format!("\"code\":{code},\"type\":\"{kname}\""));
    if let Ok(mut g) = LAST_FAILURE.lock() {
        g.get_or_insert(summary);
    }
}

unsafe extern "system" fn diag_net_failure(
    this: *mut c_void,
    world: *mut c_void,
    driver: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = NET_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownNetFailure");
    record_failure("net_failure", kind, kname, error);
    let orig = ORIG_NET_FAIL.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: NetFailFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, world, driver, kind, error) };
    }
}

unsafe extern "system" fn diag_travel_failure(
    this: *mut c_void,
    world: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = TRAVEL_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownTravelFailure");
    record_failure("travel_failure", kind, kname, error);
    let orig = ORIG_TRAVEL_FAIL.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: TravelFailFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, world, kind, error) };
    }
}

unsafe extern "system" fn diag_pre_exit(this: *mut c_void) {
    crate::report::finalize("clean");
    let orig = ORIG_PRE_EXIT.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: PreExitFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this) };
    }
}

/// Stops the live PDB sampling profiler threads when this payload generation deactivates
/// for a between-frames hot-swap so old generations never keep suspending game/render threads.
pub fn on_deactivate() {
    if let Ok(mut g) = LIVE_SAMPLER.lock() {
        *g = None;
    }
}

pub fn install() {
    BOOT.get_or_init(Instant::now);
    let redacted_cmd = redact_secrets(&crate::command_line());
    let ver = crate::host::payload_version();
    let hotswap = crate::host::is_hotswap();
    event(
        if hotswap { "payload_boot" } else { "boot" },
        &format!("ark_payload v{ver} ({}) attached", crate::PAYLOAD_TAG),
        &format!(
            "\"exe\":\"{:?}\",\"payload_version\":{ver},\"payload_tag\":\"{}\",\"hotswap\":{hotswap},\"cmd\":\"{}\"",
            crate::exe(),
            json_escape(crate::PAYLOAD_TAG),
            json_escape(&redacted_cmd)
        ),
    );
    if crate::exe().is_some() {
        if let Some(s) = crate::symbols() {
            let base = crate::exe_base();
            let at = |name: &str| s.rva(name).map(|r| base + r as usize);
            let mut hooked = 0;
            if let Some(f) = at("?HandleNetworkFailure@UShooterEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z")
                .or_else(|| at("?HandleNetworkFailure@UEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z"))
            {
                if patch_engine_vtables(&at, f, diag_net_failure as NetFailFn as usize, &ORIG_NET_FAIL) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?HandleTravelFailure@UEngine@@UEAAXPEAVUWorld@@W4Type@ETravelFailure@@AEBVFString@@@Z") {
                if patch_engine_vtables(&at, f, diag_travel_failure as TravelFailFn as usize, &ORIG_TRAVEL_FAIL) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?PreExit@UGameEngine@@UEAAXXZ").or_else(|| at("?PreExit@UEngine@@UEAAXXZ")) {
                if patch_engine_vtables(&at, f, diag_pre_exit as PreExitFn as usize, &ORIG_PRE_EXIT) > 0 {
                    hooked += 1;
                }
            }
            if hooked > 0 {
                crate::log(&format!("diag: engine failure & exit hooks active ({hooked}/3)"));
            }
            if crate::bench::is_bench_mode() && !hotswap {
                if let Some(f) = at("?RequestExit@FWindowsPlatformMisc@@SAX_N@Z") {
                    for (slot, name) in [(&ERROR_HIST, "?GErrorHist@@3PA_WA"), (&ERROR_DESC, "?GErrorExceptionDescription@@3PA_WA")] {
                        slot.store(at(name).unwrap_or(0), Relaxed);
                    }
                    exit_probe(f);
                }
            }
        }
    }
}

/// Where the game was when it asked to quit. A shipping client logs nothing, so a run
/// that ends during start-up (`PreInit` failing returns through `FEngineLoop::Exit`)
/// otherwise leaves no reason. `RequestExit`'s first byte becomes a breakpoint; the
/// first hit logs the caller, puts the byte back and continues. Bench runs only.
static EXIT_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static EXIT_BYTE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The engine's own record of a fatal error or crash (`GErrorHist`: the message and call
/// stack; `GErrorExceptionDescription`: the exception), empty unless one happened.
static ERROR_HIST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ERROR_DESC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn engine_text(at: usize) -> String {
    if at == 0 {
        return String::new();
    }
    let p = at as *const u16;
    let len = (0..4096).take_while(|&i| unsafe { *p.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }).trim().chars().take(600).collect()
}

fn exit_probe(f: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let mut old = 0;
    if unsafe { VirtualProtect(f as *const c_void, 1, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return;
    }
    EXIT_BYTE.store(unsafe { *(f as *const u8) }, Relaxed);
    EXIT_AT.store(f, Relaxed);
    if unsafe { AddVectoredExceptionHandler(1, Some(on_exit_breakpoint)) }.is_null() {
        return;
    }
    unsafe { (f as *mut u8).write_volatile(0xcc) };
}

unsafe extern "system" fn on_exit_breakpoint(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    const EXCEPTION_BREAKPOINT: i32 = 0x8000_0003u32 as i32;
    let at = EXIT_AT.load(Relaxed);
    let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    // 1 is the engine's own fatal error (`FPlatformMisc::RaiseException(1)` after a
    // fatal log line or failed check).
    if (rec.ExceptionCode as u32 >= 0xC000_0000 && rec.ExceptionCode as u32 != 0xE06D_7363) || rec.ExceptionCode == 1 {
        // A crash ends the game through its own handler, which in a shipping build logs
        // nothing and then asks to quit from WinMain; so the fault itself is reported
        // here, first chance, where it happens (the first few only: some are handled).
        static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SEEN.fetch_add(1, Relaxed) < 3 {
            let msg = format!("exception {:#x} in {}", rec.ExceptionCode as u32, stack_of(ctx));
            event("exception", &msg, "");
        }
        return 0;
    }
    if at == 0 || rec.ExceptionCode != EXCEPTION_BREAKPOINT || rec.ExceptionAddress as usize != at {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    unsafe { (at as *mut u8).write_volatile(EXIT_BYTE.load(Relaxed)) };
    ctx.Rip = at as u64;
    let ret = unsafe { *(ctx.Rsp as *const u64) } as usize;
    let base = crate::exe_base();
    let caller = ret.checked_sub(base).map_or_else(|| format!("{ret:#x}"), |r| function_name(r as u32));
    let force = ctx.Rcx & 0xff != 0;
    let (hist, desc) = (engine_text(ERROR_HIST.load(Relaxed)), engine_text(ERROR_DESC.load(Relaxed)));
    let why = if hist.is_empty() && desc.is_empty() { String::new() } else { format!("; engine error: {desc} {hist}") };
    event("exit_requested", &format!("the game asked to quit (force={force}) from {caller}{why}"), "");
    -1 // EXCEPTION_CONTINUE_EXECUTION
}

/// The exe's functions on the stack of `ctx`, innermost first (up to 16), unwound with
/// the exe's own tables on a copy of the context.
fn stack_of(ctx: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    #[repr(C, align(16))]
    struct Aligned(windows_sys::Win32::System::Diagnostics::Debug::CONTEXT);
    let mut c = Aligned(unsafe { std::ptr::read(ctx) });
    let base = crate::exe_base();
    let mut out = vec![];
    for _ in 0..64 {
        let pc = c.0.Rip;
        if pc == 0 || out.len() == 16 {
            break;
        }
        if let Some(r) = (pc as usize).checked_sub(base).filter(|&r| r < 0x1000_0000) {
            out.push(function_name(r as u32));
        } else if out.is_empty() {
            out.push(format!("{pc:#x}"));
        }
        let mut image = 0u64;
        let f = unsafe { RtlLookupFunctionEntry(pc, &mut image, std::ptr::null_mut()) };
        let rsp = c.0.Rsp;
        if f.is_null() {
            c.0.Rip = unsafe { *(c.0.Rsp as *const u64) };
            c.0.Rsp += 8;
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, pc, f, &mut c.0, &mut data, &mut frame, std::ptr::null_mut()) };
        }
        if c.0.Rsp <= rsp {
            break;
        }
    }
    out.join(" < ")
}
