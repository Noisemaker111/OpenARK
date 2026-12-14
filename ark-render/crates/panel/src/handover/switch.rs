//! Seamless handover with players on (`ark gate handover <map|testmap>`, promote, website restart).
//!
//! Stages, each timed in [`Timings`] and written to `handover/last-handover.json`:
//! - warm: a new server boots in the background on the new files from the live save's wild
//!   creatures (players keep playing; ~1 min, bounded by the world load, not by anyone waiting);
//! - pause: livemods snapshots every player, stops answering Steam queries, tells clients to
//!   reconnect, and one pass later stops taking game input (floor: one 100 ms livemods pass);
//! - save: SaveWorld on the old process's game thread (arkfix `handover-save.req`; ~0.9-1.3 s for
//!   TheIsland, where a forked child took 1.2-2.6 s), then UE writes the file;
//! - delta: the fresh save minus wild creatures (players, tames, structures, items, clock; ~1-2 MB);
//! - swap: the old process closes its sockets and exits, the new one binds them and loads the
//!   delta (floor: delta load, ~0.4-0.8 s); `rcon` is when it answers admin commands;
//! - players: clients see the new Steam ID and rejoin (floor: the client's own map load);
//!   then `lost` compares every player's position, level, mount and inventory before and after.
//! Contract with livemods: `ark_contracts::handover`.
use super::{HANDOVER_LIVE, HandoverLive, HandoverReady, parse_handover_live, parse_handover_ready};
use crate::arksplit;
use crate::config::{Config, ports};
use crate::gate;
use crate::server::{is_active, job_log, start, stop, write_server_files, write_start_script};
use crate::testmap::TestMapEntry;
use crate::util::read_live_pid;
use crate::wait::wait_until_in_dir;
use ark_contracts::handover::{
    HANDOVER_PLAYERS_REQ, HANDOVER_THAW_REQ, compare_snapshots, format_reconnect, parse_snapshot, players_file,
};
use ark_contracts::kv::{atomic_write, kv_get};
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY, HANDOVER_WARM_ACTORS, HANDOVER_WARM_STATE, LIVE_MODS_JSON,
    LIVE_RECONNECT_DONE, LIVE_RECONNECT_TXT,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HANDOVER_SAVE_REQ: &str = "handover-save.req";
const HANDOVER_SAVE_DONE: &str = "handover-save.done";
pub const LAST_HANDOVER_JSON: &str = "last-handover.json";

/// One map or supervised testmap a handover runs on.
#[derive(Debug, Clone)]
pub struct Site {
    pub label: String,
    /// The cluster map key; `None` for a testmap (no website files, no unit start).
    pub cluster_map: Option<String>,
    pub state_dir: PathBuf,
    pub hdir: PathBuf,
    pub save_paths: Vec<PathBuf>,
    pub rcon_port: u16,
    pub admin_password: String,
    /// `host:game_port` players reconnect to (the same sockets, now the new process's).
    pub game_addr: String,
    pub qport: u16,
    pub server_password: String,
}

fn public_host(c: &Config) -> String {
    if c.public_host.is_empty() { "play.ark.noisemakerjon.com".into() } else { c.public_host.clone() }
}

impl Site {
    pub fn cluster(c: &Config, map: &str) -> Result<Site, String> {
        let info = c.map_info(map).ok_or_else(|| format!("no cluster map '{map}'"))?;
        let (port, qport, rcon_port) = ports(&c.game, info.index);
        let fname = format!("{}.ark", info.map);
        Ok(Site {
            label: info.map.clone(),
            cluster_map: Some(info.map.clone()),
            state_dir: c.map_dir(&info.map),
            hdir: c.handover_dir(&info.map),
            save_paths: vec![c.saved_dir().join("SavedArks").join(&fname), c.saved_dir().join(&info.map).join(&fname)],
            rcon_port,
            admin_password: c.game.admin_password.clone(),
            game_addr: format!("{}:{port}", public_host(c)),
            qport,
            server_password: c.game.server_password.clone(),
        })
    }

    pub fn testmap(c: &Config, tm: &TestMapEntry) -> Site {
        Site {
            label: format!("testmap:{}", tm.name),
            cluster_map: None,
            state_dir: tm.state_dir.clone(),
            hdir: tm.dir.join("handover"),
            save_paths: vec![c.saved_dir().join(&tm.save_dir_name).join(format!("{}.ark", tm.map))],
            rcon_port: tm.rcon_port,
            admin_password: tm.admin_password.clone(),
            game_addr: format!("{}:{}", public_host(c), tm.game_port),
            qport: tm.query_port,
            server_password: tm.server_password.clone(),
        }
    }

    /// A testmap by name, else a cluster map by loose name.
    pub fn resolve(c: &Config, name: &str) -> Result<Site, String> {
        if let Some(tm) = crate::testmap::find(&c.ark_dir, name) {
            return Ok(Site::testmap(c, &tm));
        }
        Site::cluster(c, &c.resolve_map(name)?.map)
    }

    fn save_file(&self) -> Option<PathBuf> {
        self.save_paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok().map(|t| (t, p.clone())))
            .max_by_key(|(t, _)| *t)
            .map(|(_, p)| p)
    }

    async fn rcon(&self, cmd: &str, timeout: Duration) -> Result<String, String> {
        let (port, pw, cmd) = (self.rcon_port, self.admin_password.clone(), cmd.to_string());
        tokio::task::spawn_blocking(move || arkrcon::command_at("127.0.0.1", port, &pw, &cmd, timeout))
            .await
            .map_err(|e| e.to_string())?
    }

    /// Steam IDs of the players online (`ListPlayers`, 3 tries). An error is never "nobody on":
    /// an empty-map handover skips the pause and the save. ARK leaves a player whose Steam ticket
    /// failed (offpc keeps them on) out of `ListPlayers`; when it lists nobody, the players
    /// livemods sees connected count instead (wd1, Dec 14 2026: an in-world player read as an
    /// empty map, and the empty-map handover dropped them).
    async fn player_ids(&self) -> Result<Vec<String>, String> {
        let mut last = String::new();
        for i in 0..3 {
            match self.rcon("ListPlayers", Duration::from_secs(5)).await {
                Ok(r) => {
                    let ids: Vec<String> = arkrcon::parse_players(&r).into_iter().map(|(_, id)| id).collect();
                    if ids.is_empty() {
                        return Ok(livemods_player_ids(&std::fs::read_to_string(self.state_dir.join(LIVE_MODS_JSON)).unwrap_or_default()));
                    }
                    return Ok(ids);
                }
                Err(e) => last = e,
            }
            if i < 2 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        Err(format!("{}: ListPlayers failed 3 times ({last})", self.label))
    }
}

/// The players livemods counts as connected (`live-mods.json` `players[].name`), as `player:<name>`.
fn livemods_player_ids(json: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    v["players"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).filter(|n| !n.is_empty()).map(|n| format!("player:{n}")).collect()
}

/// Every stage's time for one handover (ms unless named otherwise).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Timings {
    pub site: String,
    pub mode: String,
    pub players: usize,
    pub warm_ms: u64,
    pub pause_ms: Option<u64>,
    pub save_ms: u64,
    pub delta_ms: u64,
    pub swap_ms: u64,
    pub resume_ms: Option<f64>,
    pub rcon_ms: u64,
    /// Reconnect sent -> new server answers: the stretch where nobody can play.
    pub out_ms: Option<u64>,
    /// New server answers -> every player who was on is back.
    pub last_player_ms: Option<u64>,
    pub players_back: usize,
    /// The standby was logged on to Steam (its own Steam ID in `ready`) before the swap, so
    /// reconnecting clients, who wait for the new OWNINGID, find it right away.
    pub steam_id_before_swap: bool,
    /// `player: difference` lines; empty = nothing lost.
    pub lost: Vec<String>,
    pub checked: bool,
}

impl Timings {
    pub fn summary(&self) -> String {
        let opt = |v: Option<u64>| v.map_or("-".into(), |v| format!("{v}"));
        let lost = if !self.checked {
            "not checked".to_string()
        } else if self.lost.is_empty() {
            "nothing lost".to_string()
        } else {
            format!("LOST: {}", self.lost.join("; "))
        };
        format!(
            "{} ({}, {} player(s)): warm {} ms | pause {} ms | save {} ms | delta {} ms | swap {} ms (delta load {}) | rcon {} ms | steam id {} the swap | out {} ms | back {}/{} in {} ms | {lost}",
            self.site,
            self.mode,
            self.players,
            self.warm_ms,
            opt(self.pause_ms),
            self.save_ms,
            self.delta_ms,
            self.swap_ms,
            self.resume_ms.map_or("-".into(), |v| format!("{v:.0} ms")),
            self.rcon_ms,
            if self.steam_id_before_swap { "before" } else { "after" },
            opt(self.out_ms),
            self.players_back,
            self.players,
            opt(self.last_player_ms),
        )
    }
}

fn say(line: String) {
    eprintln!("[handover] {line}");
    job_log(line);
}

fn ms(t: Instant) -> u64 {
    t.elapsed().as_millis() as u64
}

async fn wait_in(dir: &Path, names: &'static [&'static str], timeout: Duration, mut check: impl FnMut() -> bool + Send + 'static) -> bool {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || wait_until_in_dir(&dir, names, timeout, || check().then_some(())).is_some())
        .await
        .unwrap_or(false)
}

/// Longest a handover waits for its save to be on disk before it gives up (and the old server resumes).
const SAVE_ON_DISK_LIMIT: Duration = Duration::from_secs(60);

/// Saves the paused world and returns once the save file on disk is newer than before. The save
/// answers once the world is serialised, while UE still writes the file on a task thread (temp
/// file, then rename), and retiring the old process ends that write, so nothing swaps until the
/// new save is complete on disk.
/// With an arkfix that writes the handover's save to its own file (`file=` in its done receipt),
/// that file is the one to split, and the map's save is left as the last whole-world autosave.
async fn save_world(site: &Site, players: usize) -> Result<Saved, String> {
    let before = crate::wait::snapshot_save_files(&site.save_paths);
    let saved = request_save(site, players).await?;
    if let Some(f) = saved.file.clone() {
        let (dir, name, f2) = (f.parent().map(Path::to_path_buf).unwrap_or_default(), f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), f.clone());
        let on_disk = tokio::task::spawn_blocking(move || wait_until_in_dir(&dir, &[name.as_str()], SAVE_ON_DISK_LIMIT, || f2.exists().then_some(()))).await.ok().flatten();
        return match on_disk {
            Some(()) => Ok(saved),
            None => Err(format!("{} was not on disk within {} s ({})", f.display(), SAVE_ON_DISK_LIMIT.as_secs(), saved.how)),
        };
    }
    let b = before.clone();
    let on_disk = tokio::task::spawn_blocking(move || crate::wait::wait_save_file_advanced(&b, SAVE_ON_DISK_LIMIT)).await.unwrap_or(false);
    if !on_disk {
        return Err(format!("the save was not on disk within {} s ({})", SAVE_ON_DISK_LIMIT.as_secs(), saved.how));
    }
    Ok(saved)
}

/// `handover-warm-actors.txt`: the actors in warm.ark, for the old server to hold back.
pub fn format_warm_actors(names: &[String]) -> String {
    let mut out = String::with_capacity(16 + names.iter().map(|n| n.len() + 1).sum::<usize>());
    out.push_str("warm-actors v1\n");
    for n in names {
        out.push_str(n);
        out.push('\n');
    }
    out
}

/// A forked whole-world save through arkfix (`handover-save.req` `<id>\nfork`), done once the map's
/// save file on disk is newer than before.
async fn fresh_world_save(site: &Site) -> Result<String, String> {
    let dir = site.state_dir.clone();
    if !dir.join(ARKFIX_LOADED_JSON).exists() {
        return Err("arkfix not loaded".into());
    }
    let before = crate::wait::snapshot_save_files(&site.save_paths);
    let req_id = format!("ws-{}-{}", std::process::id(), gate::now_unix());
    let (req, done) = (dir.join(HANDOVER_SAVE_REQ), dir.join(HANDOVER_SAVE_DONE));
    let _ = std::fs::remove_file(&done);
    atomic_write(&req, &format!("{req_id}\nfork\n"))?;
    let t0 = Instant::now();
    let got = tokio::task::spawn_blocking(move || {
        wait_until_in_dir(&dir, &[HANDOVER_SAVE_DONE], SAVE_ON_DISK_LIMIT, || {
            let raw = std::fs::read_to_string(&done).ok()?;
            (kv_get(&raw, "id") == Some(req_id.as_str())).then_some(raw)
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .ok_or_else(|| format!("no answer within {} s", SAVE_ON_DISK_LIMIT.as_secs()))?;
    let _ = std::fs::remove_file(site.state_dir.join(HANDOVER_SAVE_DONE));
    if kv_get(&got, "ok") != Some("true") {
        return Err(format!("forked save failed: {}", kv_get(&got, "reason").unwrap_or("?")));
    }
    let b = before.clone();
    if !tokio::task::spawn_blocking(move || crate::wait::wait_save_file_advanced(&b, SAVE_ON_DISK_LIMIT)).await.unwrap_or(false) {
        return Err("the save file did not advance".into());
    }
    Ok(format!("forked, {} ms, {} ms game-thread pause", ms(t0), kv_get(&got, "fork_ms").unwrap_or("?")))
}

/// What the handover's save holds.
#[derive(Debug, Default)]
struct Saved {
    how: String,
    /// arkfix's own file (`file=`), else the map's save.
    file: Option<PathBuf>,
    /// arkfix left out exactly warm.ark's actors (`delta=whole`): the file is the delta as it is.
    whole: bool,
}

/// SaveWorld via arkfix's `handover-save.req` (on the game thread, no fork), else RCON SaveWorld.
async fn request_save(site: &Site, players: usize) -> Result<Saved, String> {
    let dir = &site.state_dir;
    if dir.join(ARKFIX_LOADED_JSON).exists() {
        let req_id = format!("hs-{}-{}", std::process::id(), gate::now_unix());
        let (req, done) = (dir.join(HANDOVER_SAVE_REQ), dir.join(HANDOVER_SAVE_DONE));
        let _ = std::fs::remove_file(&done);
        if atomic_write(&req, &format!("{req_id}\n")).is_ok() {
            let (d, r, dn, rid) = (dir.clone(), req.clone(), done.clone(), req_id.clone());
            let got = tokio::task::spawn_blocking(move || {
                // arkfix polls every 16th frame (~0.5 s at 30 Hz); one that doesn't watch the file never takes it.
                wait_until_in_dir(&d, &[HANDOVER_SAVE_REQ, HANDOVER_SAVE_DONE], Duration::from_millis(1500), || (!r.exists() || dn.exists()).then_some(()))?;
                wait_until_in_dir(&d, &[HANDOVER_SAVE_DONE], Duration::from_secs(15), || {
                    let raw = std::fs::read_to_string(&dn).ok()?;
                    (kv_get(&raw, "id") == Some(rid.as_str())).then_some(raw)
                })
            })
            .await
            .unwrap_or(None);
            match got {
                Some(raw) if kv_get(&raw, "ok") == Some("true") => {
                    let _ = std::fs::remove_file(&done);
                    let how = format!("{} save, {} ms on the game thread", kv_get(&raw, "mode").unwrap_or("fork"), kv_get(&raw, "fork_ms").unwrap_or("?"));
                    let file = kv_get(&raw, "file").filter(|f| !f.is_empty()).map(PathBuf::from);
                    return Ok(Saved { how, whole: file.is_some() && kv_get(&raw, "delta") == Some("whole"), file });
                }
                Some(_) => {
                    let _ = std::fs::remove_file(&done);
                }
                None => {
                    let _ = std::fs::remove_file(&req);
                }
            }
        }
    }
    let reply = site.rcon("SaveWorld", Duration::from_secs(45)).await.map_err(|e| format!("SaveWorld failed with {players} player(s) on: {e}"))?;
    Ok(Saved { how: format!("RCON SaveWorld: {}", reply.trim()), ..Saved::default() })
}

/// Ends a handover that stopped before the swap: the standby goes, the old server takes input again.
fn cancel(site: &Site) {
    let _ = ark_contracts::kv::atomic_write(&site.hdir.join(HANDOVER_ABORT), "abort\n");
    let _ = atomic_write(&site.state_dir.join(HANDOVER_THAW_REQ), "thaw\n");
}

/// Cluster-map preparation: mods present, libraries seeded, known-good snapshot, start files.
/// Returns false when the map isn't running (it was started instead) or ran unsupervised (one restart).
async fn prepare_cluster(c: &Config, map: &str) -> Result<bool, String> {
    if !is_active(&c.unit(map)).await {
        start(c, map).await?;
        return Ok(false);
    }
    let wanted: Vec<u64> = c.all_mod_ids().iter().filter_map(|s| s.parse().ok()).collect();
    if !wanted.is_empty() {
        crate::modinstall::ensure_installed(c, &wanted).await?;
    }
    gate::seed_map_libraries(c, map)?;
    let _ = gate::snapshot_known_good(&c.gate_dir(), &c.map_dir(map), map, &c.mods.clone(), false);
    write_server_files(c, map)?;
    write_start_script(c, map)?;
    if read_live_pid(&c.map_dir(map).join("supervisor.pid")).is_none() {
        // A map started before `ark supervise` has no standby slot; this one restart moves it under the supervisor.
        say(format!("{map}: not supervised yet; one restart moves it under the supervisor (handovers from then on)"));
        stop(c, map).await?;
        crate::server::backup(c, &format!("restart-{map}")).await?;
        start(c, map).await?;
        return Ok(false);
    }
    Ok(true)
}

/// The website's restart: a seamless handover of a cluster map.
pub async fn handover_map(c: &Config, map: &str) -> Result<(), String> {
    run(c, &Site::cluster(c, map)?, Duration::from_secs(120)).await.map(|_| ())
}

/// Runs [`run`] on its own runtime and thread (callable from sync code and from inside a runtime).
pub fn run_blocking(c: &Config, site: &Site, wait_players: Duration) -> Result<Timings, String> {
    std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
            rt.block_on(run(c, site, wait_players))
        })
        .join()
        .map_err(|_| "handover thread panicked".to_string())?
    })
}

/// How long a standby may take to report ready before the handover gives up and aborts it
/// (Gen2 under load: 181 s). A handover never waits without a limit.
const WARM_LIMIT: Duration = Duration::from_secs(900);
const LOCK_FILE: &str = "handover.lock";

/// One handover per map at a time: an exclusive lock on `hdir/handover.lock`, released when the
/// returned file drops (or the process dies). Genesis, Dec 14 2026: a second handover started
/// while the first one's standby still waited for `go`, and both hung.
pub fn lock_site(hdir: &Path, label: &str) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(hdir).map_err(|e| e.to_string())?;
    let f = std::fs::File::create(hdir.join(LOCK_FILE)).map_err(|e| e.to_string())?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!("{label}: a handover is already running; try again when it ends")),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("{label}: handover lock: {e}")),
    }
}

/// What `standby.pid` says: nothing yet (missing or still being written), or a pid.
#[derive(Debug, PartialEq)]
pub enum StandbyPid {
    None,
    Pid(u32),
}

pub fn parse_standby_pid(raw: Option<&str>) -> StandbyPid {
    match raw.map(str::trim).and_then(|t| t.parse::<u32>().ok()).filter(|&p| p > 0) {
        Some(p) => StandbyPid::Pid(p),
        None => StandbyPid::None,
    }
}

/// Switches `site` to a freshly started server process with players on and nothing lost.
/// `wait_players`: how long to wait for everyone to be back and check their state (0 = don't).
/// Takes the map's handover lock, clears what an earlier run left (a standby waiting for a `go`
/// that will never come, a `request` nobody waits on), and on any failure before the swap
/// aborts its own standby, so a failed handover never leaves a server process behind.
pub async fn run(c: &Config, site: &Site, wait_players: Duration) -> Result<Timings, String> {
    let _lock = lock_site(&site.hdir, &site.label)?;
    let hdir = &site.hdir;
    let _ = std::fs::remove_file(hdir.join("request"));
    let sp = hdir.join("standby.pid");
    if read_live_pid(&sp).is_some() {
        say(format!("{}: a standby from an earlier handover is still up; stopping it first", site.label));
        let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_ABORT), "abort\n");
        let sp2 = sp.clone();
        if !wait_in(hdir, &["standby.pid"], Duration::from_secs(15), move || !sp2.exists()).await {
            return Err(format!("{}: the earlier standby did not stop within 15 s", site.label));
        }
    }
    let r = run_locked(c, site, wait_players).await;
    if r.is_err() && !hdir.join("swapped").exists() {
        let _ = std::fs::remove_file(hdir.join("request"));
        cancel(site);
    }
    r
}

async fn run_locked(c: &Config, site: &Site, wait_players: Duration) -> Result<Timings, String> {
    let label = site.label.as_str();
    let mut tm = Timings { site: label.to_string(), ..Default::default() };
    match &site.cluster_map {
        Some(map) => {
            if !prepare_cluster(c, map).await? {
                tm.mode = "started".into();
                return Ok(tm);
            }
        }
        None => {
            if read_live_pid(&site.state_dir.join("supervisor.pid")).is_none() {
                return Err(format!("{label} has no supervisor; bring it up with 'ark testmap up <name> --supervised'"));
            }
        }
    }
    let hdir = &site.hdir;
    std::fs::create_dir_all(hdir).map_err(|e| e.to_string())?;
    for f in [HANDOVER_READY, HANDOVER_GO, HANDOVER_LIVE, "swap", "swapped", HANDOVER_ERROR, HANDOVER_ABORT, "warm.ark", "delta.ark"] {
        let _ = std::fs::remove_file(hdir.join(f));
    }
    for f in [players_file("before"), players_file("after"), LIVE_RECONNECT_DONE.into(), HANDOVER_THAW_REQ.into(), HANDOVER_WARM_ACTORS.into(), HANDOVER_WARM_STATE.into()] {
        let _ = std::fs::remove_file(site.state_dir.join(f));
    }

    // Warm-up: with players on, the standby boots from the live save's wild creatures (~95% of
    // objects) and at the switch loads everything else from the fresh save (players, tames,
    // structures, items, clock: ~1-2 MB); an empty map boots straight from the live save.
    // DEAD-END: a full warm copy + binary diff: 31,703 of 46,383 objects changed in a 53 s warm-up (wild dinos move), 29 MB, 20.5 s to apply (non-wild split: 0.9 MB in 78 ms).
    // The standby's wild creatures come from the map's save: with players on, a forked save of the
    // whole world first (players keep playing), else warm.ark is as old as the last autosave (wd1,
    // Dec 14 2026: Moschops 164 -> 2 after a handover whose warm-up split a 12-minute-old save).
    if !site.player_ids().await?.is_empty() {
        match fresh_world_save(site).await {
            Ok(how) => say(format!("{label}: whole-world save for the warm-up ({how})")),
            Err(e) => say(format!("{label}: no fresh save for the warm-up ({e}); using the last autosave")),
        }
    }
    let save = site.save_file();
    let save_sig = |p: &Option<PathBuf>| p.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| Some((m.len(), m.modified().ok()?)));
    let sig_before = save_sig(&save);
    let (warm, delta) = (hdir.join("warm.ark"), hdir.join("delta.ark"));
    let had_players = !site.player_ids().await?.is_empty();
    let warm_actors = site.state_dir.join(HANDOVER_WARM_ACTORS);
    let diff_mode = had_players
        && match &save {
            Some(src) if arksplit::is_v9_save(src) => {
                let (s, w) = (src.clone(), warm.clone());
                match tokio::task::spawn_blocking(move || arksplit::split_save(&s, Some(&w), None)).await.map_err(|e| e.to_string())? {
                    // The old server holds back exactly these from the handover's save.
                    Ok(st) => atomic_write(&warm_actors, &format_warm_actors(&st.warm_actors)).is_ok(),
                    Err(_) => false,
                }
            }
            _ => false,
        };
    tm.mode = if diff_mode { "split" } else if had_players { "loadworld" } else { "empty" }.into();
    let mode = if had_players && !diff_mode { "loadworld" } else { "tick" };
    let req = if diff_mode { format!("tick\nwarm={}\ndelta={}\n", warm.display(), delta.display()) } else { format!("{mode}\n") };
    ark_contracts::kv::atomic_write(&hdir.join("request"), &req).map_err(|e| e.to_string())?;
    say(format!("{label}: new server warming up in the background ({}); players keep playing", tm.mode));

    let t_warm = Instant::now();
    let (h, ready_f, err_f, spid) = (hdir.clone(), hdir.join(HANDOVER_READY), hdir.join(HANDOVER_ERROR), hdir.join("standby.pid"));
    let ready: HandoverReady = tokio::task::spawn_blocking(move || -> Result<HandoverReady, String> {
        let watch = crate::wait::DirWatch::open(&h);
        let mut saw_pid = false;
        loop {
            if let Ok(err) = std::fs::read_to_string(&err_f) {
                return Err(format!("standby failed: {}", err.trim()));
            }
            if ready_f.exists() {
                return Ok(parse_handover_ready(&std::fs::read_to_string(&ready_f).unwrap_or_default()));
            }
            // The supervisor writes standby.pid atomically; an empty or half-read file is "not
            // yet", never "exited" (that misread orphaned Genesis's standby on Dec 14 2026).
            match parse_standby_pid(std::fs::read_to_string(&spid).ok().as_deref()) {
                StandbyPid::Pid(p) => {
                    saw_pid = true;
                    if !Path::new(&format!("/proc/{p}")).exists() {
                        return Err("standby exited before it was ready".into());
                    }
                }
                StandbyPid::None if saw_pid && !spid.exists() => return Err("standby exited before it was ready".into()),
                StandbyPid::None if !saw_pid && t_warm.elapsed() > Duration::from_secs(15) => {
                    return Err("supervisor did not start a standby".into());
                }
                StandbyPid::None => {}
            }
            if t_warm.elapsed() > WARM_LIMIT {
                return Err(format!("standby not ready after {} s", WARM_LIMIT.as_secs()));
            }
            match &watch {
                Some(w) => drop(w.poll_names(Duration::from_millis(250))),
                None => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{label}: {e}"))?;
    tm.warm_ms = ms(t_warm);
    say(format!("{label}: new server ready in {:.1} s (pid {:?})", tm.warm_ms as f64 / 1000.0, ready.pid));

    let before_ids = match site.player_ids().await {
        Ok(ids) => ids,
        Err(e) => {
            let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_ABORT), "abort\n");
            return Err(format!("{e}; handover cancelled before anything changed"));
        }
    };
    if !diff_mode && mode == "tick" && (!before_ids.is_empty() || save_sig(&site.save_file()) != sig_before) {
        say(format!("{label}: someone joined during the empty-map warm-up; starting over with a players-on handover"));
        let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_ABORT), "abort\n");
        let sp = hdir.join("standby.pid");
        wait_in(hdir, &["standby.pid"], Duration::from_secs(10), move || !sp.exists()).await;
        return Box::pin(run_locked(c, site, wait_players)).await;
    }
    tm.players = before_ids.len();

    // Pause: players are told to reconnect and their input stops before the save, so the save holds everything.
    let t_out = Instant::now();
    if tm.players > 0 {
        let done = site.state_dir.join(LIVE_RECONNECT_DONE);
        atomic_write(&site.state_dir.join(LIVE_RECONNECT_TXT), &format_reconnect(&site.game_addr, site.qport, &site.server_password))?;
        let d = done.clone();
        if wait_in(&site.state_dir, &[LIVE_RECONNECT_DONE], Duration::from_secs(3), move || d.exists()).await {
            let raw = std::fs::read_to_string(&done).unwrap_or_default();
            tm.pause_ms = Some(ms(t_out));
            if kv_get(&raw, "game_paused").is_none_or(|v| v == "0") {
                say(format!("{label}: livemods could not pause game input ({}); saving anyway", raw.replace('\n', " ")));
            }
        } else {
            let _ = std::fs::remove_file(site.state_dir.join(LIVE_RECONNECT_TXT));
            say(format!("{label}: livemods did not confirm the pause in 3 s; saving with input still on"));
        }
    }

    let t_save = Instant::now();
    let mut saved = Saved::default();
    if tm.players > 0 || diff_mode {
        match save_world(site, tm.players).await {
            Ok(s) => {
                say(format!("{label}: saved in {} ms ({}{})", ms(t_save), s.how, s.file.as_ref().map_or(String::new(), |f| format!(", to {}", f.display()))));
                saved = s;
            }
            Err(e) => {
                cancel(site);
                return Err(format!("{label}: handover cancelled, the save failed: {e}"));
            }
        }
    }
    tm.save_ms = ms(t_save);

    let t_delta = Instant::now();
    if diff_mode && saved.whole {
        // arkfix left out exactly warm.ark's actors: what it wrote is the delta, wild creatures it
        // could not hold back included (arksplit would drop those as warm).
        let src = saved.file.clone().unwrap_or_default();
        let moved = std::fs::rename(&src, &delta).or_else(|_| std::fs::copy(&src, &delta).map(|_| ()));
        match moved {
            Ok(()) => say(format!("{label}: delta is the handover save as written ({} KB) in {} ms", std::fs::metadata(&delta).map_or(0, |m| m.len() / 1024), ms(t_delta))),
            Err(e) => {
                cancel(site);
                return Err(format!("{label}: handover cancelled, no delta: {e}"));
            }
        }
    } else if diff_mode {
        let Some(src) = saved.file.clone().or_else(|| site.save_file()) else {
            cancel(site);
            return Err(format!("{label}: save file vanished after SaveWorld"));
        };
        let d = delta.clone();
        match tokio::task::spawn_blocking(move || arksplit::split_save(&src, None, Some(&d))).await.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(st) => say(format!("{label}: delta {} KB ({} of {} objects) in {} ms", st.delta_bytes / 1024, st.delta_objects, st.total_objects, ms(t_delta))),
            Err(e) => {
                cancel(site);
                return Err(format!("{label}: handover cancelled, no delta: {e}"));
            }
        }
    }
    tm.delta_ms = ms(t_delta);

    // arkfix rewrites `ready` once the parked standby's Steam logon finishes.
    tm.steam_id_before_swap = std::fs::read_to_string(hdir.join(HANDOVER_READY)).is_ok_and(|raw| parse_handover_ready(&raw).owning_id.is_some());
    let t_swap = Instant::now();
    ark_contracts::kv::atomic_write(&hdir.join("swap"), "swap\n").map_err(|e| e.to_string())?;
    let sf = hdir.join("swapped");
    if !wait_in(hdir, &["swapped"], Duration::from_secs(10), move || sf.exists()).await {
        cancel(site);
        return Err(format!("{label}: supervisor did not confirm the swap within 10 s"));
    }
    let (h2, lf, ef) = (hdir.clone(), hdir.join(HANDOVER_LIVE), hdir.join(HANDOVER_ERROR));
    let live_wait = Duration::from_secs(if mode == "tick" { 15 } else { 5 });
    let live: Option<Result<HandoverLive, String>> = tokio::task::spawn_blocking(move || {
        wait_until_in_dir(&h2, &[HANDOVER_LIVE, HANDOVER_ERROR], live_wait, || {
            if let Ok(err) = std::fs::read_to_string(&ef) {
                return Some(Err(err));
            }
            Some(Ok(parse_handover_live(&std::fs::read_to_string(&lf).ok()?)))
        })
    })
    .await
    .map_err(|e| e.to_string())?;
    match live {
        Some(Ok(info)) => tm.resume_ms = info.resume_ms,
        Some(Err(e)) => return Err(format!("{label}: new server failed after the swap: {}", e.trim())),
        None => {}
    }
    tm.swap_ms = ms(t_swap);

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if site.rcon("ListPlayers", Duration::from_secs(2)).await.is_ok() {
            break;
        }
        if let Ok(err) = std::fs::read_to_string(hdir.join(HANDOVER_ERROR)) {
            return Err(format!("{label}: new server failed after the swap: {}", err.trim()));
        }
        if Instant::now() > deadline {
            return Err(format!("{label}: new server did not answer RCON within 90 s of the swap"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tm.rcon_ms = ms(t_swap);
    if tm.players > 0 {
        tm.out_ms = Some(ms(t_out));
    }
    say(format!("{label}: new server live {} ms after the swap", tm.rcon_ms));
    for f in [&warm, &delta, &hdir.join(HANDOVER_LIVE), &site.state_dir.join(HANDOVER_WARM_ACTORS), &site.state_dir.join(HANDOVER_WARM_STATE)] {
        let _ = std::fs::remove_file(f);
    }
    if let Some(map) = &site.cluster_map {
        let h = gate::hash_file(&c.map_arkfix_so(map)).unwrap_or_default();
        gate::record_live_change(c, &gate::default_actor(), map, "handover", "seamless handover", &h, "applied", &format!("players {} | out {:?} ms", tm.players, tm.out_ms));
    }

    if tm.players > 0 && !wait_players.is_zero() {
        check_players(site, &before_ids, wait_players, &mut tm).await;
    }
    say(tm.summary());
    let _ = atomic_write(&hdir.join(LAST_HANDOVER_JSON), &format!("{}\n", serde_json::to_string_pretty(&tm).unwrap_or_default()));
    Ok(tm)
}

/// Waits for every player who was on to be back, then compares their state with the pre-save snapshot.
async fn check_players(site: &Site, before_ids: &[String], limit: Duration, tm: &mut Timings) {
    let t0 = Instant::now();
    let deadline = t0 + limit;
    loop {
        let now_ids = site.player_ids().await.unwrap_or_default();
        tm.players_back = before_ids.iter().filter(|id| now_ids.contains(id)).count();
        if tm.players_back == before_ids.len() {
            tm.last_player_ms = Some(ms(t0));
            break;
        }
        if Instant::now() > deadline {
            say(format!("{}: {}/{} player(s) back after {} s", site.label, tm.players_back, before_ids.len(), limit.as_secs()));
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let before = parse_snapshot(&std::fs::read_to_string(site.state_dir.join(players_file("before"))).unwrap_or_default());
    if before.is_empty() {
        say(format!("{}: no pre-save player snapshot (livemods too old?); state not compared", site.label));
        return;
    }
    // A rejoining player spawns a moment after ListPlayers lists them; their pawn is what we compare.
    let after_f = site.state_dir.join(players_file("after"));
    let mut after = Vec::new();
    for _ in 0..10 {
        let _ = std::fs::remove_file(&after_f);
        if atomic_write(&site.state_dir.join(HANDOVER_PLAYERS_REQ), "after\n").is_err() {
            break;
        }
        let f = after_f.clone();
        wait_in(&site.state_dir, &[], Duration::from_secs(3), move || f.exists()).await;
        after = parse_snapshot(&std::fs::read_to_string(&after_f).unwrap_or_default());
        if after.len() >= tm.players_back && after.iter().all(|a| a.alive || !before.iter().any(|b| b.id == a.id && b.alive)) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    tm.checked = true;
    tm.lost = compare_snapshots(&before, &after).into_iter().map(|(who, d)| format!("{who}: {}", d.join(", "))).collect();
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    #[test]
    fn one_handover_per_map_and_a_half_written_pid_is_not_a_dead_standby() {
        let dir = std::env::temp_dir().join(format!("ark-handover-lock-{}", std::process::id()));
        let first = lock_site(&dir, "Genesis").unwrap();
        let second = lock_site(&dir, "Genesis").unwrap_err();
        assert!(second.contains("already running"), "{second}");
        drop(first);
        assert!(lock_site(&dir, "Genesis").is_ok(), "the lock goes with its handover");
        assert_eq!(parse_standby_pid(Some("")), StandbyPid::None);
        assert_eq!(parse_standby_pid(None), StandbyPid::None);
        assert_eq!(parse_standby_pid(Some("719874\n")), StandbyPid::Pid(719874));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{Timings, format_warm_actors, livemods_player_ids};

    #[test]
    fn players_livemods_sees_count_when_list_players_names_nobody() {
        let j = r#"{"phase":"done","players":[{"name":"openark-rig-1","status":"ready","payload_version":1018}]}"#;
        assert_eq!(livemods_player_ids(j), vec!["player:openark-rig-1".to_string()]);
        assert!(livemods_player_ids(r#"{"players":[]}"#).is_empty());
        assert!(livemods_player_ids("").is_empty());
    }

    #[test]
    fn warm_actor_list_is_a_header_then_one_name_per_line() {
        let names = vec!["Raptor_Character_BP_C_7".to_string(), "NPCZoneManagerBlueprint_Land_C_3".to_string()];
        assert_eq!(format_warm_actors(&names), "warm-actors v1\nRaptor_Character_BP_C_7\nNPCZoneManagerBlueprint_Land_C_3\n");
        assert_eq!(format_warm_actors(&[]), "warm-actors v1\n");
    }

    #[test]
    fn summary_says_whether_the_standby_had_its_steam_id_before_the_swap() {
        let mut tm = Timings { site: "testmap:hspeed".into(), mode: "empty".into(), ..Default::default() };
        assert!(tm.summary().contains("| rcon 0 ms | steam id after the swap | out - ms |"));
        tm.steam_id_before_swap = true;
        assert!(tm.summary().contains("| steam id before the swap |"));
    }
}
