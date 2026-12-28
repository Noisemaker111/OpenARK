//! Opt-in diagnostics: with the player's consent, OpenARK sends crashes (named frames), join
//! failures, hitch summaries and Tiny stream stats to the cluster panel so problems can be fixed
//! without asking for logs. Default OFF; one switch in App Home ("Send diagnostics") or
//! `OpenARK.exe diagnostics on|off|status|send-now`.
//!
//! Flow: [`collect`] reads what is new in each install's diag log and `Saved/Logs` since the last
//! run (never anything from before opt-in), [`queue::DiagState`] batches events into reports and
//! rate-limits sends (1 attempt/min, 24 reports/day, 16 queued), and [`send_queued`] POSTs them to
//! `ark_contracts::diag_report::INGEST_URL` from the app, never from the game process. Every text
//! field is scrubbed (`ark_contracts::diag_report::scrub`) with this PC's user name, PC name and
//! Steam account/persona names added; the panel scrubs again before storing.
//! Agents read reports with `openark diag-reports` (`tools/diag-reports.ts`).

pub mod api;
pub mod collect;
pub mod queue;

use crate::game::Game;
use crate::patcher::{installed_win64, PatcherConfig};
use ark_contracts::diag_report::{scrub::Scrubber, DiagEvent, DiagReport, SCHEMA};
use queue::DiagState;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Background cadence in the app: first look 1 s after start, poll every 5 s for urgent events
/// (switch-on, crash, error, freeze, stuck stage), routine sends every 60 s while something
/// changed, nothing when idle.
pub const FIRST_COLLECT: Duration = Duration::from_secs(1);
pub const POLL_EVERY: Duration = Duration::from_secs(5);
pub const COLLECT_EVERY: Duration = Duration::from_secs(60);
const SEND_TIMEOUT_SECS: u64 = 10;
/// How far an eventless log may grow before its cursor is saved.
const SAVE_CURSOR_EVERY: u64 = 64 * 1024;

static WAKE: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();

fn wake_pair() -> &'static (Mutex<u64>, Condvar) {
    WAKE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// Wake the background diagnostics thread immediately (called on switch-on, app errors, freezes).
pub fn wake_background() {
    let (lock, cv) = wake_pair();
    if let Ok(mut seq) = lock.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

fn state_path() -> Option<PathBuf> {
    Some(crate::app_data_dir()?.join("diagnostics.json"))
}

pub fn load() -> DiagState {
    state_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(st: &DiagState) -> Result<(), String> {
    let path = state_path().ok_or("LOCALAPPDATA is not set.")?;
    let dir = path.parent().expect("has parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not save diagnostics settings: {e}"))?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(st).unwrap_or_default())
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("Could not save diagnostics settings: {e}"))
}

pub fn enabled() -> bool {
    load().enabled
}

pub fn now_unix() -> u64 {
    collect::unix(SystemTime::now())
}

/// `dr-` + 16 hex from the OS-seeded std hasher (no machine or account data in it).
fn new_install_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    format!("dr-{:016x}", h.finish())
}

/// One OpenARK install of ARK on this PC whose logs may be reported.
#[derive(Debug, Clone)]
pub struct Install {
    pub win64: PathBuf,
    /// `tiny` or `full`.
    pub mode: &'static str,
}

pub fn installs(cfg: &PatcherConfig, game: Game) -> Vec<Install> {
    let (tiny, full) = installed_win64(cfg, game);
    let mut out = Vec::new();
    if let Some(win64) = tiny {
        out.push(Install { win64, mode: "tiny" });
    }
    if let Some(win64) = full.filter(|w| out.iter().all(|i: &Install| &i.win64 != w)) {
        out.push(Install { win64, mode: "full" });
    }
    out
}

fn key(win64: &Path) -> String {
    win64.to_string_lossy().to_ascii_lowercase()
}

/// Opt in: make the install id and start every cursor at "now" so only future events count.
pub fn turn_on(st: &mut DiagState, installs: &[Install], now: u64) {
    if !ark_contracts::diag_report::valid_install_id(&st.install_id) {
        st.install_id = new_install_id();
    }
    st.enabled = true;
    st.app_log_cursor = Some(crate::app_crash::log_len());
    for i in installs {
        st.cursors.insert(key(&i.win64), collect::diag_len(&i.win64));
        st.crash_after.insert(key(&i.win64), now);
    }
}

/// Immediate `app_step` (`switch_on`) report sent as soon as the player turns diagnostics on.
pub fn switch_on_report(st: &DiagState, now: u64, scrubber: &Scrubber) -> DiagReport {
    let mut ev = DiagEvent::new("app_step", now, format!("Diagnostics enabled (app {})", crate::releases::VERSION));
    ev.detail = Some("switch_on".into());
    let mut report = DiagReport {
        schema: SCHEMA,
        source: "client".into(),
        install_id: st.install_id.clone(),
        app_version: crate::releases::VERSION.to_string(),
        payload_version: None,
        payload_sha: None,
        mode: "app".into(),
        sent_at: now,
        events: vec![ev],
    };
    report.sanitize(scrubber);
    report
}

/// App Home "Send diagnostics" switch: flip consent; returns the new state and the line to show.
pub fn toggle(cfg: &PatcherConfig, game: Game) -> Result<(bool, &'static str), String> {
    let mut st = load();
    if st.enabled {
        st.turn_off();
        save(&st)?;
    } else {
        let now = now_unix();
        turn_on(&mut st, &installs(cfg, game), now);
        let scrubber = local_scrubber(cfg);
        st.enqueue(switch_on_report(&st, now, &scrubber));
        save(&st)?;
        wake_background();
    }
    Ok(if st.enabled {
        (true, "Diagnostics on: app steps, crashes, freezes, join stages, mods, hitches and stream stats are sent without names, ids, IPs or passwords.")
    } else {
        (false, "Diagnostics off. Nothing is collected or sent.")
    })
}

/// Names that must never appear in a report from this PC.
pub fn local_scrubber(cfg: &PatcherConfig) -> Scrubber {
    let mut names: Vec<String> = ["USERNAME", "COMPUTERNAME", "USERDOMAIN"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .collect();
    if let Some(root) = crate::steam::resolve_steam_root(cfg.steam_root_override.as_deref()) {
        names.extend(steam_login_names(&std::fs::read_to_string(root.join("config").join("loginusers.vdf")).unwrap_or_default()));
    }
    Scrubber::new(names)
}

/// `AccountName` / `PersonaName` values from Steam's `loginusers.vdf`.
pub fn steam_login_names(vdf: &str) -> Vec<String> {
    vdf.lines()
        .filter_map(|l| {
            let parts: Vec<&str> = l.split('"').collect();
            // `\t\t"PersonaName"\t\t"Jon"` -> ["\t\t", "PersonaName", "\t\t", "Jon", ""]
            (parts.len() >= 4 && matches!(parts[1].to_ascii_lowercase().as_str(), "accountname" | "personaname"))
                .then(|| parts[3].to_string())
        })
        .filter(|n| !n.trim().is_empty())
        .collect()
}

fn payload_sha(win64: &Path, version: Option<u64>) -> Option<String> {
    let v = version.or_else(|| crate::api::paths::active_payload_version(win64))?;
    let raw = std::fs::read(win64.join("ark-payload").join(format!("payload-v{v}.manifest.json"))).ok()?;
    serde_json::from_slice::<serde_json::Value>(&raw).ok()?["sha256"].as_str().map(str::to_ascii_lowercase)
}

/// Read what is new for every install (plus stuck-stage alerts while ARK runs), queue one
/// scrubbed report per install that has events. With `advance == false` the cursors stay put.
pub fn collect_into(st: &mut DiagState, installs: &[Install], scrubber: &Scrubber, now: SystemTime, advance: bool) -> Vec<DiagReport> {
    collect_into_with_running(st, installs, scrubber, now, advance, crate::steam::process_running("ShooterGame.exe"))
}

pub fn collect_into_with_running(
    st: &mut DiagState,
    installs: &[Install],
    scrubber: &Scrubber,
    now: SystemTime,
    advance: bool,
    ark_running: bool,
) -> Vec<DiagReport> {
    let t = collect::unix(now);
    let mut built = Vec::new();
    for inst in installs {
        let k = key(&inst.win64);
        let cursor = st.cursors.get(&k).copied().unwrap_or_else(|| collect::diag_len(&inst.win64));
        let (lines, next) = collect::read_new_diag(&inst.win64, cursor);
        let mut watch = st.stage_state.get(&k).cloned().unwrap_or_default();
        let mut w = collect::Window::default();
        w.seed_from_watch(&watch);
        w.feed(&lines, t);
        w.update_watch(&mut watch);
        let mut w = w.finish(t);
        w.events.extend(collect::check_stuck(&mut watch, ark_running, t));
        let after = st.crash_after.get(&k).copied().unwrap_or(t);
        let mut crash_at = after;
        if let Some((mut ev, at)) = collect::new_crash(&inst.win64, after, w.exe_base, now) {
            ev.map = w.map.clone();
            w.events.insert(0, ev);
            crash_at = at;
        }
        if advance {
            st.cursors.insert(k.clone(), next);
            st.crash_after.insert(k.clone(), crash_at);
            st.stage_state.insert(k, watch);
        }
        if w.events.is_empty() {
            continue;
        }
        w.events.sort_by_key(|e| e.at);
        let version = w.payload_version.or_else(|| crate::api::paths::active_payload_version(&inst.win64));
        let mut report = DiagReport {
            schema: SCHEMA,
            source: "client".into(),
            install_id: st.install_id.clone(),
            app_version: crate::releases::VERSION.to_string(),
            payload_version: version,
            payload_sha: payload_sha(&inst.win64, version),
            mode: inst.mode.to_string(),
            sent_at: t,
            events: w.events,
        };
        report.sanitize(scrubber);
        built.push(report);
    }
    built
}

/// Read new `app.log` lines (steps, UI errors, freezes) into one scrubbed `mode = "app"` report.
pub fn collect_app_log(st: &mut DiagState, app_log: &Path, scrubber: &Scrubber, now: u64, advance: bool) -> Option<DiagReport> {
    let cursor = match st.app_log_cursor {
        Some(c) => c,
        None => {
            let eof = std::fs::metadata(app_log).map(|m| m.len()).unwrap_or(0);
            if advance {
                st.app_log_cursor = Some(eof);
            }
            return None;
        }
    };
    let (events, next) = collect::read_new_app_log(app_log, cursor, now);
    if advance {
        st.app_log_cursor = Some(next);
    }
    if events.is_empty() {
        return None;
    }
    let mut report = DiagReport {
        schema: SCHEMA,
        source: "client".into(),
        install_id: st.install_id.clone(),
        app_version: crate::releases::VERSION.to_string(),
        payload_version: None,
        payload_sha: None,
        mode: "app".into(),
        sent_at: now,
        events,
    };
    report.sanitize(scrubber);
    Some(report)
}

/// POST the queue within the rate limits. Returns how many reports went.
pub fn send_queued(st: &mut DiagState, now: u64) -> Result<usize, String> {
    let url = ingest_url();
    send_queued_to(st, now, &url)
}

/// POST the queue to an explicit URL (used by [`send_queued`] and local mock-HTTP tests).
pub fn send_queued_to(st: &mut DiagState, now: u64, url: &str) -> Result<usize, String> {
    let budget = st.send_budget(now);
    if budget == 0 {
        return Ok(0);
    }
    let mut sent = 0;
    let mut error = None;
    for r in st.queue.iter().take(budget) {
        let mut r = r.clone();
        r.sent_at = now;
        match post_to(&r, url) {
            Ok(()) => sent += 1,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    st.record_attempt(sent, error.clone(), now);
    match error {
        Some(e) if sent == 0 => Err(e),
        _ => Ok(sent),
    }
}

pub fn ingest_url() -> String {
    std::env::var("OPENARK_DIAG_URL").unwrap_or_else(|_| ark_contracts::diag_report::INGEST_URL.to_string())
}

#[cfg(windows)]
pub fn post_to(r: &DiagReport, url: &str) -> Result<(), String> {
    let body = serde_json::to_vec(r).map_err(|e| e.to_string())?;
    let local_http = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(!local_http)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(SEND_TIMEOUT_SECS)))
        .build()
        .into();
    let resp = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(&body[..])
        .map_err(|e| format!("Could not reach {url}: {e}"))?;
    match resp.status().as_u16() {
        200..=299 => Ok(()),
        code => Err(format!("{url} answered {code}")),
    }
}

#[cfg(not(windows))]
pub fn post_to(_: &DiagReport, _: &str) -> Result<(), String> {
    Err("Sending diagnostics needs the Windows app.".into())
}

/// One collect + send pass while opted in. Never blocks the game: the app calls this off the
/// UI thread, and it gives up after [`SEND_TIMEOUT_SECS`] per report. Sends nothing when idle.
pub fn run_once(insts: &[Install], scrubber: &Scrubber) -> Result<usize, String> {
    let mut st = load();
    if !st.enabled {
        return Ok(0);
    }
    let now_sys = SystemTime::now();
    let now = collect::unix(now_sys);
    let read_before: u64 = st.cursors.values().sum();
    let mut built = collect_into(&mut st, insts, scrubber, now_sys, true);
    let read_far = st.cursors.values().sum::<u64>().abs_diff(read_before) >= SAVE_CURSOR_EVERY;
    if let Some(log_path) = crate::app_crash::log_path() {
        if let Some(r) = collect_app_log(&mut st, &log_path, scrubber, now, true) {
            built.push(r);
        }
    }
    if let Some(c) = crate::app_crash::take_pending() {
        built.push(app_crash_report(&st, &c, scrubber));
    }
    let collected = !built.is_empty();
    for r in built {
        st.enqueue(r);
    }
    let will_send = st.send_budget(now) > 0;
    let res = if will_send { send_queued(&mut st, now) } else { Ok(0) };
    // Nothing to write when idle. A log that grew without an event still moves the cursor on, or every
    // pass would read it all again.
    if (collected || will_send || read_far) && load().enabled {
        save(&st)?;
    }
    res
}

/// The app's own crash (`crate::app_crash`) as a `crash` event: OpenARK.exe, not the game.
pub fn app_crash_report(st: &DiagState, c: &crate::app_crash::AppCrash, scrubber: &Scrubber) -> DiagReport {
    let mut ev = DiagEvent::new("crash", c.at, format!("OpenARK app {} {}", c.version, c.message));
    ev.detail = Some(if c.kind == "panic" { "app_panic".into() } else { format!("app {}", c.kind) });
    ev.frames = c.frames.iter().cloned().chain(c.trail.iter().rev().take(12).map(|t| format!("trail: {t}"))).collect();
    let mut report = DiagReport {
        schema: SCHEMA,
        source: "client".into(),
        install_id: st.install_id.clone(),
        app_version: c.version.clone(),
        payload_version: None,
        payload_sha: None,
        mode: "app".into(),
        sent_at: c.at,
        events: vec![ev],
    };
    report.sanitize(scrubber);
    report
}

/// App background thread: polls every 5 s (or immediately on switch-on, errors, freezes) while
/// the switch is on. Urgent reports go out at once; routine activity batches every 60 s; nothing
/// is sent when idle. Where ARK is gets looked up at the start and again on a wake, never per poll.
pub fn spawn_background(cfg: PatcherConfig, game: Game) {
    let _ = std::thread::Builder::new().name("openark-diagnostics".into()).spawn(move || {
        let pending = crate::app_crash::crash_path().is_some_and(|p| p.exists());
        let (lock, cv) = wake_pair();
        let mut seq = lock.lock().map(|g| *g).unwrap_or(0);
        if !pending {
            if let Ok(guard) = lock.lock() {
                if *guard == seq {
                    let (g, _) = cv.wait_timeout(guard, FIRST_COLLECT).unwrap_or_else(|e| e.into_inner());
                    seq = *g;
                }
            }
        }
        let mut looked_at = seq;
        let mut insts = installs(&cfg, game);
        let mut scrubber = local_scrubber(&cfg);
        loop {
            if looked_at != seq {
                looked_at = seq;
                insts = installs(&cfg, game);
                scrubber = local_scrubber(&cfg);
            }
            let _ = run_once(&insts, &scrubber);
            if let Ok(guard) = lock.lock() {
                if *guard == seq {
                    let (g, _) = cv.wait_timeout(guard, POLL_EVERY).unwrap_or_else(|e| e.into_inner());
                    seq = *g;
                } else {
                    seq = *guard;
                }
            } else {
                std::thread::sleep(POLL_EVERY);
            }
        }
    });
}

#[cfg(test)]
mod tests;
