//! A map whose server mounted or removed a mod live hands over once, by itself, to a server that
//! boots with exactly those mods (`ark serve` checks every 10 s; `ark boot-mods` shows or runs it).
//!
//! A live mount (livemods) loads a mod's content, items and engrams into the running server, and
//! every client mounts it too, but ARK runs a mod's world init only in a server that boots with it:
//! `PrimalGameData::ServerExtraWorldSingletonActorClasses` (Shiny! Dinos' `ShinyCCA`, which its
//! tracker reads), NPC spawn container additions, and anything else `InitGame` sets up. TheIsland,
//! Dec 14 2026: Shiny was mounted live at 09:48, the process kept running from 00:45 with 7 mods on
//! its command line, and the tracker found nothing until a handover at 11:35.
//!
//! The handover is the website's restart (`switch::run`): players move to the new server, nothing
//! is lost. It starts once the live change is done (no player still downloading or catching up),
//! has held for [`SETTLE`], and only when the next boot carries exactly what the server runs live.
//! One that does not bring the command line in line is not repeated; a failed one is retried
//! [`MAX_ATTEMPTS`] times, [`RETRY_GAP`] apart.
use crate::config::Config;
use crate::handover::switch::{self, Site};
use crate::mods::{read_receipt, started_with};
use crate::util::read_live_pid;
use ark_contracts::paths::{CHILD_PID, LIVE_MODS_JSON, LIVE_MODS_TXT};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Automatic background handovers are permanently disabled (Dec 22 incident: removing a mod
/// live triggered an unsolicited handover that froze Jon's client, forced a 14 s rejoin, and
/// dismounted them mid-flight). The live mod list is already canonical; the saved list becomes
/// the boot list on the next natural server start.
pub const AUTO_HANDOVER_ENABLED: bool = false;

/// How long a finished live change holds before an explicit handover starts (clients finish mounting,
/// the post-mount item conversion runs).
pub const SETTLE: Duration = Duration::from_secs(20);
pub const RETRY_GAP: Duration = Duration::from_secs(600);
pub const MAX_ATTEMPTS: u32 = 3;
pub const CHECK_EVERY: Duration = Duration::from_secs(10);
/// How long a handover waits for the moved players to be back before comparing their state.
const PLAYERS_WAIT: Duration = Duration::from_secs(120);

/// What a running server's mods mean for its next boot.
#[derive(Debug, Clone, PartialEq)]
pub enum BootMods {
    /// It booted with the mods it should run.
    Current,
    /// The live change is still going.
    Wait(String),
    /// It runs live what the next boot carries, but booted without it.
    HandOver { booted: Vec<String>, next: Vec<String> },
    /// The next boot differs, but the running server has not applied that live (refused, failed,
    /// needs a restart): the Mods page names it; a handover is the owner's call.
    NotLive(String),
}

impl std::fmt::Display for BootMods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BootMods::Current => write!(f, "booted with its mods"),
            BootMods::Wait(why) => write!(f, "waiting ({why})"),
            BootMods::HandOver { booted, next } => write!(f, "hand over: booted [{}], runs [{}] live", booted.join(","), next.join(",")),
            BootMods::NotLive(why) => write!(f, "not live ({why})"),
        }
    }
}

fn same_set(a: &[String], b: &[String]) -> bool {
    a.iter().all(|x| b.contains(x)) && b.iter().all(|x| a.contains(x))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// `booted`: the process's `ActiveMods`; `receipt`: its `live-mods.json` (this boot's, else
/// `None`); `next`: the `ActiveMods` a handover boots with.
pub fn plan(booted: &[String], receipt: Option<&Value>, next: &[String]) -> BootMods {
    if same_set(booted, next) {
        return BootMods::Current;
    }
    let Some(r) = receipt else { return BootMods::NotLive("no live-mods receipt from this server process".into()) };
    match r["phase"].as_str().unwrap_or("") {
        "done" => {}
        p @ ("server downloading" | "players downloading" | "mounting" | "disabling") => return BootMods::Wait(format!("live mods: {p}")),
        "" => return BootMods::NotLive("live mods: no phase".into()),
        p => return BootMods::NotLive(format!("live mods: {p}")),
    }
    let running = strings(&r["mods"]);
    let not_mounted: Vec<&str> = next.iter().filter(|id| !booted.contains(id) && !running.contains(id)).map(String::as_str).collect();
    let still_on: Vec<&str> = booted.iter().filter(|id| !next.contains(id) && running.contains(id)).map(String::as_str).collect();
    if !not_mounted.is_empty() || !still_on.is_empty() {
        return BootMods::NotLive(format!("not mounted live: [{}], still running: [{}]", not_mounted.join(","), still_on.join(",")));
    }
    let busy = r["players"].as_array().into_iter().flatten().find_map(|p| {
        let status = p["status"].as_str().unwrap_or("");
        (status.starts_with("downloading") || status.starts_with("catching up")).then(|| format!("{} {status}", p["name"].as_str().unwrap_or("?")))
    });
    if let Some(who) = busy {
        return BootMods::Wait(who);
    }
    BootMods::HandOver { booted: booted.to_vec(), next: next.to_vec() }
}

/// `url.txt` (a testmap's map URL) with `ActiveMods`/`GameModIds` set to `mods` (dropped when empty).
pub fn url_with_mods(url: &str, mods: &[String]) -> String {
    let mut parts: Vec<&str> = url.trim().split('?').filter(|s| !s.starts_with("ActiveMods=") && !s.starts_with("GameModIds=")).collect();
    let list = mods.join(",");
    let (a, g) = (format!("ActiveMods={list}"), format!("GameModIds={list}"));
    if !mods.is_empty() {
        parts.push(&a);
        parts.push(&g);
    }
    parts.join("?")
}

/// What the watcher does for one map this pass.
#[derive(Debug, PartialEq)]
pub enum Step {
    Idle,
    Settling(Duration),
    Backoff,
    Go,
    /// Stops for this mod list (logged once).
    GaveUp(String),
}

#[derive(Debug, Default)]
struct Memo {
    next: Vec<String>,
    ready_since: Option<Instant>,
    attempts: u32,
    last_try: Option<Instant>,
    /// The server process a finished handover replaced.
    replaced_pid: Option<u32>,
    gave_up: bool,
}

/// Per-map memory across passes: settle time, attempts, and the no-repeat rule.
#[derive(Debug, Default)]
pub struct Tracker {
    memo: HashMap<String, Memo>,
}

impl Tracker {
    pub fn step(&mut self, label: &str, plan: &BootMods, pid: u32, now: Instant) -> Step {
        let BootMods::HandOver { next, .. } = plan else {
            if *plan == BootMods::Current {
                self.memo.remove(label);
            } else if let Some(m) = self.memo.get_mut(label) {
                m.ready_since = None;
            }
            return Step::Idle;
        };
        let m = self.memo.entry(label.to_string()).or_default();
        if m.next != *next {
            *m = Memo { next: next.clone(), ..Default::default() };
        }
        if m.gave_up {
            return Step::Idle;
        }
        if m.replaced_pid.is_some_and(|p| p != pid) {
            m.gave_up = true;
            return Step::GaveUp(format!("a handover did not boot the new server with [{}]", next.join(",")));
        }
        let since = *m.ready_since.get_or_insert(now);
        let held = now.duration_since(since);
        if held < SETTLE {
            return Step::Settling(SETTLE - held);
        }
        if m.attempts >= MAX_ATTEMPTS {
            m.gave_up = true;
            return Step::GaveUp(format!("{MAX_ATTEMPTS} handovers failed"));
        }
        if m.last_try.is_some_and(|t| now.duration_since(t) < RETRY_GAP) {
            return Step::Backoff;
        }
        m.attempts += 1;
        m.last_try = Some(now);
        Step::Go
    }

    /// After a `Go`: `ok` = the handover swapped, `None` = it never started (the map was busy).
    pub fn finished(&mut self, label: &str, ok: Option<bool>, pid_before: u32) {
        let Some(m) = self.memo.get_mut(label) else { return };
        match ok {
            Some(true) => m.replaced_pid = Some(pid_before),
            Some(false) => {}
            None => {
                m.attempts = m.attempts.saturating_sub(1);
                m.last_try = None;
            }
        }
    }
}

/// A supervised map or testmap the watcher looks at.
pub struct Target {
    pub label: String,
    state_dir: PathBuf,
    next: Vec<String>,
    site: Site,
    /// A testmap's `url.txt`, set to `next` before its handover.
    url_file: Option<PathBuf>,
}

fn supervised(state_dir: &Path) -> bool {
    read_live_pid(&state_dir.join("supervisor.pid")).is_some()
}

fn wanted_list(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Running supervised cluster maps (next boot: the panel's mods) and supervised testmaps (next
/// boot: their `live-mods.txt`), optionally only those named in `only`.
pub fn targets(c: &Config, only: &[String]) -> Vec<Target> {
    let wanted = |name: &str| only.is_empty() || only.iter().any(|o| o.eq_ignore_ascii_case(name));
    let mut out = Vec::new();
    for m in c.cluster_maps() {
        let state_dir = c.map_dir(&m.map);
        if wanted(&m.map) && supervised(&state_dir)
            && let Ok(site) = Site::cluster(c, &m.map)
        {
            out.push(Target { label: m.map.clone(), next: c.mods.clone(), state_dir, site, url_file: None });
        }
    }
    for (name, tm) in crate::testmap::load_registry(&c.ark_dir).maps {
        if tm.supervised && wanted(&name) && supervised(&tm.state_dir) {
            out.push(Target {
                label: format!("testmap:{name}"),
                next: wanted_list(&tm.state_dir.join(LIVE_MODS_TXT)),
                state_dir: tm.state_dir.clone(),
                site: Site::testmap(c, &tm),
                url_file: Some(tm.dir.join("url.txt")),
            });
        }
    }
    out
}

/// The running server process: pid, the mods it booted with, and this boot's live receipt.
fn observe(state_dir: &Path) -> Option<(u32, Vec<String>, Option<Value>)> {
    let pid_path = state_dir.join(CHILD_PID);
    let pid = read_live_pid(&pid_path)?;
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let started = std::fs::metadata(&pid_path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some((pid, started_with(&String::from_utf8_lossy(&cmdline)), read_receipt(&state_dir.join(LIVE_MODS_JSON), Some(started))))
}

/// One map's line for this pass.
pub struct Report {
    pub label: String,
    pub plan: BootMods,
    /// The handover's result when one ran.
    pub handover: Option<Result<String, String>>,
}

fn say(line: String) {
    eprintln!("[boot-mods] {line}");
}

/// Looks at every target once. Automatic handovers are disabled (`AUTO_HANDOVER_ENABLED == false`),
/// so this is strictly read-only inspection even if `hand_over` is requested by a watcher.
pub async fn pass(c: &Config, tracker: &mut Tracker, only: &[String], hand_over: bool) -> Vec<Report> {
    let mut out = Vec::new();
    for t in targets(c, only) {
        let Some((pid, booted, receipt)) = observe(&t.state_dir) else { continue };
        let plan = plan(&booted, receipt.as_ref(), &t.next);
        let mut report = Report { label: t.label.clone(), plan: plan.clone(), handover: None };
        if hand_over && AUTO_HANDOVER_ENABLED {
            match tracker.step(&t.label, &plan, pid, Instant::now()) {
                Step::Go => report.handover = Some(run(c, tracker, &t, pid).await),
                Step::GaveUp(why) => say(format!("{}: no more automatic handovers for these mods: {why}", t.label)),
                Step::Idle | Step::Settling(_) | Step::Backoff => {}
            }
        }
        out.push(report);
    }
    out
}

async fn run(c: &Config, tracker: &mut Tracker, t: &Target, pid: u32) -> Result<String, String> {
    let name = format!("handover {} (boot with its live mods)", t.label);
    let id = match crate::server::begin_job(&name, "boot-mods", Some(&t.label)) {
        Ok(id) => id,
        Err(busy) => {
            tracker.finished(&t.label, None, pid);
            return Err(format!("{}: waiting, {busy}", t.label));
        }
    };
    say(format!("{}: the server runs [{}] live but did not boot with it; handing over (players move, nothing lost)", t.label, t.next.join(",")));
    let r = crate::server::JOB_ID
        .scope(id, async {
            if let Some(url) = &t.url_file {
                let body = std::fs::read_to_string(url).map_err(|e| format!("{}: {e}", url.display()))?;
                ark_contracts::kv::atomic_write(url, &format!("{}\n", url_with_mods(&body, &t.next)))?;
            }
            switch::run(c, &t.site, PLAYERS_WAIT).await
        })
        .await;
    let swapped = t.site.hdir.join("swapped").exists();
    let res = match r {
        Ok(tm) if tm.lost.is_empty() => Ok(tm.summary()),
        Ok(tm) => Err(format!("players lost state: {}", tm.lost.join("; "))),
        Err(e) => Err(e),
    };
    crate::server::end_job(id, &res.as_ref().map(|_| ()).map_err(Clone::clone));
    tracker.finished(&t.label, Some(swapped && res.is_ok()), pid);
    match &res {
        Ok(s) => say(format!("{}: {s}", t.label)),
        Err(e) => say(format!("{}: handover failed: {e}", t.label)),
    }
    res
}

/// `ark serve` hook: automatic background boot-mods handovers are disabled so no map is ever
/// handed over or reconnected without an explicit request.
pub fn spawn_watcher(_app: crate::state::Shared) {
    say("automatic background handovers disabled (live mod list is canonical; saved list becomes boot list on next start)".into());
}

/// `ark boot-mods [<map|testmap>...] [--watch [--until-handover]]` (`api::cmds`): each supervised
/// map's boot mods against what it runs live; `--watch` hands over the ones that are due, as `ark serve` does.
pub async fn cli(c: &Config, args: &[String]) -> Result<(), String> {
    let watch = args.iter().any(|a| a == "--watch");
    let until = args.iter().any(|a| a == "--until-handover");
    let only: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).map(|a| a.trim_start_matches("testmap:").to_string()).collect();
    let mut tracker = Tracker::default();
    loop {
        let reports = pass(c, &mut tracker, &only, watch).await;
        if !watch {
            if reports.is_empty() {
                println!("no running supervised map{}", if only.is_empty() { String::new() } else { format!(" named {}", only.join(", ")) });
            }
            for r in &reports {
                println!("{}: {}", r.label, r.plan);
            }
            return Ok(());
        }
        if until && let Some(r) = reports.iter().find_map(|r| r.handover.clone()) {
            return r.map(|s| println!("{s}"));
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    const SEVEN: &[&str] = &["731604991", "1404697612", "761535755", "569786012", "2863707757", "1609138312", "889745138"];

    #[test]
    fn theisland_dec_14_shiny_mounted_live_hands_over_once_the_mount_is_done() {
        let booted = v(SEVEN);
        let mut next = booted.clone();
        next.push("2016338122".into());
        let receipt = |phase: &str, mods: &[String], status: &str| {
            json!({ "phase": phase, "mods": mods, "players": [{ "name": "Sismeel", "status": "mounted in 900 ms" }, { "name": "Jon", "status": status }] })
        };
        // Server mounted Shiny; Jon's old payload failed its mount: still a handover (his client
        // gets the mod on rejoin), which is what was missing for 2 hours.
        assert!(matches!(plan(&booted, Some(&receipt("done", &next, "failed: mount: Steam lists only [7 mods]")), &next), BootMods::HandOver { .. }));
        // Still mounting, or a player still catching up: wait.
        assert!(matches!(plan(&booted, Some(&receipt("mounting", &booted, "ready")), &next), BootMods::Wait(_)));
        assert!(matches!(plan(&booted, Some(&receipt("done", &next, "catching up: downloading")), &next), BootMods::Wait(_)));
        // The new server booted with all 8: nothing to do.
        assert_eq!(plan(&next, Some(&receipt("done", &next, "ready")), &next), BootMods::Current);
        // Order on the command line does not matter.
        let mut reordered = next.clone();
        reordered.rotate_left(3);
        assert_eq!(plan(&reordered, None, &next), BootMods::Current);
    }

    #[test]
    fn a_change_the_server_did_not_apply_live_is_left_to_the_owner() {
        let booted = v(&["1", "2"]);
        // No receipt from this boot (livemods not loaded): not ours.
        assert!(matches!(plan(&booted, None, &v(&["1", "2", "3"])), BootMods::NotLive(_)));
        // Gate refused / needs restart / failed.
        for phase in ["gate_refused", "needs restart", "failed"] {
            let r = json!({ "phase": phase, "mods": ["1", "2"], "players": [] });
            assert!(matches!(plan(&booted, Some(&r), &v(&["1", "2", "3"])), BootMods::NotLive(_)), "{phase}");
        }
        // Done, but the new mod is not among the running ones (the panel's list moved on).
        let r = json!({ "phase": "done", "mods": ["1", "2"], "players": [] });
        assert!(matches!(plan(&booted, Some(&r), &v(&["1", "2", "3"])), BootMods::NotLive(_)));
        // A mod removed live hands over too, so the next boot runs without it.
        let r = json!({ "phase": "done", "mods": ["1"], "players": [] });
        assert_eq!(plan(&booted, Some(&r), &v(&["1"])), BootMods::HandOver { booted: v(&["1", "2"]), next: v(&["1"]) });
        // ...but not while the removed one still runs.
        let r = json!({ "phase": "done", "mods": ["1", "2"], "players": [] });
        assert!(matches!(plan(&booted, Some(&r), &v(&["1"])), BootMods::NotLive(_)));
    }

    #[test]
    fn hands_over_after_the_settle_once_and_never_repeats_one_that_did_not_fix_the_boot() {
        let hand = BootMods::HandOver { booted: v(&["1"]), next: v(&["1", "2"]) };
        let t0 = Instant::now();
        let mut tr = Tracker::default();
        assert!(matches!(tr.step("TheIsland", &hand, 100, t0), Step::Settling(_)));
        assert!(matches!(tr.step("TheIsland", &hand, 100, t0 + SETTLE / 2), Step::Settling(_)));
        // A wait in between restarts the settle.
        assert_eq!(tr.step("TheIsland", &BootMods::Wait("mounting".into()), 100, t0 + SETTLE / 2), Step::Idle);
        assert!(matches!(tr.step("TheIsland", &hand, 100, t0 + SETTLE), Step::Settling(_)));
        assert_eq!(tr.step("TheIsland", &hand, 100, t0 + SETTLE * 2), Step::Go);
        // Busy map: the try does not count and the next pass tries again.
        tr.finished("TheIsland", None, 100);
        assert_eq!(tr.step("TheIsland", &hand, 100, t0 + SETTLE * 2), Step::Go);
        // The swap happened but the new process still booted without mod 2: give up, once.
        tr.finished("TheIsland", Some(true), 100);
        assert!(matches!(tr.step("TheIsland", &hand, 200, t0 + SETTLE * 3), Step::GaveUp(_)));
        assert_eq!(tr.step("TheIsland", &hand, 200, t0 + SETTLE * 4), Step::Idle);
        // A new mod list starts over.
        let hand3 = BootMods::HandOver { booted: v(&["1"]), next: v(&["1", "3"]) };
        assert!(matches!(tr.step("TheIsland", &hand3, 200, t0 + SETTLE * 5), Step::Settling(_)));
        // Booted right: forgotten.
        assert_eq!(tr.step("TheIsland", &BootMods::Current, 300, t0 + SETTLE * 6), Step::Idle);
        assert!(tr.memo.is_empty());
    }

    #[test]
    fn failed_handovers_retry_after_the_gap_then_stop() {
        let hand = BootMods::HandOver { booted: v(&["1"]), next: v(&["1", "2"]) };
        let t0 = Instant::now();
        let mut tr = Tracker::default();
        let _ = tr.step("Ragnarok", &hand, 7, t0);
        let mut now = t0 + SETTLE;
        for _ in 1..MAX_ATTEMPTS {
            assert_eq!(tr.step("Ragnarok", &hand, 7, now), Step::Go);
            tr.finished("Ragnarok", Some(false), 7);
            assert_eq!(tr.step("Ragnarok", &hand, 7, now + RETRY_GAP / 2), Step::Backoff);
            now += RETRY_GAP;
        }
        assert_eq!(tr.step("Ragnarok", &hand, 7, now), Step::Go);
        tr.finished("Ragnarok", Some(false), 7);
        // The last one failed: the next pass stops, and says so once.
        assert!(matches!(tr.step("Ragnarok", &hand, 7, now + SETTLE), Step::GaveUp(_)));
        assert_eq!(tr.step("Ragnarok", &hand, 7, now + RETRY_GAP * 2), Step::Idle);
    }

    #[test]
    fn automatic_background_handovers_are_disabled() {
        assert!(
            !AUTO_HANDOVER_ENABLED,
            "boot_mods::spawn_watcher must never trigger unsolicited handovers on any map, with or without players"
        );
    }

    #[test]
    fn sets_a_testmaps_url_mods() {
        let url = "TheIsland?listen?SessionName=TestMap livemodc?Port=7821?AltSaveDirectoryName=tm_livemodc";
        assert_eq!(
            url_with_mods(url, &v(&["731604991", "2016338122"])),
            format!("{url}?ActiveMods=731604991,2016338122?GameModIds=731604991,2016338122")
        );
        let with = format!("{url}?ActiveMods=1,2?GameModIds=1,2\n");
        assert_eq!(url_with_mods(&with, &v(&["1"])), format!("{url}?ActiveMods=1?GameModIds=1"));
        assert_eq!(url_with_mods(&with, &[]), url);
    }
}
