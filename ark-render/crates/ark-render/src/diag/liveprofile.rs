//! On-demand game-thread profile of normal play (a menu, a fight, a base), switched on and
//! off while the game runs: `OpenARK.exe game console "arkprofile start engrams 20"` profiles
//! 20 s and stops by itself (wait on its `LIVE_FRAMES` log line); without seconds it runs
//! until `OpenARK.exe game console "arkprofile stop"`.
//!
//! `start` opens the same load-gated 500 Hz game-thread sampler a map load uses
//! (`LoadProfileScope`, label `live:<name>`), so nothing is sampled until someone asks and
//! `-arkprofile` (which also turns on the RHI hooks) is not needed. `stop` emits the usual
//! `load_profile` event + `LOAD_PROFILE` line (read with `openark load-profile --map live:`)
//! plus one `LIVE_FRAMES` line and `live_frames` event with the frame numbers for exactly
//! that stretch (frames, fps, p50/p95/p99/max ms, average game/render/GPU ms, frames over
//! 100 ms), so a before/after is two console calls on the same screen.
//!
//! The `arkprofile` words never reach ARK's console (it would print "Command not recognized").
//!
//! Slow stretches profile themselves: when two 1 s windows in a row run under 20 fps in a
//! world (not loading), `tick` starts a 10 s `slow:<screen>` profile (at most one per 2 min).
//! So "the engrams tab is laggy" arrives with the ranked game-thread table and frame numbers
//! for that screen in the player's own log, without anyone running a command. The sampler
//! (about 2% of the game thread) only runs during those stretches.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::loadprofile::LoadProfileScope;

struct Live {
    label: String,
    cpu_100ns: u64,
    scope: Option<LoadProfileScope>,
    base: Option<crate::hooks::WindowBase>,
    /// `elapsed_ms` at which `tick` stops it (`arkprofile start <name> <secs>`).
    until_ms: Option<u64>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// What one console line asks of the live profiler. Pure, so the grammar is tested.
#[derive(Debug, PartialEq, Eq)]
pub enum LiveCmd {
    Start(String, Option<u32>),
    Frames(String, Option<u32>),
    Stop,
    Status,
}

/// `arkprofile start [name] [secs]`, `arkprofile stop`, `arkprofile` (status); anything else
/// is not ours. Names keep letters, digits, `-`, `_`, `.` (default `live`); secs 1-600.
pub fn parse(command: &str) -> Option<LiveCmd> {
    let mut words = command.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("arkprofile") {
        return None;
    }
    Some(match words.next().map(str::to_ascii_lowercase).as_deref() {
        Some(mode @ ("start" | "frames")) => {
            let name: String = words.next().unwrap_or("live").chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).take(48).collect();
            let secs = words.next().and_then(|w| w.parse::<u32>().ok()).filter(|s| (1..=600).contains(s));
            let name = if name.is_empty() { "live".into() } else { name };
            if mode == "frames" { LiveCmd::Frames(name, secs) } else { LiveCmd::Start(name, secs) }
        }
        Some("stop") => LiveCmd::Stop,
        _ => LiveCmd::Status,
    })
}

/// Runs an `arkprofile` console line on the game thread; `None` when the line is not ours.
pub fn console(command: &str) -> Option<String> {
    let cmd = parse(command)?;
    let sample = !matches!(cmd, LiveCmd::Frames(..));
    let Ok(mut g) = LIVE.lock() else { return Some("arkprofile: busy".into()) };
    Some(match cmd {
        LiveCmd::Start(name, secs) | LiveCmd::Frames(name, secs) => {
            if let Some(l) = g.as_ref() {
                return Some(format!("arkprofile: already profiling '{}'; `arkprofile stop` first", l.label));
            }
            let label = format!("live:{name}");
            *g = Some(begin(&label, secs, sample));
            if !sample {
                return Some(format!("arkprofile: counting frames for {label} without stack sampling"));
            }
            match secs {
                Some(s) => format!("arkprofile: profiling {label} for {s} s (500 Hz game thread); wait for `diag: LIVE_FRAMES {label}` in ark-render.log"),
                None => format!("arkprofile: profiling {label} (500 Hz game thread); `arkprofile stop` writes the table"),
            }
        }
        LiveCmd::Stop => match g.take() {
            Some(l) => finish(l),
            None => "arkprofile: not profiling; `arkprofile start <name> [secs]`".into(),
        },
        LiveCmd::Status => match g.as_ref() {
            Some(l) => format!("arkprofile: profiling {}", l.label),
            None => "arkprofile: idle (`arkprofile start <name>`, `arkprofile stop`)".into(),
        },
    })
}

/// Opens the sampler scope and the frame window for `label`.
fn begin(label: &str, secs: Option<u32>, sample: bool) -> Live {
    // A timed walk must not wake the stack sampler or mark gameplay as a load.
    let scope = sample.then(|| LoadProfileScope::enter(label));
    crate::log(&format!("diag: LIVE_PROFILE start {label}"));
    let until_ms = secs.map(|s| super::elapsed_ms() + u64::from(s) * 1000);
    let mut base = None;
    let _ = crate::hooks::window(&mut base);
    let cpu_100ns = crate::bench::process_cpu();
    Live { label: label.to_string(), cpu_100ns, scope, base, until_ms }
}

/// A frame at or over this is "slow" (under 20 fps).
const SLOW_FRAME_MS: u64 = 50;
/// Length of one slow-detection window, and how many slow windows in a row start a profile.
const WINDOW_MS: u64 = 1_000;
const SLOW_WINDOWS: u32 = 2;
/// How long an automatic profile runs, and the quiet time after one before the next.
const AUTO_SECS: u32 = 10;
const AUTO_GAP_MS: u64 = 120_000;

static WIN_FRAMES: AtomicU64 = AtomicU64::new(0);
static WIN_SLOW: AtomicU64 = AtomicU64::new(0);

/// Render thread, every frame (`diag::record_frame`): counts frames and slow frames.
pub fn on_frame(frame_ms: u64) {
    WIN_FRAMES.fetch_add(1, Relaxed);
    if frame_ms >= SLOW_FRAME_MS {
        WIN_SLOW.fetch_add(1, Relaxed);
    }
}

/// Whether one window was a slow stretch: most frames slow, or almost no frames at all
/// (a single multi-second freeze is a hitch, already reported with its own line).
pub fn slow_window(frames: u64, slow: u64) -> bool {
    frames >= 3 && slow * 10 >= frames * 8
}

struct Auto {
    window_at: u64,
    slow_run: u32,
    last_auto: Option<u64>,
}

static AUTO: Mutex<Auto> = Mutex::new(Auto { window_at: 0, slow_run: 0, last_auto: None });

/// Pure: after a window closes, whether to start an automatic profile now.
pub fn auto_due(slow_run: u32, in_world: bool, loading: bool, busy: bool, now_ms: u64, last_auto: Option<u64>) -> bool {
    slow_run >= SLOW_WINDOWS && in_world && !loading && !busy && last_auto.is_none_or(|t| now_ms.saturating_sub(t) >= AUTO_GAP_MS)
}

/// Game thread, every tick: ends a timed profile once its seconds are up, and starts a
/// `slow:<screen>` profile when the game has been running under 20 fps for 2 s.
pub fn tick() {
    let Ok(mut g) = LIVE.try_lock() else { return };
    let now = super::elapsed_ms();
    if g.as_ref().and_then(|l| l.until_ms).is_some_and(|t| now >= t) {
        if let Some(l) = g.take() {
            finish(l);
        }
    }
    let Ok(mut a) = AUTO.try_lock() else { return };
    if now.saturating_sub(a.window_at) < WINDOW_MS {
        return;
    }
    a.window_at = now;
    let (frames, slow) = (WIN_FRAMES.swap(0, Relaxed), WIN_SLOW.swap(0, Relaxed));
    a.slow_run = if slow_window(frames, slow) { a.slow_run + 1 } else { 0 };
    let in_world = super::IN_WORLD.load(Relaxed);
    let loading = super::IS_LOADING.load(Relaxed);
    if auto_due(a.slow_run, in_world, loading, g.is_some(), now, a.last_auto) {
        a.last_auto = Some(now);
        a.slow_run = 0;
        let label = format!("slow:{}", crate::agent::events::current_screen().unwrap_or_else(|| "unknown".into()));
        *g = Some(begin(&label, Some(AUTO_SECS), true));
    }
}

/// Closes the sampler scope (emits the `LOAD_PROFILE` table) and logs the stretch's frames.
fn finish(mut l: Live) -> String {
    let end_cpu = crate::bench::process_cpu();
    let w = crate::hooks::window(&mut l.base);
    drop(l.scope);
    let line = match &w {
        Some(w) => frames_line(&l.label, w),
        None => format!("{} no frames", l.label),
    };
    crate::log(&format!("diag: LIVE_FRAMES {line}"));
    if let Some(w) = &w {
        let mut fields = frames_json(&l.label, w);
        if l.cpu_100ns != 0 && end_cpu > l.cpu_100ns {
            fields.push_str(&format!(",\"cpu_100ns\":{}", end_cpu - l.cpu_100ns));
        }
        super::event("live_frames", &format!("live profile {line}"), &fields);
    }
    format!("arkprofile: {line} (table: `openark load-profile --map {}`)", l.label)
}

fn fps(w: &crate::hooks::Window) -> f64 {
    if w.secs > 0.0 { w.frames as f64 / w.secs } else { 0.0 }
}

fn frames_line(label: &str, w: &crate::hooks::Window) -> String {
    format!(
        "{label} {:.1}s frames={} fps={:.1} p50={}ms p95={}ms p99={}ms max={}ms gt={:.1}ms rt={:.1}ms gpu={:.1}ms over100ms={}",
        w.secs,
        w.frames,
        fps(w),
        w.pct[0],
        w.pct[1],
        w.pct[2],
        w.pct[3],
        w.thread_ms[0],
        w.thread_ms[1],
        w.thread_ms[2],
        w.pacing.hitches_100ms,
    )
}

fn frames_json(label: &str, w: &crate::hooks::Window) -> String {
    format!(
        "\"label\":\"{}\",\"secs\":{:.2},\"frames\":{},\"fps\":{:.2},\"p50_ms\":{},\"p95_ms\":{},\"p99_ms\":{},\"max_ms\":{},\"gt_ms\":{:.2},\"rt_ms\":{:.2},\"gpu_ms\":{:.2},\"over_100ms\":{}",
        crate::ue::win::json_escape(label),
        w.secs,
        w.frames,
        fps(w),
        w.pct[0],
        w.pct[1],
        w.pct[2],
        w.pct[3],
        w.thread_ms[0],
        w.thread_ms[1],
        w.thread_ms[2],
        w.pacing.hitches_100ms,
    )
}

#[cfg(test)]
mod tests {
    use super::{LiveCmd, parse};

    #[test]
    fn grammar() {
        assert_eq!(parse("arkprofile frames walk 15"), Some(LiveCmd::Frames("walk".into(), Some(15))));
        assert_eq!(parse("arkprofile frames walk"), Some(LiveCmd::Frames("walk".into(), None)));
        assert_eq!(parse("arkprofile start engrams"), Some(LiveCmd::Start("engrams".into(), None)));
        assert_eq!(parse("arkprofile start engrams 20"), Some(LiveCmd::Start("engrams".into(), Some(20))));
        assert_eq!(parse("arkprofile start engrams 0"), Some(LiveCmd::Start("engrams".into(), None)));
        assert_eq!(parse("arkprofile start engrams 9999"), Some(LiveCmd::Start("engrams".into(), None)));
        assert_eq!(parse("ArkProfile START"), Some(LiveCmd::Start("live".into(), None)));
        assert_eq!(parse("arkprofile start a/b c"), Some(LiveCmd::Start("ab".into(), None)));
        assert_eq!(parse("arkprofile stop"), Some(LiveCmd::Stop));
        assert_eq!(parse("arkprofile"), Some(LiveCmd::Status));
        assert_eq!(parse("stat fps"), None);
        assert_eq!(parse("arkprofiler start"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn slow_stretch_starts_one_profile_per_gap() {
        use super::{auto_due, slow_window};
        // 6 frames of 150 ms in a second: slow. 60 smooth frames, or 10 slow out of 60: not.
        assert!(slow_window(6, 6));
        assert!(slow_window(10, 8));
        assert!(!slow_window(60, 10));
        assert!(!slow_window(60, 0));
        // One frozen 2 s frame is a hitch, not a stretch.
        assert!(!slow_window(1, 1));
        assert!(!slow_window(0, 0));
        assert!(auto_due(2, true, false, false, 300_000, None));
        assert!(!auto_due(1, true, false, false, 300_000, None), "one slow second is not enough");
        assert!(!auto_due(2, false, false, false, 300_000, None), "menus and loads are not profiled");
        assert!(!auto_due(2, true, true, false, 300_000, None));
        assert!(!auto_due(2, true, false, true, 300_000, None), "a running profile is not replaced");
        assert!(!auto_due(2, true, false, false, 300_000, Some(250_000)), "2 min gap");
        assert!(auto_due(2, true, false, false, 300_000, Some(180_000)));
    }
}
