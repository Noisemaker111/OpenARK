//! Load-gated sampling of ARK's synchronous Browse/LoadMap/LoadGameMods loads.
//!
//! The live `SuspendThread` sampler (`crate::sampler`) normally starts from a game
//! tick and would never see inside a load: the hitch IS the load, and no tick returns
//! until it ends. This module keeps a game-thread sampler running for the session but
//! gated (`load_gate` in `super`): while the gate is closed its thread only waits on
//! its timer and suspends nobody, so normal play pays nothing. `LoadProfileScope`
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

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use crate::sampler::{Counts, Sampler};

fn load_gate() -> &'static Arc<AtomicBool> {
    static GATE: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

pub fn close_gate() {
    load_gate().store(false, Relaxed);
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

/// Starts the live sampler once, from the game thread (`gt` = its thread id, counts[0]).
/// `-arkprofile`: game + render threads, ungated. Otherwise: game thread only, gated on
/// `load_gate()` at 2 ms (500 Hz during a load; while gated off it only waits on its timer).
pub fn start_live_sampler(gt: u32) {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let size = unsafe { crate::ue::pe_image_size(base) } as u64;
    let mut ids = vec![gt];
    let ungated = profile_period_ms();
    if ungated.is_some() {
        if let Some(r) = s.rva("?GRenderThreadId@@3IA") {
            // Plain u32 global read through the toolkit (new files carry no ptr casts).
            let rt = game_toolkit::ptr::GamePtr::<u32>::new(base + r as usize).and_then(|p| p.read_at(0)).unwrap_or(0);
            if rt != 0 && rt != gt {
                ids.push(rt);
            }
        }
    }
    let (period, gate) = match ungated {
        Some(p) => (p, None),
        None => (2, Some(load_gate().clone())),
    };
    if let Some(sampler) = Sampler::start_gated(&ids, base as u64, base as u64 + size, period, gate) {
        let prev = sampler.counts();
        if let Ok(mut g) = LIVE_SAMPLER.lock() {
            *g = Some(LiveSampler { sampler, prev });
        }
        crate::log(&format!(
            "diag: live {}Hz PDB profiler active ({} thread(s), {})",
            1000 / period,
            ids.len(),
            if ungated.is_some() { "ungated -arkprofile" } else { "gated to map loads" }
        ));
    }
}

/// Tick entry: start the sampler once when profiling is wanted. Bench mode keeps its
/// own sampler unless `-arktimeline` asks for this one too.
pub fn maybe_start_from_tick() {
    if !crate::in_shootergame() || !(profile_period_ms().is_some() || load_sampler_enabled()) {
        return;
    }
    if crate::bench::is_bench_mode() && !crate::has_switch("-arktimeline") {
        return;
    }
    if LIVE_SAMPLER_INIT.swap(true, Relaxed) {
        return;
    }
    let gt = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    start_live_sampler(gt);
}

fn live_counts() -> Vec<Counts> {
    LIVE_SAMPLER.try_lock().ok().and_then(|g| g.as_ref().map(|s| s.sampler.counts())).unwrap_or_default()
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
    close_gate();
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
    gt0: Counts,
    assets0: u64,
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
                        gt0: live_counts().into_iter().next().unwrap_or_default(),
                        assets0: lf.assets_opened,
                        bytes0: lf.total_bytes_read,
                        suspended0: suspended_ns(),
                    });
                    true
                }
            }
        };
        if outermost {
            load_gate().store(true, Relaxed);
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
        close_gate();
        let Some(st) = LOAD_PROFILE.lock().ok().and_then(|mut g| g.take()) else { return };
        let dur_ms = super::elapsed_ms().saturating_sub(st.started_ms);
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
                "\"label\":\"{}\",\"dur_ms\":{},\"gt_samples\":{},\"rt_samples\":{},\"sampler_suspended_ms\":{},\"assets_opened\":{},\"bytes_read\":{},\"top_gt\":{},\"top_gt_incl\":{},\"gt_chains\":{}",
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
}
