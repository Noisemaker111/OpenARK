//! Load-gated sampling of ARK's synchronous Browse/LoadMap/LoadGameMods loads.
//!
//! The live `SuspendThread` sampler (`crate::sampler`) normally starts from a game
//! tick and would never see inside a load: the hitch IS the load, and no tick returns
//! until it ends. This module keeps a game-thread sampler running for the session but
//! gated: while the gate is closed the sampler parks until signaled, without
//! periodically waking or suspending the game thread. `LoadProfileScope`
//! (entered by the `join_overlay` vtable hooks around the original calls) snapshots a
//! baseline on the outermost nested scope, opens the gate, and on drop emits one
//! `load_profile` diag event + `LOAD_PROFILE` log line with the ranked inclusive and
//! exclusive game-thread tables for exactly that load. Baseline clones do not advance
//! the hitch/heartbeat diff in `super`, so the long-hitch report for the same frame
//! still sees the load's samples.
//!
//! Read back with `openark load-profile` (tools/load-profile.ts): it symbolizes the
//! `0x...` rows through `openark pdb client sym` and buckets them into load stages.
//!
//! Opt out with `-arknoloadprofile` / `-arknosample`; bench mode keeps its own sampler.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::sampler::{Counts, SampleGate, Sampler};

/// Any game-thread hitch at or over this duration opens the sampler gate automatically, so every freeze a
/// player feels (100 ms and up) says what it was doing. A smooth frame never reaches it and costs nothing.
pub const HITCH_GATE_MS: u64 = 70;
const HITCH_WATCH_POLL_MS: u64 = 15;
const HITCH_REPORT_FIRST_MS: u64 = 5_000;
const HITCH_REPORT_EVERY_MS: u64 = 15_000;

fn load_gate() -> &'static Arc<SampleGate> {
    static GATE: OnceLock<Arc<SampleGate>> = OnceLock::new();
    GATE.get_or_init(Arc::default)
}

static LAST_GT_TICK_MS: AtomicU64 = AtomicU64::new(0);
static IN_LOAD_SCOPE: AtomicBool = AtomicBool::new(false);
static HITCH_GATE_OPEN: AtomicBool = AtomicBool::new(false);

struct HitchWatch {
    stop: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

static HITCH_WATCH: Mutex<Option<HitchWatch>> = Mutex::new(None);

/// Pure gate decision for the live sampler: open while inside a `LoadProfileScope`,
/// or whenever the game thread has not ticked for at least [`HITCH_GATE_MS`].
pub fn should_sample(in_load_scope: bool, last_tick_ms: u64, now_ms: u64) -> bool {
    in_load_scope || (last_tick_ms > 0 && now_ms.saturating_sub(last_tick_ms) >= HITCH_GATE_MS)
}

fn sync_gate() {
    let open = IN_LOAD_SCOPE.load(Relaxed) || HITCH_GATE_OPEN.load(Relaxed);
    load_gate().set(open);
}

pub fn close_gate() {
    IN_LOAD_SCOPE.store(false, Relaxed);
    HITCH_GATE_OPEN.store(false, Relaxed);
    load_gate().set(false);
}

fn start_hitch_watch() {
    let Ok(mut g) = HITCH_WATCH.lock() else { return };
    if g.is_some() {
        return;
    }
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let stop_bg = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("ark-hitch-gate".into())
        .spawn(move || {
            let (lock, cv) = &*stop_bg;
            let mut hitch_gt0 = Counts::default();
            let mut next_report_ms = 0u64;
            loop {
                {
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard || crate::host::is_deactivated() {
                        break;
                    }
                    let (guard, _) = cv
                        .wait_timeout(guard, Duration::from_millis(HITCH_WATCH_POLL_MS))
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard || crate::host::is_deactivated() {
                        break;
                    }
                }
                let now = super::elapsed_ms();
                let last = LAST_GT_TICK_MS.load(Relaxed);
                let in_scope = IN_LOAD_SCOPE.load(Relaxed);
                let hitching = should_sample(false, last, now);
                if hitching {
                    if !HITCH_GATE_OPEN.swap(true, Relaxed) {
                        hitch_gt0 = live_counts().into_iter().next().unwrap_or_default();
                        next_report_ms = last.saturating_add(HITCH_REPORT_FIRST_MS);
                    }
                    load_gate().set(true);
                    if !in_scope && now >= next_report_ms {
                        let gt = live_counts()
                            .into_iter()
                            .next()
                            .map(|c| c.since(&hitch_gt0))
                            .unwrap_or_default();
                        if gt.samples > 0 {
                            let dur_s = now.saturating_sub(last) as f64 / 1000.0;
                            let incl = super::top_k_inclusive_names(&gt, 6).join(", ");
                            let leaves = super::top_k_names(&gt, 6).join(", ");
                            crate::log(&format!(
                                "diag: HITCH_BLOCKED {dur_s:.1}s samples={} | incl: {incl} | leaves: {leaves}",
                                gt.samples
                            ));
                        }
                        next_report_ms = now.saturating_add(HITCH_REPORT_EVERY_MS);
                    }
                } else if HITCH_GATE_OPEN.swap(false, Relaxed) {
                    sync_gate();
                }
            }
        })
        .ok();
    if handle.is_some() {
        *g = Some(HitchWatch { stop, handle });
    }
}

fn stop_hitch_watch() {
    let watch = HITCH_WATCH.lock().ok().and_then(|mut g| g.take());
    if let Some(mut w) = watch {
        {
            let mut guard = w.stop.0.lock().unwrap_or_else(|e| e.into_inner());
            *guard = true;
            w.stop.1.notify_all();
        }
        if let Some(h) = w.handle.take() {
            let _ = h.join();
        }
    }
}

fn load_sampler_enabled() -> bool {
    !crate::has_switch("-arknoloadprofile") && !crate::has_switch("-arknosample")
}

struct LiveSampler {
    sampler: Sampler,
    prev: Vec<Counts>,
}

static LIVE_SAMPLER: Mutex<Option<LiveSampler>> = Mutex::new(None);
static LIVE_SAMPLER_INIT: AtomicBool = AtomicBool::new(false);

/// How often the ungated `-arkprofile` sampler runs (50 Hz, game + render threads).
fn profile_period_ms() -> Option<u32> {
    static P: OnceLock<Option<u32>> = OnceLock::new();
    *P.get_or_init(|| crate::has_switch("-arkprofile").then_some(20))
}

/// The render thread the running sampler watches; ARK makes a new one with every map load.
static SAMPLED_RT: AtomicU32 = AtomicU32::new(0);

fn render_thread_id() -> u32 {
    static AT: OnceLock<usize> = OnceLock::new();
    let at = *AT.get_or_init(|| crate::ue::sym("?GRenderThreadId@@3IA").unwrap_or(0));
    game_toolkit::ptr::GamePtr::<u32>::new(at).and_then(|p| p.read_at(0)).unwrap_or(0)
}

/// Starts the live sampler, from the game thread (`gt` = its thread id, counts[0]; the render
/// thread is counts[1]). `-arkprofile`: ungated. Otherwise gated on `load_gate()` at 2 ms
/// (500 Hz during a load or a freeze, parked while idle).
pub fn start_live_sampler(gt: u32) {
    if crate::symbols().is_none() {
        return;
    }
    let base = crate::exe_base();
    let size = unsafe { crate::ue::pe_image_size(base) } as u64;
    let mut ids = vec![gt];
    let ungated = profile_period_ms();
    let rt = render_thread_id();
    if rt != 0 && rt != gt {
        ids.push(rt);
    }
    SAMPLED_RT.store(rt, Relaxed);
    let (period, gate) = match ungated {
        Some(p) => (p, None),
        None => (2, Some(load_gate().clone())),
    };
    if let Some(sampler) = Sampler::start_gated(&ids, base as u64, base as u64 + size, period, gate) {
        let prev = sampler.counts();
        if let Ok(mut g) = LIVE_SAMPLER.lock() {
            *g = Some(LiveSampler { sampler, prev });
        }
        if ungated.is_none() {
            start_hitch_watch();
        }
        crate::log(&format!(
            "diag: live {}Hz PDB profiler active ({} thread(s), {})",
            1000 / period,
            ids.len(),
            if ungated.is_some() { "ungated -arkprofile" } else { "gated to map loads and freezes" }
        ));
    }
}

/// Tick entry: records the game-thread heartbeat for the freeze gate and starts the
/// sampler when profiling is wanted, again whenever ARK has a new render thread. Bench mode
/// keeps its own sampler unless `-arktimeline` asks for this one too.
pub fn maybe_start_from_tick() {
    LAST_GT_TICK_MS.store(super::elapsed_ms().max(1), Relaxed);
    if HITCH_GATE_OPEN.swap(false, Relaxed) {
        sync_gate();
    }
    if !crate::in_shootergame() || !(profile_period_ms().is_some() || load_sampler_enabled()) {
        return;
    }
    if crate::bench::is_bench_mode() && !crate::has_switch("-arktimeline") {
        return;
    }
    if LIVE_SAMPLER_INIT.swap(true, Relaxed) {
        let rt = render_thread_id();
        // Not inside a load or a recording: their baselines belong to the sampler that is running.
        if rt == 0 || rt == SAMPLED_RT.load(Relaxed) || IN_LOAD_SCOPE.load(Relaxed) {
            return;
        }
    }
    let gt = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    start_live_sampler(gt);
}

fn live_counts() -> Vec<Counts> {
    LIVE_SAMPLER.try_lock().ok().and_then(|g| g.as_ref().map(|s| s.sampler.counts())).unwrap_or_default()
}

/// Top symbolized inclusive game-thread frames from the gated load/hitch sampler (for stuck diagnosis).
pub(crate) fn current_top_frames(max: usize) -> Vec<String> {
    let counts = live_counts();
    let Some(gt) = counts.first() else {
        return Vec::new();
    };
    if gt.samples == 0 {
        return Vec::new();
    }
    super::top_k_inclusive_names(gt, max)
}

fn suspended_ns() -> u64 {
    LIVE_SAMPLER.try_lock().ok().and_then(|g| g.as_ref().map(|s| s.sampler.suspended_ns())).unwrap_or(0)
}

/// The counts sampled since the last call (game thread, render thread if sampled).
/// Used by the hitch/heartbeat differ in `super`.
pub fn take_sampler_diff() -> (Counts, Counts) {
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

pub fn sampler_cost_ns() -> u64 {
    suspended_ns()
}

pub fn on_deactivate() {
    stop_hitch_watch();
    close_gate();
    LAST_GT_TICK_MS.store(0, Relaxed);
    LIVE_SAMPLER_INIT.store(false, Relaxed);
    if let Ok(mut g) = LIVE_SAMPLER.lock() {
        *g = None;
    }
}

struct LoadProfileState {
    labels: Vec<String>,
    /// Per nested scope: (label, entered ms, ms it lasted once it ended). A local modded game
    /// runs LoadGameMods inside Browse/LoadMap, so the outer total alone hides it.
    parts: Vec<(String, u64, Option<u64>)>,
    started_ms: u64,
    cpu_start: u64,
    gt0: Counts,
    assets0: u64,
    opens0: crate::loadfix::open_cost::Snapshot,
    bytes0: u64,
    suspended0: u64,
}

static LOAD_PROFILE: Mutex<Option<LoadProfileState>> = Mutex::new(None);

/// RAII scope around one synchronous load on the game thread (Browse / LoadMap /
/// LoadGameMods in `join_overlay`). The outermost scope snapshots the sampler baseline,
/// opens the gate, and on drop (the load is over) emits the ranked table. Nested scopes
/// only extend the label list. Loads shorter than 250 ms emit nothing.
pub struct LoadProfileScope {
    outermost: bool,
    /// Index into `parts` for a nested scope.
    part: Option<usize>,
}

impl LoadProfileScope {
    pub fn enter(label: &str) -> Self {
        let mut part = None;
        let outermost = {
            let Ok(mut g) = LOAD_PROFILE.lock() else { return Self { outermost: false, part: None } };
            match g.as_mut() {
                Some(st) => {
                    st.labels.push(label.to_string());
                    part = Some(st.parts.len());
                    st.parts.push((label.to_string(), super::elapsed_ms(), None));
                    false
                }
                None => {
                    // A load can start before the first tick started the sampler
                    // (command-line map); this hook runs on the game thread, so start it here.
                    let missing = LIVE_SAMPLER.try_lock().is_ok_and(|g| g.is_none());
                    if missing && load_sampler_enabled() {
                        let gt = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
                        LIVE_SAMPLER_INIT.store(true, Relaxed);
                        start_live_sampler(gt);
                    }
                    let lf = crate::loadfix::file_index_stats();
                    *g = Some(LoadProfileState {
                        labels: vec![label.to_string()],
                        parts: Vec::new(),
                        started_ms: super::elapsed_ms(),
                        cpu_start: crate::bench::process_cpu(),
                        gt0: live_counts().into_iter().next().unwrap_or_default(),
                        assets0: lf.assets_opened,
                        opens0: crate::loadfix::open_cost::snapshot(),
                        bytes0: lf.total_bytes_read,
                        suspended0: suspended_ns(),
                    });
                    true
                }
            }
        };
        if outermost {
            crate::loadfix::open_cost::start();
            IN_LOAD_SCOPE.store(true, Relaxed);
            load_gate().set(true);
        }
        Self { outermost, part }
    }
}

/// `load_game_mods=47386ms` per nested scope that ended (empty when none).
fn parts_text(parts: &[(String, u64, Option<u64>)]) -> String {
    parts.iter().filter_map(|(l, _, d)| d.map(|d| format!("{l}={d}ms"))).collect::<Vec<_>>().join(" ")
}

impl Drop for LoadProfileScope {
    fn drop(&mut self) {
        if let Some(i) = self.part {
            if let Ok(mut g) = LOAD_PROFILE.lock() {
                if let Some(p) = g.as_mut().and_then(|st| st.parts.get_mut(i)) {
                    p.2 = Some(super::elapsed_ms().saturating_sub(p.1));
                }
            }
        }
        if !self.outermost {
            return;
        }
        crate::loadfix::open_cost::stop();
        IN_LOAD_SCOPE.store(false, Relaxed);
        sync_gate();
        let Some(st) = LOAD_PROFILE.lock().ok().and_then(|mut g| g.take()) else { return };
        let dur_ms = super::elapsed_ms().saturating_sub(st.started_ms);
        let cpu_delta = crate::bench::process_cpu().saturating_sub(st.cpu_start);
        // Short loads (menu transitions) are not worth a ranked table in the log.
        if dur_ms < 250 {
            return;
        }
        let now = live_counts();
        let empty = Counts::default();
        let gt = now.first().map(|c| c.since(&st.gt0)).unwrap_or_default();
        let rt = if profile_period_ms().is_some() {
            now.get(1).map(|c| c.since(&empty)).unwrap_or_default()
        } else {
            Counts::default()
        };
        let lf = crate::loadfix::file_index_stats();
        let label = st.labels.join("+");
        let top = super::top_k_names(&gt, 25);
        // Deep enough to reach the screen/system under the engine frames (FEngineLoop, UWorld::Tick...).
        let incl = super::top_k_inclusive_names(&gt, 40);
        let chains = super::top_chains(&gt, 8);
        let suspended_ms = suspended_ns().saturating_sub(st.suspended0) / 1_000_000;
        let arr = |v: &[String]| -> String {
            let items: Vec<String> = v.iter().map(|s| format!("\"{}\"", crate::ue::win::json_escape(s))).collect();
            format!("[{}]", items.join(","))
        };
        super::event(
            "load_profile",
            &format!("load profile {label} {dur_ms}ms samples={}", gt.samples),
            &format!(
                "\"label\":\"{}\",\"dur_ms\":{},\"gt_samples\":{},\"rt_samples\":{},\"sampler_suspended_ms\":{},\"assets_opened\":{},\"bytes_read\":{},\"top_gt\":{},\"top_gt_incl\":{},\"gt_chains\":{},\"cpu_100ns\":{}{}",
                crate::ue::win::json_escape(&label),
                dur_ms,
                gt.samples,
                rt.samples,
                suspended_ms,
                lf.assets_opened.saturating_sub(st.assets0),
                lf.total_bytes_read.saturating_sub(st.bytes0),
                arr(&top),
                arr(&incl),
                arr(&chains),
                if st.cpu_start == 0 { 0 } else { cpu_delta },
                super::bench_leaves(&gt, std::env::var_os("ARK_BENCH_LEAVES").is_some_and(|v| v == "1")),
            ),
        );
        crate::log(&format!(
            "diag: LOAD_PROFILE {label} {dur_ms}ms samples={} suspended={}ms assets={} | incl: {} | leaves: {}",
            gt.samples,
            suspended_ms,
            lf.assets_opened.saturating_sub(st.assets0),
            incl.iter().take(6).cloned().collect::<Vec<_>>().join(", "),
            top.iter().take(6).cloned().collect::<Vec<_>>().join(", "),
        ));
        crate::loadfix::open_cost::report(&label, st.opens0);
        let parts = parts_text(&st.parts);
        if !parts.is_empty() {
            crate::log(&format!("diag: LOAD_PARTS {label} {parts}"));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nested_parts_report_their_own_durations() {
        let parts = vec![("load_map:/Game/Maps/TheIsland".to_string(), 10, Some(52_000)), ("load_game_mods".to_string(), 20, Some(47_386)), ("open".to_string(), 30, None)];
        assert_eq!(super::parts_text(&parts), "load_map:/Game/Maps/TheIsland=52000ms load_game_mods=47386ms");
        assert_eq!(super::parts_text(&[]), "");
    }

    #[test]
    fn hitch_gate_opens_on_load_or_freeze() {
        assert!(!super::should_sample(false, 0, 5_000), "no tick recorded yet");
        assert!(!super::should_sample(false, 5_000, 5_050), "a slow frame (20 fps) stays gated off");
        assert!(super::should_sample(false, 5_000, 5_080), "a freeze opens the gate");
        assert!(super::should_sample(true, 5_000, 5_010), "load scope always opens");
    }
}
