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
//!
//! Contract with livemods: `ark_contracts::handover`.
use super::engine::{
    self, EngineKind, HandoverDirection, HandoverPhase, StandbyRequestSpec, SwapSignal,
};
use super::HANDOVER_LIVE;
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
    ARKFIX_LOADED_JSON, HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY, LIVE_RECONNECT_DONE,
    LIVE_RECONNECT_TXT,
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
    /// an empty-map handover skips the pause and the save.
    async fn player_ids(&self) -> Result<Vec<String>, String> {
        let mut last = String::new();
        for i in 0..3 {
            match self.rcon("ListPlayers", Duration::from_secs(5)).await {
                Ok(r) => return Ok(arkrcon::parse_players(&r).into_iter().map(|(_, id)| id).collect()),
                Err(e) => last = e,
            }
            if i < 2 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        Err(format!("{}: ListPlayers failed 3 times ({last})", self.label))
    }
}

/// Every stage's time for one handover (ms unless named otherwise).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Timings {
    pub site: String,
    pub mode: String,
    pub outgoing_engine: EngineKind,
    pub target_engine: EngineKind,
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
    pub a2s_owning_id_before: Option<u64>,
    pub a2s_owning_id_after: Option<u64>,
    pub save_objects_before: Option<usize>,
    pub live_objects_after: Option<usize>,
    pub standby_rss_mb: Option<f64>,
    pub live_rss_mb: Option<f64>,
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
        let engine_note = if self.outgoing_engine != EngineKind::Cpp || self.target_engine != EngineKind::Cpp {
            format!(" | engine {}->{}", self.outgoing_engine, self.target_engine)
        } else {
            String::new()
        };
        format!(
            "{} ({}, {} player(s)): warm {} ms | pause {} ms | save {} ms | delta {} ms | swap {} ms (delta load {}) | rcon {} ms | steam id {} the swap | out {} ms | back {}/{} in {} ms | {lost}{engine_note}",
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
/// answers once the world is serialised, while UE (or `ark-server`) still writes the file on a
/// background thread (temp file, then rename), and retiring the old process ends that write, so
/// nothing swaps until the new save is complete on disk.
async fn save_world(site: &Site, players: usize, outgoing_engine: EngineKind) -> Result<String, String> {
    let before = crate::wait::snapshot_save_files(&site.save_paths);
    let how = request_save(site, players, outgoing_engine).await?;
    let b = before.clone();
    let on_disk = tokio::task::spawn_blocking(move || crate::wait::wait_save_file_advanced(&b, SAVE_ON_DISK_LIMIT)).await.unwrap_or(false);
    if !on_disk {
        return Err(format!("the save was not on disk within {} s ({how})", SAVE_ON_DISK_LIMIT.as_secs()));
    }
    Ok(how)
}

/// SaveWorld via arkfix's `handover-save.req` (C++ game thread, no fork), else RCON SaveWorld
/// (always used directly when the outgoing engine is Rust `ark-server`).
async fn request_save(site: &Site, players: usize, outgoing_engine: EngineKind) -> Result<String, String> {
    let dir = &site.state_dir;
    if outgoing_engine == EngineKind::Cpp && dir.join(ARKFIX_LOADED_JSON).exists() {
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
                    return Ok(format!("{} save, {} ms on the game thread", kv_get(&raw, "mode").unwrap_or("fork"), kv_get(&raw, "fork_ms").unwrap_or("?")));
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
    Ok(format!("RCON SaveWorld: {}", reply.trim()))
}

/// Ends a handover that stopped before the swap: the standby goes, the old server takes input again.
fn cancel(site: &Site, _outgoing_engine: EngineKind) {
    let _ = atomic_write(&site.hdir.join(HANDOVER_ABORT), "abort\n");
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
    let target_engine = EngineKind::resolve(None)?;
    run_blocking_with_engine(c, site, wait_players, target_engine)
}

/// Runs [`run_with_engine`] on its own runtime and thread.
pub fn run_blocking_with_engine(
    c: &Config,
    site: &Site,
    wait_players: Duration,
    target_engine: EngineKind,
) -> Result<Timings, String> {
    std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
            rt.block_on(run_with_engine(c, site, wait_players, target_engine))
        })
        .join()
        .map_err(|_| "handover thread panicked".to_string())?
    })
}

/// How long a standby may take to report ready before the handover gives up and aborts it
/// (Gen2 under load: 181 s). A handover never waits without a limit.
const WARM_LIMIT: Duration = Duration::from_secs(900);
const LOCK_FILE: &str = "handover.lock";

/// One handover per map at a time: an exclusive lock on `hdir/handover.lock`, held until this
/// drops (or the process dies). Genesis, Dec 14 2026: a second handover started while the first
/// one's standby still waited for `go`, and both hung.
pub struct SiteLock(std::fs::File);

impl Drop for SiteLock {
    /// Closing the file is not enough: a program started meanwhile holds a copy of it for an instant.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn lock_site(hdir: &Path, label: &str) -> Result<SiteLock, String> {
    std::fs::create_dir_all(hdir).map_err(|e| e.to_string())?;
    let f = std::fs::File::create(hdir.join(LOCK_FILE)).map_err(|e| e.to_string())?;
    match f.try_lock() {
        Ok(()) => Ok(SiteLock(f)),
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
/// Resolves target engine from `ARK_ENGINE` (defaulting to `EngineKind::Cpp`).
pub async fn run(c: &Config, site: &Site, wait_players: Duration) -> Result<Timings, String> {
    let target_engine = EngineKind::resolve(None)?;
    run_with_engine(c, site, wait_players, target_engine).await
}

/// Switches `site` to a freshly started server process of `target_engine` (`Cpp` or `Rust`).
/// `wait_players`: how long to wait for everyone to be back and check their state (0 = don't).
/// Takes the map's handover lock, clears what an earlier run left (a standby waiting for a `go`
/// that will never come, a `request` nobody waits on), and on any failure before the swap
/// aborts its own standby (fail-closed!), leaving the outgoing server untouched.
pub async fn run_with_engine(
    c: &Config,
    site: &Site,
    wait_players: Duration,
    target_engine: EngineKind,
) -> Result<Timings, String> {
    let _lock = lock_site(&site.hdir, &site.label)?;
    let hdir = &site.hdir;
    let outgoing_engine = engine::read_active_engine(hdir);
    let _ = std::fs::remove_file(hdir.join("request"));
    let sp = hdir.join("standby.pid");
    if read_live_pid(&sp).is_some() {
        say(format!("{}: a standby from an earlier handover is still up; stopping it first", site.label));
        let _ = atomic_write(&hdir.join(HANDOVER_ABORT), "abort\n");
        let sp2 = sp.clone();
        if !wait_in(hdir, &["standby.pid"], Duration::from_secs(15), move || !sp2.exists()).await {
            return Err(format!("{}: the earlier standby did not stop within 15 s", site.label));
        }
    }
    let r = run_locked(c, site, wait_players, target_engine).await;
    if r.is_err() && !hdir.join("swapped").exists() {
        let _ = std::fs::remove_file(hdir.join("request"));
        cancel(site, outgoing_engine);
    }
    r
}

async fn run_locked(
    c: &Config,
    site: &Site,
    wait_players: Duration,
    target_engine: EngineKind,
) -> Result<Timings, String> {
    let label = site.label.as_str();
    let hdir = &site.hdir;
    let outgoing_engine = engine::read_active_engine(hdir);
    let direction = HandoverDirection::from_engines(outgoing_engine, target_engine);
    let mut phase = HandoverPhase::Idle;
    let mut tm = Timings {
        site: label.to_string(),
        outgoing_engine,
        target_engine,
        ..Default::default()
    };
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
    std::fs::create_dir_all(hdir).map_err(|e| e.to_string())?;
    for f in [HANDOVER_READY, HANDOVER_GO, HANDOVER_LIVE, "swap", "swapped", HANDOVER_ERROR, HANDOVER_ABORT, "warm.ark", "delta.ark"] {
        let _ = std::fs::remove_file(hdir.join(f));
    }
    for f in [players_file("before"), players_file("after"), LIVE_RECONNECT_DONE.into(), HANDOVER_THAW_REQ.into()] {
        let _ = std::fs::remove_file(site.state_dir.join(f));
    }

    // Best-effort pre-swap A2S OWNINGID snapshot (used to verify cutover on cross-engine hops).
    let qport = site.qport;
    tm.a2s_owning_id_before = tokio::task::spawn_blocking(move || {
        // The loopback test responder competes with every suite in the parallel gate.
        let timeout = if cfg!(test) { Duration::from_secs(3) } else { Duration::from_millis(400) };
        engine::query_a2s_owning_id(qport, timeout)
            .inspect_err(|err| eprintln!("[handover] pre-swap A2S snapshot on {qport} failed: {err}"))
            .ok()
            .map(|p| p.owning_id)
            .filter(|&id| id > 0)
    })
    .await
    .unwrap_or(None);

    // Warm-up:
    // - C++ -> C++ (default): identical to existing behavior (split warm/delta with players, live save when empty).
    // - C++ -> Rust / Rust -> Rust: `ark-server --standby-dir` warms physics/PGD/BP/save in background (~4 s)
    //   without binding live ports, then reloads the fresh post-SaveWorld `.ark` + profiles/tribes on `go`.
    // - Rust -> C++: flush Rust save via RCON `SaveWorld`, split wild dinos into `warm.ark` so C++ preloads them
    //   in background, then at cutover flush Rust again, verify `.ark` v9, and load `delta.ark` on C++ in <1 s.
    // DEAD-END: a full warm copy + binary diff: 31,703 of 46,383 objects changed in a 53 s warm-up (wild dinos move), 29 MB, 20.5 s to apply (non-wild split: 0.9 MB in 78 ms).
    let save_sig = |p: &Option<PathBuf>| p.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| Some((m.len(), m.modified().ok()?)));
    let (warm, delta) = (hdir.join("warm.ark"), hdir.join("delta.ark"));
    let had_players = !site.player_ids().await?.is_empty();

    if direction == HandoverDirection::RustToCpp {
        let t_pre = Instant::now();
        match save_world(site, if had_players { 1 } else { 0 }, EngineKind::Rust).await {
            Ok(how) => say(format!("{label}: pre-warm Rust save in {} ms ({how})", ms(t_pre))),
            Err(e) => return Err(format!("{label}: handover cancelled before warm-up, Rust save failed: {e}")),
        }
        if let Some(src) = site.save_file() {
            let s = src.clone();
            tokio::task::spawn_blocking(move || engine::verify_save_handoff(&s))
                .await
                .map_err(|e| e.to_string())??;
        }
    }

    let save = site.save_file();
    let sig_before = save_sig(&save);

    let (diff_mode, mode, req_spec) = match target_engine {
        EngineKind::Rust => {
            tm.mode = direction.as_str().into();
            (
                false,
                "tick",
                StandbyRequestSpec {
                    mode: "tick".into(),
                    engine: EngineKind::Rust,
                    warm: None,
                    delta: None,
                    save: save.clone(),
                },
            )
        }
        EngineKind::Cpp => {
            let want_split = had_players || direction == HandoverDirection::RustToCpp;
            let diff_mode = want_split
                && match &save {
                    Some(src) if arksplit::is_v9_save(src) => {
                        let (s, w) = (src.clone(), warm.clone());
                        tokio::task::spawn_blocking(move || arksplit::split_save(&s, Some(&w), None))
                            .await
                            .map_err(|e| e.to_string())?
                            .is_ok()
                    }
                    _ => false,
                };
            tm.mode = if direction == HandoverDirection::RustToCpp {
                if diff_mode { "rust->cpp" } else { "rust->cpp-loadworld" }
            } else if diff_mode {
                "split"
            } else if had_players {
                "loadworld"
            } else {
                "empty"
            }
            .into();
            let mode = if want_split && !diff_mode { "loadworld" } else { "tick" };
            let spec = StandbyRequestSpec {
                mode: mode.into(),
                engine: EngineKind::Cpp,
                warm: diff_mode.then(|| warm.clone()),
                delta: diff_mode.then(|| delta.clone()),
                save: None,
            };
            (diff_mode, mode, spec)
        }
    };
    phase.advance(HandoverPhase::Warming)?;
    // Atomic: the supervisor must never observe a half-written/empty request
    // (an empty read parses to the C++ default and would boot the wrong engine).
    atomic_write(&hdir.join("request"), &req_spec.format())?;
    say(format!(
        "{label}: new {} server warming up in the background ({}); players keep playing",
        target_engine, tm.mode
    ));

    let t_warm = Instant::now();
    let (h, ready_f, err_f, spid) = (hdir.clone(), hdir.join(HANDOVER_READY), hdir.join(HANDOVER_ERROR), hdir.join("standby.pid"));
    let ready: engine::ReadyReceipt = tokio::task::spawn_blocking(move || -> Result<engine::ReadyReceipt, String> {
        let watch = crate::wait::DirWatch::open(&h);
        let mut saw_pid = false;
        loop {
            if let Ok(err) = std::fs::read_to_string(&err_f)
                && !err.trim().is_empty()
            {
                return Err(format!("standby failed: {}", err.trim()));
            }
            if let Ok(raw) = std::fs::read_to_string(&ready_f)
                && !raw.trim().is_empty()
            {
                return Ok(engine::parse_ready_receipt(&raw));
            }
            // The supervisor writes standby.pid atomically; an empty or half-read file is "not
            // yet", never "exited" (that misread orphaned Genesis's standby on Dec 14 2026).
            match parse_standby_pid(std::fs::read_to_string(&spid).ok().as_deref()) {
                StandbyPid::Pid(p) => {
                    saw_pid = true;
                    #[cfg(target_os = "linux")]
                    if !Path::new(&format!("/proc/{p}")).exists() {
                        return Err("standby exited before it was ready".into());
                    }
                    let _ = p;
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
    phase.advance(HandoverPhase::Ready)?;
    tm.warm_ms = ms(t_warm);
    tm.standby_rss_mb = ready.rss_mb;
    say(format!(
        "{label}: new {} server ready in {:.1} s (pid {:?}, steam_id {:?}, engine={:?}, ports={:?}/{:?}/{:?}, mods={}, boot_ms={:?})",
        target_engine,
        tm.warm_ms as f64 / 1000.0,
        ready.pid,
        ready.steam_id_str,
        ready.engine,
        ready.port,
        ready.query_port,
        ready.rcon_port,
        ready.active_mods.len(),
        ready.boot_ms,
    ));
    if let Err(msg) = verify_standby_engine(target_engine, ready.engine) {
        cancel(site, outgoing_engine);
        return Err(format!("{label}: {msg}; handover cancelled before anything changed"));
    }

    let before_ids = match site.player_ids().await {
        Ok(ids) => ids,
        Err(e) => {
            cancel(site, outgoing_engine);
            return Err(format!("{e}; handover cancelled before anything changed"));
        }
    };
    if direction == HandoverDirection::CppToCpp
        && !diff_mode
        && mode == "tick"
        && (!before_ids.is_empty() || save_sig(&site.save_file()) != sig_before)
    {
        say(format!("{label}: someone joined during the empty-map warm-up; starting over with a players-on handover"));
        let _ = atomic_write(&hdir.join(HANDOVER_ABORT), "abort\n");
        let sp = hdir.join("standby.pid");
        wait_in(hdir, &["standby.pid"], Duration::from_secs(10), move || !sp.exists()).await;
        return Box::pin(run_locked(c, site, wait_players, target_engine)).await;
    }
    tm.players = before_ids.len();

    // Pause: players are told to reconnect and their input stops before the save, so the save holds everything.
    // Both stock C++ (`livemods`) and native Rust (`ark-server` HandoverHook) consume `live-reconnect.txt`.
    let t_out = Instant::now();
    if tm.players > 0 {
        let done = site.state_dir.join(LIVE_RECONNECT_DONE);
        atomic_write(&site.state_dir.join(LIVE_RECONNECT_TXT), &format_reconnect(&site.game_addr, site.qport, &site.server_password))?;
        let d = done.clone();
        if wait_in(&site.state_dir, &[LIVE_RECONNECT_DONE], Duration::from_secs(3), move || d.exists()).await {
            let raw = std::fs::read_to_string(&done).unwrap_or_default();
            tm.pause_ms = Some(ms(t_out));
            if kv_get(&raw, "game_paused").is_none_or(|v| v == "0") {
                say(format!("{label}: outgoing {} could not pause game input ({}); saving anyway", outgoing_engine, raw.replace('\n', " ")));
            }
        } else {
            let _ = std::fs::remove_file(site.state_dir.join(LIVE_RECONNECT_TXT));
            say(format!("{label}: outgoing {} did not confirm the pause in 3 s; saving with input still on", outgoing_engine));
        }
    }

    let need_save = tm.players > 0 || diff_mode || direction.is_cross_engine() || target_engine == EngineKind::Rust;
    let t_save = Instant::now();
    if need_save {
        phase.advance(HandoverPhase::Saving)?;
        match save_world(site, tm.players, outgoing_engine).await {
            Ok(how) => say(format!("{label}: saved in {} ms ({how})", ms(t_save))),
            Err(e) => {
                let _ = phase.advance(HandoverPhase::Aborted);
                cancel(site, outgoing_engine);
                return Err(format!("{label}: handover cancelled, the save failed: {e}"));
            }
        }
    }
    tm.save_ms = ms(t_save);

    let fresh_save = site.save_file();
    if direction.is_cross_engine() || target_engine == EngineKind::Rust {
        let Some(ref src) = fresh_save else {
            let _ = phase.advance(HandoverPhase::Aborted);
            cancel(site, outgoing_engine);
            return Err(format!("{label}: handover cancelled, no .ark save file on disk after SaveWorld"));
        };
        let s = src.clone();
        match tokio::task::spawn_blocking(move || engine::verify_save_handoff(&s))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        {
            Ok(census) => {
                tm.save_objects_before = Some(census.objects);
                say(format!(
                    "{label}: verified .ark v9 ({} bytes, {} objs, {} wild, {} tamed, {} pawns, {} items, {} owned, {} profiles, {} tribes)",
                    census.save_bytes,
                    census.objects,
                    census.wild_creatures,
                    census.tamed_creatures,
                    census.player_pawns,
                    census.items,
                    census.owned_other,
                    census.profiles,
                    census.tribes
                ));
            }
            Err(e) => {
                let _ = phase.advance(HandoverPhase::Aborted);
                cancel(site, outgoing_engine);
                return Err(format!("{label}: handover cancelled, save verification failed: {e}"));
            }
        }
    }

    let t_delta = Instant::now();
    if diff_mode {
        let Some(src) = fresh_save.clone() else {
            cancel(site, outgoing_engine);
            return Err(format!("{label}: save file vanished after SaveWorld"));
        };
        let d = delta.clone();
        match tokio::task::spawn_blocking(move || arksplit::split_save(&src, None, Some(&d))).await.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(st) => say(format!("{label}: delta {} KB ({} of {} objects) in {} ms", st.delta_bytes / 1024, st.delta_objects, st.total_objects, ms(t_delta))),
            Err(e) => {
                cancel(site, outgoing_engine);
                return Err(format!("{label}: handover cancelled, no delta: {e}"));
            }
        }
    }
    tm.delta_ms = ms(t_delta);

    // arkfix rewrites `ready` once the parked standby's Steam logon finishes; ark-server sets steam_id on boot.
    let ready_latest = engine::parse_ready_receipt(&std::fs::read_to_string(hdir.join(HANDOVER_READY)).unwrap_or_default());
    tm.steam_id_before_swap = ready_latest.owning_id.is_some();

    let swap_body = if target_engine == EngineKind::Rust {
        let fresh_dir = fresh_save.as_deref().and_then(|p| p.parent().map(PathBuf::from));
        SwapSignal {
            save: fresh_save.clone(),
            save_dir: fresh_dir,
        }
        .format_swap()
    } else {
        "swap\n".to_string()
    };

    phase.advance(HandoverPhase::Swapping)?;
    let t_swap = Instant::now();
    // Atomic for the same reason as `request`: the swap body carries the fresh save path.
    atomic_write(&hdir.join("swap"), &swap_body)?;
    let sf = hdir.join("swapped");
    if !wait_in(hdir, &["swapped"], Duration::from_secs(10), move || sf.exists()).await {
        let _ = phase.advance(HandoverPhase::Failed);
        cancel(site, outgoing_engine);
        return Err(format!("{label}: supervisor did not confirm the swap within 10 s"));
    }
    let (h2, lf, ef) = (hdir.clone(), hdir.join(HANDOVER_LIVE), hdir.join(HANDOVER_ERROR));
    let live_wait = Duration::from_secs(if mode == "tick" { 15 } else { 5 });
    let live: Option<Result<engine::LiveReceipt, String>> = tokio::task::spawn_blocking(move || {
        wait_until_in_dir(&h2, &[HANDOVER_LIVE, HANDOVER_ERROR], live_wait, || {
            if let Ok(err) = std::fs::read_to_string(&ef) {
                return Some(Err(err));
            }
            Some(Ok(engine::parse_live_receipt(&std::fs::read_to_string(&lf).ok()?)))
        })
    })
    .await
    .map_err(|e| e.to_string())?;
    let mut live_owning_id: Option<u64> = None;
    match live {
        Some(Ok(info)) => {
            tm.resume_ms = info.resume_ms;
            tm.live_rss_mb = info.rss_mb;
            tm.live_objects_after = info.objects_loaded;
            live_owning_id = info.owning_id;
            say(format!(
                "{label}: live receipt pid={:?} steam_id={:?} engine={:?} resume_ms={:?} rss_mb={:?} objs={:?}",
                info.pid, info.steam_id_str, info.engine, info.resume_ms, info.rss_mb, info.objects_loaded
            ));
            if let (Some(before_objs), Some(after_objs)) = (tm.save_objects_before, tm.live_objects_after)
                && after_objs < before_objs
            {
                let _ = phase.advance(HandoverPhase::Failed);
                return Err(format!(
                    "{label}: incoming {target_engine} server loaded fewer objects ({after_objs}) than saved ({before_objs})"
                ));
            }
        }
        Some(Err(e)) => {
            let _ = phase.advance(HandoverPhase::Failed);
            return Err(format!("{label}: new server failed after the swap: {}", e.trim()));
        }
        None => {}
    }
    tm.swap_ms = ms(t_swap);

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if site.rcon("ListPlayers", Duration::from_secs(2)).await.is_ok() {
            break;
        }
        if let Ok(err) = std::fs::read_to_string(hdir.join(HANDOVER_ERROR)) {
            let _ = phase.advance(HandoverPhase::Failed);
            return Err(format!("{label}: new server failed after the swap: {}", err.trim()));
        }
        if Instant::now() > deadline {
            let _ = phase.advance(HandoverPhase::Failed);
            return Err(format!("{label}: new server did not answer RCON within 90 s of the swap"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tm.rcon_ms = ms(t_swap);

    if direction.is_cross_engine() || target_engine == EngineKind::Rust {
        let old_id = tm.a2s_owning_id_before;
        let expected_id = live_owning_id.or(ready_latest.owning_id);
        let probe = tokio::task::spawn_blocking(move || {
            engine::wait_for_a2s_owning_id(qport, old_id, expected_id, Duration::from_secs(15))
        })
        .await
        .map_err(|e| e.to_string())??;
        tm.a2s_owning_id_after = Some(probe.owning_id);
        say(format!(
            "{label}: A2S OWNINGID verified ({:?} -> {}) server='{}' map={} game_port={} players={}/{} rules={} on port {qport}",
            old_id,
            probe.owning_id,
            probe.server_name,
            probe.map_name,
            probe.game_port,
            probe.players,
            probe.max_players,
            probe.rules.len(),
        ));
    }
    phase.advance(HandoverPhase::Live)?;

    if tm.players > 0 {
        tm.out_ms = Some(ms(t_out));
    }
    say(format!("{label}: new {} server live {} ms after the swap", target_engine, tm.rcon_ms));
    for f in [&warm, &delta, &hdir.join(HANDOVER_LIVE)] {
        let _ = std::fs::remove_file(f);
    }
    if let Some(map) = &site.cluster_map {
        let h = gate::hash_file(&c.map_arkfix_so(map)).unwrap_or_default();
        gate::record_live_change(
            c,
            &gate::default_actor(),
            map,
            "handover",
            &format!("seamless handover ({})", direction.as_str()),
            &h,
            "applied",
            &format!("players {} | out {:?} ms", tm.players, tm.out_ms),
        );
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
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn one_handover_per_map_and_a_half_written_pid_is_not_a_dead_standby() {
        let dir = std::env::temp_dir().join(format!("ark-handover-lock-{}", std::process::id()));
        let first = lock_site(&dir, "Genesis").unwrap();
        let second = lock_site(&dir, "Genesis").err().unwrap();
        assert!(second.contains("already running"), "{second}");
        drop(first);
        assert!(lock_site(&dir, "Genesis").is_ok(), "the lock goes with its handover");
        // Programs start all the time beside a handover, and each holds this one's files for an instant.
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = std::process::Command::new("true").status();
                    }
                });
            }
            let refused = (0..2000).filter(|_| lock_site(&dir, "Genesis").is_err()).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(refused, 0, "of 2000 handovers, one after another");
        });
        assert_eq!(parse_standby_pid(Some("")), StandbyPid::None);
        assert_eq!(parse_standby_pid(None), StandbyPid::None);
        assert_eq!(parse_standby_pid(Some("719874\n")), StandbyPid::Pid(719874));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, UdpSocket};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[test]
    fn summary_says_whether_the_standby_had_its_steam_id_before_the_swap() {
        let mut tm = Timings { site: "testmap:hspeed".into(), mode: "empty".into(), ..Default::default() };
        assert!(tm.summary().contains("| rcon 0 ms | steam id after the swap | out - ms |"));
        assert!(!tm.summary().contains("| engine "), "default C++ summary stays unchanged");
        tm.steam_id_before_swap = true;
        assert!(tm.summary().contains("| steam id before the swap |"));
        tm.target_engine = EngineKind::Rust;
        assert!(tm.summary().contains("| engine cpp->rust"));
    }

    fn synthetic_v9_save_bytes() -> Vec<u8> {
        let push_fstr = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
            b.push(0);
        };
        let push_fname = |b: &mut Vec<u8>, idx: i32| {
            b.extend_from_slice(&idx.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
        };
        let names = ["None", "Dodo_Character_BP_C", "ShooterGameState"];
        let mut prop_blobs = Vec::new();
        for _ in 0..2 {
            let mut b = Vec::new();
            push_fname(&mut b, 1); // None terminator
            prop_blobs.push(b);
        }
        let classes = [2i32, 3]; // 1 wild dino + 1 singleton
        let mut out = Vec::new();
        out.extend_from_slice(&9u16.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes()); // hib_off
        out.extend_from_slice(&0i32.to_le_bytes()); // should_hib
        out.extend_from_slice(&0i32.to_le_bytes()); // name_off
        out.extend_from_slice(&0i32.to_le_bytes()); // prop_off
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&(classes.len() as i32).to_le_bytes());
        let mut poff = 0i32;
        for (i, &cls) in classes.iter().enumerate() {
            out.extend_from_slice(&[0u8; 16]);
            push_fname(&mut out, cls);
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&poff.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            poff += prop_blobs[i].len() as i32;
        }
        let hib_off = out.len() as i32;
        out.extend_from_slice(&[0u8; 16]);
        let name_off = out.len() as i32;
        out.extend_from_slice(&(names.len() as i32).to_le_bytes());
        for n in names {
            push_fstr(&mut out, n);
        }
        let prop_off = out.len() as i32;
        for b in prop_blobs {
            out.extend_from_slice(&b);
        }
        out[2..6].copy_from_slice(&hib_off.to_le_bytes());
        out[10..14].copy_from_slice(&name_off.to_le_bytes());
        out[14..18].copy_from_slice(&prop_off.to_le_bytes());
        out
    }

    fn spawn_mock_rcon(save_path: PathBuf, stop: Arc<AtomicBool>) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let save_bytes = synthetic_v9_save_bytes();
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut len_buf = [0u8; 4];
                        while sock.read_exact(&mut len_buf).is_ok() {
                            let len = i32::from_le_bytes(len_buf) as usize;
                            let mut payload = vec![0u8; len];
                            if sock.read_exact(&mut payload).is_err() {
                                break;
                            }
                            let id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                            let kind = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                            let body = String::from_utf8_lossy(&payload[8..len.saturating_sub(2)]).to_string();
                            let write_pkt = |s: &mut std::net::TcpStream, pid: i32, pkind: i32, text: &str| {
                                let mut p = Vec::new();
                                let body_bytes = text.as_bytes();
                                let pkt_len = (4 + 4 + body_bytes.len() + 2) as i32;
                                p.extend_from_slice(&pkt_len.to_le_bytes());
                                p.extend_from_slice(&pid.to_le_bytes());
                                p.extend_from_slice(&pkind.to_le_bytes());
                                p.extend_from_slice(body_bytes);
                                p.extend_from_slice(&[0, 0]);
                                let _ = s.write_all(&p);
                            };
                            if kind == 3 {
                                // SERVERDATA_AUTH -> AUTH_RESPONSE
                                write_pkt(&mut sock, id, 2, "");
                            } else if kind == 2 {
                                let reply = if body.eq_ignore_ascii_case("SaveWorld") {
                                    // Advance mtime cleanly by writing a fresh temp + rename.
                                    std::thread::sleep(Duration::from_millis(20));
                                    let tmp = save_path.with_extension("tmp");
                                    let _ = std::fs::write(&tmp, &save_bytes);
                                    let _ = std::fs::rename(&tmp, &save_path);
                                    "World Saved"
                                } else {
                                    "No Players Connected"
                                };
                                write_pkt(&mut sock, id, 0, reply);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (port, handle)
    }

    fn spawn_mock_a2s(owning_id: Arc<AtomicU64>, stop: Arc<AtomicBool>) -> (u16, std::thread::JoinHandle<()>) {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while !stop.load(Ordering::Relaxed) {
                if let Ok((n, from)) = sock.recv_from(&mut buf)
                    && n >= 5
                {
                    let oid = owning_id.load(Ordering::Relaxed);
                    if buf[4] == b'T' {
                        let mut info = Vec::new();
                        info.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, b'I', 17]);
                        info.extend_from_slice(b"MockServer\0TheIsland\0ark\0ARK\0");
                        info.extend_from_slice(&0u16.to_le_bytes());
                        info.extend_from_slice(&[0, 10, 0, b'd', b'l', 0, 0]);
                        info.extend_from_slice(b"361.7\0");
                        info.push(0x80 | 0x10);
                        info.extend_from_slice(&7821u16.to_le_bytes());
                        info.extend_from_slice(&oid.to_le_bytes());
                        let _ = sock.send_to(&info, from);
                    } else if buf[4] == b'V' {
                        let mut rules = Vec::new();
                        rules.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, b'E']);
                        rules.extend_from_slice(&1u16.to_le_bytes());
                        rules.extend_from_slice(b"OWNINGID\0");
                        rules.extend_from_slice(oid.to_string().as_bytes());
                        rules.push(0);
                        let _ = sock.send_to(&rules, from);
                    }
                }
            }
        });
        (port, handle)
    }

    #[test]
    fn mock_bidirectional_cpp_to_rust_to_cpp_and_fail_closed_abort() {
        let root = std::env::temp_dir().join(format!("ark-bidir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let state_dir = root.join("state");
        let hdir = root.join("handover");
        let save_dir = root.join("save");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&hdir).unwrap();
        std::fs::create_dir_all(&save_dir).unwrap();
        let save_path = save_dir.join("TheIsland.ark");
        std::fs::write(&save_path, synthetic_v9_save_bytes()).unwrap();
        std::fs::write(save_dir.join("76561198000000001.arkprofile"), b"profile-bytes").unwrap();
        std::fs::write(save_dir.join("12345.arktribe"), b"tribe-bytes").unwrap();
        // Mark supervisor alive using current test process PID.
        std::fs::write(state_dir.join("supervisor.pid"), format!("{}\n", std::process::id())).unwrap();
        engine::write_active_engine(&hdir, EngineKind::Cpp).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let a2s_id = Arc::new(AtomicU64::new(90200011111111111));
        let (rcon_port, rcon_h) = spawn_mock_rcon(save_path.clone(), stop.clone());
        let (qport, a2s_h) = spawn_mock_a2s(a2s_id.clone(), stop.clone());

        let cfg = crate::config::tests::sample_config();
        let site = Site {
            label: "testmap:mockrt".into(),
            cluster_map: None,
            state_dir: state_dir.clone(),
            hdir: hdir.clone(),
            save_paths: vec![save_path.clone()],
            rcon_port,
            admin_password: "pw".into(),
            game_addr: "127.0.0.1:7821".into(),
            qport,
            server_password: String::new(),
        };

        // --- 1. Fail-closed abort when standby reports error ---
        {
            let h = hdir.clone();
            let sup = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if h.join("request").exists() {
                        let _ = std::fs::remove_file(h.join("request"));
                        let _ = atomic_write(&h.join(HANDOVER_ERROR), "mock standby boot error\n");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let err = run_blocking_with_engine(&cfg, &site, Duration::ZERO, EngineKind::Rust).unwrap_err();
            sup.join().unwrap();
            assert!(err.contains("mock standby boot error"), "{err}");
            assert!(hdir.join(HANDOVER_ABORT).exists(), "fail-closed abort must be written");
            assert!(!hdir.join("swapped").exists(), "must not swap on error");
            assert_eq!(engine::read_active_engine(&hdir), EngineKind::Cpp);
        }

        // --- 2. C++ -> Rust handover ---
        {
            let h = hdir.clone();
            let a2s_id2 = a2s_id.clone();
            let rust_sid = 90200022222222222u64;
            let sup = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut requested = false;
                while Instant::now() < deadline {
                    if !requested && let Ok(raw) = std::fs::read_to_string(h.join("request")) {
                        let parsed = StandbyRequestSpec::parse(&raw);
                        assert_eq!(parsed.engine, EngineKind::Rust);
                        let _ = std::fs::remove_file(h.join("request"));
                        let _ = atomic_write(&h.join("standby.pid"), &format!("{}\n", std::process::id()));
                        let ready_json = format!(
                            "{{\"pid\":{},\"steam_id\":\"{rust_sid}\",\"owning_id\":\"{rust_sid}\",\"rss_mb\":612.5,\"boot_ms\":120.0,\"engine\":\"rust\",\"mode\":\"tick\"}}\n",
                            std::process::id()
                        );
                        let _ = atomic_write(&h.join(HANDOVER_READY), &ready_json);
                        requested = true;
                    }
                    if requested && let Ok(swap_raw) = std::fs::read_to_string(h.join("swap")) {
                        let sig = SwapSignal::parse(&swap_raw);
                        assert!(sig.save.is_some(), "Rust swap must pass fresh save path");
                        let _ = std::fs::remove_file(h.join("swap"));
                        let _ = atomic_write(&h.join(HANDOVER_GO), &sig.format_go());
                        let _ = engine::write_active_engine(&h, EngineKind::Rust);
                        a2s_id2.store(rust_sid, Ordering::Relaxed);
                        let _ = std::fs::remove_file(h.join("standby.pid"));
                        let _ = atomic_write(&h.join("swapped"), &format!("{}\n", std::process::id()));
                        let live_json = format!(
                            "{{\"pid\":{},\"owning_id\":\"{rust_sid}\",\"resume_ms\":310.5,\"rss_mb\":640.0,\"objects_loaded\":2,\"engine\":\"rust\"}}\n",
                            std::process::id()
                        );
                        let _ = atomic_write(&h.join(HANDOVER_LIVE), &live_json);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let tm = run_blocking_with_engine(&cfg, &site, Duration::ZERO, EngineKind::Rust).unwrap();
            sup.join().unwrap();
            assert_eq!(tm.outgoing_engine, EngineKind::Cpp);
            assert_eq!(tm.target_engine, EngineKind::Rust);
            assert_eq!(tm.a2s_owning_id_before, Some(90200011111111111));
            assert_eq!(tm.a2s_owning_id_after, Some(90200022222222222));
            assert_eq!(tm.save_objects_before, Some(2));
            assert_eq!(tm.live_objects_after, Some(2));
            assert_eq!(tm.resume_ms, Some(310.5));
            assert!(tm.steam_id_before_swap);
            assert_eq!(engine::read_active_engine(&hdir), EngineKind::Rust);
        }

        // --- 3. Rust -> C++ handover ---
        {
            // Leave a stale arkfix-loaded.json to prove Rust outgoing ignores it and uses RCON SaveWorld directly.
            std::fs::write(state_dir.join(ARKFIX_LOADED_JSON), "{\"pid\":1}\n").unwrap();
            let h = hdir.clone();
            let a2s_id3 = a2s_id.clone();
            let cpp_sid = 90200033333333333u64;
            let sup = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut requested = false;
                while Instant::now() < deadline {
                    if !requested && let Ok(raw) = std::fs::read_to_string(h.join("request")) {
                        let parsed = StandbyRequestSpec::parse(&raw);
                        assert_eq!(parsed.engine, EngineKind::Cpp);
                        assert!(parsed.warm.is_some(), "Rust -> C++ should split warm.ark");
                        assert!(parsed.delta.is_some(), "Rust -> C++ should split delta.ark");
                        let _ = std::fs::remove_file(h.join("request"));
                        let _ = atomic_write(&h.join("standby.pid"), &format!("{}\n", std::process::id()));
                        let _ = atomic_write(
                            &h.join(HANDOVER_READY),
                            &format!("pid={}\nowning_id={cpp_sid}\n", std::process::id()),
                        );
                        requested = true;
                    }
                    if requested && h.join("swap").exists() {
                        let _ = std::fs::remove_file(h.join("swap"));
                        let _ = atomic_write(&h.join(HANDOVER_GO), "go\n");
                        let _ = engine::write_active_engine(&h, EngineKind::Cpp);
                        a2s_id3.store(cpp_sid, Ordering::Relaxed);
                        let _ = std::fs::remove_file(h.join("standby.pid"));
                        let _ = atomic_write(&h.join("swapped"), &format!("{}\n", std::process::id()));
                        let _ = atomic_write(
                            &h.join(HANDOVER_LIVE),
                            &format!("pid={}\nowning_id={cpp_sid}\nresume_ms=420.0\n", std::process::id()),
                        );
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let tm = run_blocking_with_engine(&cfg, &site, Duration::ZERO, EngineKind::Cpp).unwrap();
            sup.join().unwrap();
            assert_eq!(tm.outgoing_engine, EngineKind::Rust);
            assert_eq!(tm.target_engine, EngineKind::Cpp);
            assert_eq!(tm.a2s_owning_id_before, Some(90200022222222222));
            assert_eq!(tm.a2s_owning_id_after, Some(90200033333333333));
            assert_eq!(tm.save_objects_before, Some(2));
            assert_eq!(tm.resume_ms, Some(420.0));
            assert_eq!(engine::read_active_engine(&hdir), EngineKind::Cpp);
        }

        stop.store(true, Ordering::Relaxed);
        let _ = rcon_h.join();
        let _ = a2s_h.join();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_standby_engine_refuses_wrong_or_stale_supervisor_receipt() {
        assert!(verify_standby_engine(EngineKind::Rust, Some(EngineKind::Rust)).is_ok());
        assert!(verify_standby_engine(EngineKind::Cpp, Some(EngineKind::Cpp)).is_ok());
        assert!(verify_standby_engine(EngineKind::Cpp, None).is_ok());
        let err = verify_standby_engine(EngineKind::Rust, None).unwrap_err();
        assert!(err.contains("older"), "got: {err}");
        let err2 = verify_standby_engine(EngineKind::Rust, Some(EngineKind::Cpp)).unwrap_err();
        assert!(err2.contains("rust"), "got: {err2}");
        assert!(verify_standby_engine(EngineKind::Cpp, Some(EngineKind::Rust)).is_err());
    }
}

/// Ensures the standby actually booted the requested engine before swapping.
/// Catches a stale `ark supervise` process (running an older pre-Rust binary)
/// that silently ignores `engine=rust` and boots C++ with `engine=None`.
fn verify_standby_engine(target: EngineKind, reported: Option<EngineKind>) -> Result<(), String> {
    match (target, reported) {
        (EngineKind::Rust, Some(EngineKind::Rust)) => Ok(()),
        (EngineKind::Rust, other) => Err(format!(
            "requested rust standby, but supervisor reported engine={other:?} \
             (the running map supervisor may be an older 'ark' binary and needs a restart)"
        )),
        (EngineKind::Cpp, Some(EngineKind::Rust)) => {
            Err("requested cpp standby, but supervisor reported engine=Some(Rust)".into())
        }
        (EngineKind::Cpp, _) => Ok(()),
    }
}
