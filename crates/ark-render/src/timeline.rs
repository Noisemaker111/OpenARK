//! The play-session timeline the panel's Analytics page draws: every 10 s, the frame rate
//! and frame-time percentiles, which of game thread, render thread and GPU held the
//! frames back, the hottest functions when the sampler runs, disk reads, memory, and
//! where the player stood; plus every map load with its time and disk reads.
//!
//! Built on the diag thread (never the game or render thread) and posted to the panel's
//! `/api/client-timeline` once a minute from a thread of its own; what is still unsent
//! when the game closes is queued in `ark-reports/` for the next launch. Only runs when
//! `ark-telemetry.txt` (from the speedup pack) is next to the DLL.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::diag::{json_escape, top_k_names};
use crate::hooks::{Window, WindowBase};
use crate::sampler::Counts;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessIoCounters(process: *mut core::ffi::c_void, counters: *mut [u64; 6]) -> i32;
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
}

/// Bytes the process has read from files and devices so far.
fn read_bytes() -> u64 {
    let mut c = [0u64; 6];
    if unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut c) } != 0 { c[3] } else { 0 }
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[derive(Default)]
struct Place {
    x: f32,
    y: f32,
    z: f32,
    known: bool,
    player: String,
}

static PLACE: Mutex<Place> = Mutex::new(Place { x: 0.0, y: 0.0, z: 0.0, known: false, player: String::new() });

/// Where the local player stands and their name; from the game thread, twice a second.
pub fn set_place(at: Option<[f32; 3]>, player: Option<&str>) {
    if let Ok(mut p) = PLACE.try_lock() {
        if let Some([x, y, z]) = at {
            (p.x, p.y, p.z, p.known) = (x, y, z, true);
        } else {
            p.known = false;
        }
        if let Some(n) = player.filter(|n| !n.is_empty() && *n != p.player) {
            p.player = n.to_string();
            crate::host::report_player_name(n);
        }
    }
}

struct State {
    base: Option<WindowBase>,
    read: u64,
    hitches: u64,
    prof_ns: u64,
    pending: Vec<String>,
    loads: Vec<String>,
    loading_since: Option<(u64, u64)>,
}

static STATE: Mutex<State> = Mutex::new(State { base: None, read: 0, hitches: 0, prof_ns: 0, pending: Vec::new(), loads: Vec::new(), loading_since: None });

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::in_shootergame()
            && (!crate::bench::is_bench_mode() || crate::has_switch("-arktimeline"))
            && crate::report::telemetry_url("client-timeline").is_some()
    })
}

/// A map started or finished loading (`diag::update_context`).
pub fn on_loading(map: &str, loading: bool) {
    if !enabled() {
        return;
    }
    let Ok(mut st) = STATE.lock() else { return };
    match (loading, st.loading_since) {
        (true, None) => st.loading_since = Some((unix_ms(), read_bytes())),
        (false, Some((t0, r0))) => {
            st.loading_since = None;
            let now = unix_ms();
            let line = format!(
                "{{\"k\":\"load\",\"t\":{now},\"map\":\"{}\",\"secs\":{:.1},\"read_mb\":{:.0}}}",
                json_escape(map),
                (now - t0) as f64 / 1000.0,
                read_bytes().saturating_sub(r0) as f64 / 1e6
            );
            st.loads.push(line);
        }
        _ => {}
    }
}

fn bound_name(w: &Window) -> &'static str {
    let i = (0..3).max_by_key(|&i| w.bound[i]).unwrap_or(0);
    if w.bound[i] == 0 {
        "unknown"
    } else {
        ["game_thread", "render_thread", "gpu"][i]
    }
}

fn arr(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| format!("\"{}\"", json_escape(s))).collect::<Vec<_>>().join(","))
}

/// One 10-second stretch, from the diag thread's heartbeat.
pub fn heartbeat(map: &str, phase: &str, ram_mb: u64, hitches: u64, gt: &Counts, rt: &Counts, prof_ns: u64) {
    if !enabled() {
        return;
    }
    // Symbol names first: the game thread takes this lock at map loads, briefly.
    let tops = if gt.samples + rt.samples > 0 { format!(",\"top_gt\":{},\"top_rt\":{}", arr(&top_k_names(gt, 3)), arr(&top_k_names(rt, 3))) } else { String::new() };
    let Ok(mut st) = STATE.lock() else { return };
    let Some(w) = crate::hooks::window(&mut st.base) else {
        (st.read, st.hitches, st.prof_ns) = (read_bytes(), hitches, prof_ns);
        return;
    };
    let read = read_bytes();
    let read_mb = read.saturating_sub(st.read) as f64 / 1e6;
    let new_hitches = hitches.saturating_sub(st.hitches);
    let prof_us_per_s = prof_ns.saturating_sub(st.prof_ns) as f64 / 1e3 / w.secs.max(0.001);
    (st.read, st.hitches, st.prof_ns) = (read, hitches, prof_ns);
    if w.frames == 0 {
        return;
    }
    let (place, player) = PLACE.lock().map(|p| ((p.known).then(|| format!(",\"x\":{:.0},\"y\":{:.0},\"z\":{:.0}", p.x, p.y, p.z)), p.player.clone())).unwrap_or_default();
    let line = format!(
        "{{\"t\":{},\"s\":{:.1},\"map\":\"{}\",\"phase\":\"{phase}\",\"frames\":{},\"fps\":{:.1},\"p50\":{},\"p95\":{},\"p99\":{},\"max\":{},\
         \"gt\":{:.2},\"rt\":{:.2},\"gpu\":{:.2},\"bound\":\"{}\",\"hitches\":{new_hitches},\"read_mb\":{read_mb:.1},\"ram_mb\":{ram_mb},\
         \"prof_us_per_s\":{prof_us_per_s:.0},\"player\":\"{}\"{}{}}}",
        unix_ms(),
        w.secs,
        json_escape(map),
        w.frames,
        w.frames as f64 / w.secs.max(0.001),
        w.pct[0],
        w.pct[1],
        w.pct[2],
        w.pct[3],
        w.thread_ms[0],
        w.thread_ms[1],
        w.thread_ms[2],
        bound_name(&w),
        json_escape(&player),
        place.unwrap_or_default(),
        tops,
    );
    st.pending.push(line);
    if st.pending.len() >= 6 {
        let body = chunk(&mut st, &player);
        let _ = uploader().try_send(body);
    }
}

fn chunk(st: &mut State, player: &str) -> String {
    let info = crate::report::machine_json();
    let buckets = std::mem::take(&mut st.pending).join(",");
    let loads = std::mem::take(&mut st.loads).join(",");
    format!("{{{info},\"player\":\"{}\",\"buckets\":[{buckets}],\"loads\":[{loads}]}}", json_escape(player))
}

/// The one thread that posts chunks; a chunk that fails waits for the next launch.
fn uploader() -> &'static SyncSender<String> {
    static TX: OnceLock<SyncSender<String>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx): (SyncSender<String>, Receiver<String>) = sync_channel(16);
        let _ = std::thread::Builder::new().name("ark-render-timeline".into()).spawn(move || {
            let Some((url, token)) = crate::report::telemetry_url("client-timeline") else { return };
            for body in rx {
                if crate::host::is_deactivated() {
                    break;
                }
                if crate::report::post_json(&url, &token, body.as_bytes()) {
                    crate::log(&format!("timeline: posted {} B to {url}", body.len()));
                    crate::diag::event("timeline_posted", &format!("{} B", body.len()), "");
                } else {
                    crate::log(&format!("timeline: post failed, queued {} B for next launch", body.len()));
                    crate::diag::event("timeline_failed", "queued for next launch", "");
                    crate::report::queue_pending("timeline", &body);
                }
            }
        });
        tx
    })
}

/// What is left at a clean close goes to `ark-reports/` for the next launch to send.
pub fn finalize() {
    if !enabled() {
        return;
    }
    let Ok(mut st) = STATE.lock() else { return };
    if st.pending.is_empty() && st.loads.is_empty() {
        return;
    }
    let n_buckets = st.pending.len();
    let n_loads = st.loads.len();
    let player = PLACE.lock().map(|p| p.player.clone()).unwrap_or_default();
    let body = chunk(&mut st, &player);
    crate::report::queue_pending("timeline", &body);
    crate::log(&format!("timeline: queued {n_buckets} bucket(s) and {n_loads} load(s) for next launch"));
}
