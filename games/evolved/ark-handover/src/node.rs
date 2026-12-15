//! Live handover-capable native ASE server node (`src/node.rs`).
//!
//! Boots real `ark-world`, `ark-mods-runtime` (VFS + ordered `-ActiveMods` + INI + stacked
//! `PrimalGameData`), `ark-save` (`.ark` v9 + `.arkprofile` + `.arktribe`), and `ark-server-net`
//! (real UDP game socket, UDP Steam A2S responder with unique `OWNINGID` + `MOD0_s..MOD<n>_s`,
//! and TCP Source RCON). Supports both direct active boot and OpenARK's standby gate protocol
//! (`standby.req` -> background warm -> `ready` JSON/KV -> `go`/`abort` -> identical-port
//! socket takeover -> `live`).

use crate::gate::{
    GateDecision, HANDOVER_SAVE_DONE, HANDOVER_SAVE_REQ, HANDOVER_THAW_REQ, HandoverEngine,
    LiveReceipt, RELEASE_SOCKETS_REQ, ReadyReceipt, SOCKETS_RELEASED, StandbyGate, StandbyMode,
    StandbyRequest, WireFormat,
};
use crate::{atomic_write_bytes, atomic_write_str, current_rss_mib};
use ark_mods_runtime::ini::ServerConfig;
use ark_mods_runtime::pgd::PrimalGameDataStack;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_mods_runtime::vfs::VirtualFs;
use ark_mods_runtime::ModRuntime;
use ark_server_net::a2s::{A2sState, A2sUdpServer};
use ark_server_net::bitstream::Guid;
use ark_server_net::control::HandshakeConfig;
use ark_server_net::rcon::RconServer;
use ark_server_net::server::UdpGameServer;
use ark_world::World;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BASE_PGD_VPATH: &str = "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP";

/// Configuration for running one live handover-capable server node process.
#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub map_name: String,
    pub bind_ip: String,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub rcon_password: String,
    pub steam_id: u64,
    pub active_mods: Vec<u64>,
    pub content_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub save_file: Option<PathBuf>,
    pub save_dir: Option<PathBuf>,
    pub save_out: Option<PathBuf>,
    pub control_dir: Option<PathBuf>,
    pub standby_dir: Option<PathBuf>,
    pub wire_format: WireFormat,
    pub max_idle_secs: u64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            map_name: "TheIsland".into(),
            bind_ip: "127.0.0.1".into(),
            port: 17777,
            query_port: 37015,
            rcon_port: 42330,
            rcon_password: "openark-handover-rcon".into(),
            steam_id: 90200010000000001,
            active_mods: Vec::new(),
            content_dir: None,
            config_dir: None,
            save_file: None,
            save_dir: None,
            save_out: None,
            control_dir: None,
            standby_dir: None,
            wire_format: WireFormat::Json,
            max_idle_secs: 600,
        }
    }
}

struct LoadedState {
    mod_runtime: ModRuntime,
    world: World,
    profiles: BTreeMap<String, ArkProfile>,
    tribes: BTreeMap<String, ArkTribe>,
    boot_ms: f64,
}

struct BoundSockets {
    udp: UdpGameServer,
    a2s: A2sUdpServer,
    rcon: RconServer,
    rcon_rx: mpsc::Receiver<RconMsg>,
}

struct RconMsg {
    cmd: String,
    reply_tx: mpsc::SyncSender<String>,
}

/// Runs one live native server node process (either directly active or starting parked at the
/// standby gate until `go` or `abort`).
pub fn run_node(mut cfg: NodeConfig) -> Result<(), String> {
    let t_boot = Instant::now();
    let standby_req = if let Some(ref hdir) = cfg.standby_dir {
        Some(StandbyRequest::load_from_dir_and_env(hdir)?)
    } else {
        None
    };

    // Merge standby request overrides (warm save, target ports, active mods, steam ID).
    let mut mode = StandbyMode::Tick;
    let mut initial_save = cfg.save_file.clone();
    let mut initial_save_dir = cfg.save_dir.clone();
    if let Some(ref req) = standby_req {
        mode = req.mode;
        if req.port > 0 {
            cfg.port = req.port;
        }
        if req.query_port > 0 {
            cfg.query_port = req.query_port;
        }
        if let Some(rp) = req.rcon_port {
            cfg.rcon_port = rp;
        }
        if !req.active_mods.is_empty() && cfg.active_mods.is_empty() {
            cfg.active_mods = req.active_mods.clone();
        }
        if let Some(sid) = req.requested_steam_id {
            cfg.steam_id = sid;
        }
        if initial_save.is_none() {
            initial_save = req.warm_save.clone().or_else(|| req.full_save.clone());
        }
        if initial_save_dir.is_none() {
            initial_save_dir = req.save_dir.clone();
        }
    }

    let mut state = load_server_state(&cfg, initial_save.as_deref(), initial_save_dir.as_deref(), t_boot)?;

    // If started in standby gate mode: write `ready` BEFORE touching live ports, then wait on `go`/`abort`.
    let mut resume_timer: Option<Instant> = None;
    let mut live_gate: Option<StandbyGate> = None;
    if let Some(ref hdir) = cfg.standby_dir {
        let mut gate = StandbyGate::new(hdir).with_format(cfg.wire_format);
        let mounted_ids: Vec<u64> = state
            .mod_runtime
            .vfs
            .mounted_mods()
            .iter()
            .map(|m| m.mod_id)
            .collect();
        let active_mods = if mounted_ids.is_empty() {
            cfg.active_mods.clone()
        } else {
            mounted_ids
        };
        let ready = ReadyReceipt {
            pid: std::process::id(),
            steam_id: cfg.steam_id,
            port: cfg.port,
            query_port: cfg.query_port,
            rcon_port: Some(cfg.rcon_port),
            active_mods,
            rss_mb: current_rss_mib(),
            boot_ms: state.boot_ms,
            engine: HandoverEngine::Rust,
            mode,
        };
        gate.write_ready(&ready)?;

        match gate.wait_for_go_or_abort(Duration::from_secs(cfg.max_idle_secs))? {
            GateDecision::Abort { .. } => {
                // Fail-closed rollback: exit cleanly without ever touching live sockets!
                return Ok(());
            }
            GateDecision::Go {
                handoff_save,
                handoff_save_dir,
            } => {
                resume_timer = Some(Instant::now());
                // Reload the fresh frozen `.ark` v9 + `.arkprofile`/`.arktribe` handoff snapshot.
                let fresh_save = handoff_save.or_else(|| {
                    standby_req
                        .as_ref()
                        .and_then(|r| r.full_save.clone().or_else(|| r.delta_save.clone()))
                });
                let fresh_dir = handoff_save_dir
                    .or_else(|| fresh_save.as_deref().and_then(|p| p.parent().map(PathBuf::from)))
                    .or_else(|| initial_save_dir.clone());
                if let Some(ref sp) = fresh_save {
                    let bytes = std::fs::read(sp)
                        .map_err(|e| format!("read handoff save {}: {e}", sp.display()))?;
                    let (world, _) = World::load_save_bytes(&bytes)
                        .map_err(|e| format!("parse handoff save {}: {e}", sp.display()))?;
                    state.world = world;
                }
                if let Some(ref sd) = fresh_dir {
                    let (profiles, tribes) = load_profiles_tribes_from_dir(sd)?;
                    state.profiles = profiles;
                    state.tribes = tribes;
                }
                live_gate = Some(gate);
            }
        }
    }

    // Bind live UDP Game + UDP A2S (with our unique OWNINGID) + TCP RCON ports (retrying briefly
    // during socket takeover while the outgoing process finishes kernel socket close).
    let mut sockets = match bind_sockets_with_retry(&cfg, &state, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => {
            if let Some(mut g) = live_gate {
                let _ = g.write_error(&e);
            }
            return Err(e);
        }
    };

    if let Some(mut g) = live_gate {
        let resume_ms = resume_timer
            .map(|t| t.elapsed().as_secs_f64() * 1_000.0)
            .unwrap_or(0.0);
        let live = LiveReceipt {
            pid: std::process::id(),
            owning_id: cfg.steam_id,
            resume_ms,
            port: sockets.udp.local_addr().map(|a| a.port()).unwrap_or(cfg.port),
            query_port: sockets.a2s.local_addr().port(),
            rcon_port: Some(sockets.rcon.local_addr().port()),
            rss_mb: current_rss_mib(),
            objects_loaded: state.world.objects().len(),
            engine: HandoverEngine::Rust,
        };
        g.write_live(&live)?;
    }

    if let Some(ref cdir) = cfg.control_dir {
        std::fs::create_dir_all(cdir)
            .map_err(|e| format!("create control dir {}: {e}", cdir.display()))?;
        let _ = atomic_write_str(&cdir.join("active.pid"), &format!("{}\n", std::process::id()));
    }

    // Active serving loop: handle UDP game ticks, RCON commands, freeze/save, and fast socket release.
    let started = Instant::now();
    let max_life = Duration::from_secs(cfg.max_idle_secs);
    let mut frozen = false;
    let mut should_release = false;

    while !should_release && started.elapsed() < max_life {
        let now_s = started.elapsed().as_secs_f64();
        let _ = sockets.udp.poll_and_tick(1.0 / 30.0, now_s);

        // Process RCON commands.
        while let Ok(req) = sockets.rcon_rx.try_recv() {
            let trimmed = req.cmd.trim();
            let lower = trimmed.to_ascii_lowercase();
            let reply = if lower == "listplayers" {
                "No Players Connected".to_string()
            } else if lower == "serverstatus" {
                format!(
                    "pid={} owning_id={} map={} objects={} profiles={} tribes={} mods={} frozen={} rss={:.1}MiB",
                    std::process::id(),
                    cfg.steam_id,
                    cfg.map_name,
                    state.world.objects().len(),
                    state.profiles.len(),
                    state.tribes.len(),
                    cfg.active_mods.len(),
                    frozen,
                    current_rss_mib(),
                )
            } else if lower == "saveworld" {
                if let Some(ref out_p) = cfg.save_out {
                    match export_bundle(&state, out_p, out_p.parent()) {
                        Ok((bytes, ps, ts)) => {
                            format!("World Saved ({bytes} B, profiles={ps}, tribes={ts})")
                        }
                        Err(e) => format!("SaveWorld Error: {e}"),
                    }
                } else {
                    "World Saved".into()
                }
            } else if lower == "freeze" {
                frozen = true;
                "Frozen".into()
            } else if lower == "thaw" {
                frozen = false;
                "Thawed".into()
            } else if lower == "doexit" || lower == "releasesockets" {
                should_release = true;
                "Releasing sockets...".into()
            } else {
                sockets.udp.net.handle_rcon_command(trimmed)
            };
            let _ = req.reply_tx.send(reply);
        }

        // Process file-backed handover control commands in `control_dir`.
        if let Some(ref cdir) = cfg.control_dir {
            let thaw_p = cdir.join(HANDOVER_THAW_REQ);
            if thaw_p.exists() {
                let _ = std::fs::remove_file(&thaw_p);
                frozen = false;
            }

            let save_req_p = cdir.join(HANDOVER_SAVE_REQ);
            if let Ok(raw) = std::fs::read_to_string(&save_req_p) {
                let _ = std::fs::remove_file(&save_req_p);
                frozen = true;
                let (req_id, target_save, target_dir) = parse_save_req(&raw, cfg.save_out.as_deref());
                let t_save = Instant::now();
                let res = if let Some(ref tp) = target_save {
                    let td = target_dir.as_deref().or_else(|| tp.parent());
                    export_bundle(&state, tp, td)
                } else {
                    Err("no target save path specified".into())
                };
                let done_body = match res {
                    Ok((bytes, ps, ts)) => format!(
                        "id={req_id}\nok=true\nsave_ms={:.2}\nbytes={bytes}\nprofiles={ps}\ntribes={ts}\n",
                        t_save.elapsed().as_secs_f64() * 1_000.0
                    ),
                    Err(e) => format!("id={req_id}\nok=false\nerror={e}\n"),
                };
                let _ = atomic_write_str(&cdir.join(HANDOVER_SAVE_DONE), &done_body);
            }

            let rel_p = cdir.join(RELEASE_SOCKETS_REQ);
            if rel_p.exists() {
                let _ = std::fs::remove_file(&rel_p);
                should_release = true;
            }
        }

        if !should_release {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Fast deterministic socket release BEFORE writing `sockets-released` receipt!
    sockets.a2s.stop();
    sockets.rcon.stop();
    drop(sockets);

    if let Some(ref cdir) = cfg.control_dir {
        let _ = atomic_write_str(
            &cdir.join(SOCKETS_RELEASED),
            &format!("pid={}\nowning_id={}\n", std::process::id(), cfg.steam_id),
        );
    }
    Ok(())
}

fn load_server_state(
    cfg: &NodeConfig,
    save_file: Option<&Path>,
    save_dir: Option<&Path>,
    t_boot: Instant,
) -> Result<LoadedState, String> {
    let mut vfs = VirtualFs::new();
    if let Some(ref content_dir) = cfg.content_dir {
        let _ = vfs.mount_base_dir(content_dir);
        if let Some(sg) = content_dir.parent() {
            let sf = sg.join("SeekFreeContent");
            if sf.is_dir() {
                let _ = vfs.mount_seek_free_dir(&sf);
            }
        }
        if !cfg.active_mods.is_empty() {
            let mods_dir = content_dir.join("Mods");
            let _ = vfs.mount_mods_dir(&mods_dir, &cfg.active_mods);
        }
    }

    let config = if let Some(ref cdir) = cfg.config_dir {
        let gus = std::fs::read_to_string(cdir.join("GameUserSettings.ini")).unwrap_or_default();
        let game = std::fs::read_to_string(cdir.join("Game.ini")).unwrap_or_default();
        let engine = std::fs::read_to_string(cdir.join("Engine.ini")).ok();
        ServerConfig::from_ini_texts(&gus, &game, engine.as_deref())
    } else {
        ServerConfig::default()
    };

    let pgd = if vfs.is_empty() {
        PrimalGameDataStack::new()
    } else {
        PrimalGameDataStack::load_from_vfs(&vfs, Some(BASE_PGD_VPATH))
            .unwrap_or_else(|_| PrimalGameDataStack::new())
    };
    let mod_runtime = ModRuntime::new(vfs, config, pgd);

    let world = if let Some(sp) = save_file {
        let bytes = std::fs::read(sp).map_err(|e| format!("read save {}: {e}", sp.display()))?;
        let (w, _) = World::load_save_bytes(&bytes)
            .map_err(|e| format!("parse save {}: {e}", sp.display()))?;
        w
    } else {
        World::new()
    };

    let effective_save_dir = save_dir
        .map(PathBuf::from)
        .or_else(|| save_file.and_then(|p| p.parent().map(PathBuf::from)));
    let (profiles, tribes) = if let Some(ref dir) = effective_save_dir {
        load_profiles_tribes_from_dir(dir)?
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };

    Ok(LoadedState {
        mod_runtime,
        world,
        profiles,
        tribes,
        boot_ms: t_boot.elapsed().as_secs_f64() * 1_000.0,
    })
}

type LoadedProfilesAndTribes = (BTreeMap<String, ArkProfile>, BTreeMap<String, ArkTribe>);

fn load_profiles_tribes_from_dir(dir: &Path) -> Result<LoadedProfilesAndTribes, String> {
    let mut profiles = BTreeMap::new();
    let mut tribes = BTreeMap::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok((profiles, tribes));
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        match ext.as_str() {
            "arkprofile" => {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("read profile {}: {e}", path.display()))?;
                let p = ArkProfile::read(&bytes)
                    .map_err(|e| format!("decode profile {}: {e}", path.display()))?;
                profiles.insert(fname, p);
            }
            "arktribe" => {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("read tribe {}: {e}", path.display()))?;
                let t = ArkTribe::read(&bytes)
                    .map_err(|e| format!("decode tribe {}: {e}", path.display()))?;
                tribes.insert(fname, t);
            }
            _ => {}
        }
    }
    Ok((profiles, tribes))
}

fn export_bundle(
    state: &LoadedState,
    save_path: &Path,
    out_dir: Option<&Path>,
) -> Result<(usize, usize, usize), String> {
    let bytes = state.world.export_save_bytes();
    atomic_write_bytes(save_path, &bytes)?;
    let mut ps = 0usize;
    let mut ts = 0usize;
    if let Some(dir) = out_dir {
        for (fname, prof) in &state.profiles {
            atomic_write_bytes(&dir.join(fname), &prof.write())?;
            ps += 1;
        }
        for (fname, tribe) in &state.tribes {
            atomic_write_bytes(&dir.join(fname), &tribe.write())?;
            ts += 1;
        }
    }
    Ok((bytes.len(), ps, ts))
}

fn parse_save_req(
    raw: &str,
    default_save: Option<&Path>,
) -> (String, Option<PathBuf>, Option<PathBuf>) {
    let mut id = String::from("req");
    let mut save_path = default_save.map(PathBuf::from);
    let mut save_dir = None;
    for (i, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            match k.trim() {
                "id" => id = v.trim().to_string(),
                "save" => save_path = Some(PathBuf::from(v.trim())),
                "save_dir" => save_dir = Some(PathBuf::from(v.trim())),
                _ => {}
            }
        } else if i == 0 {
            id = t.to_string();
        }
    }
    (id, save_path, save_dir)
}

fn bind_sockets_with_retry(
    cfg: &NodeConfig,
    state: &LoadedState,
    timeout: Duration,
) -> Result<BoundSockets, String> {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::new();
    let mods_with_guids: Vec<(u64, Guid)> = if !state.mod_runtime.vfs.mounted_mods().is_empty() {
        state
            .mod_runtime
            .vfs
            .mounted_mods()
            .iter()
            .map(|m| (m.mod_id, m.identity.map(|i| Guid(i.guid)).unwrap_or(Guid::ZERO)))
            .collect()
    } else {
        cfg.active_mods.iter().map(|&id| (id, Guid::ZERO)).collect()
    };

    while Instant::now() < deadline {
        let game_bind = format!("{}:{}", cfg.bind_ip, cfg.port);
        let hs = HandshakeConfig {
            map_name: format!("/Game/Maps/{0}SubMaps/{0}", cfg.map_name),
            active_mods: mods_with_guids.clone(),
            ..HandshakeConfig::default()
        };
        let udp = match UdpGameServer::bind(&game_bind, hs) {
            Ok(u) => u,
            Err(e) => {
                last_err = format!("bind game {game_bind}: {e}");
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
        };
        let game_port = udp.local_addr().map(|a| a.port()).unwrap_or(cfg.port);
        let mut a2s_state = A2sState {
            server_name: format!("OpenARK Handover {}", cfg.map_name),
            map_name: cfg.map_name.clone(),
            game_port,
            server_steam_id: cfg.steam_id,
            mods: mods_with_guids.clone(),
            ..A2sState::default()
        };
        a2s_state
            .extra_rules
            .insert("OPENARK_NATIVE_i".into(), "1".into());
        let query_bind = format!("{}:{}", cfg.bind_ip, cfg.query_port);
        let a2s = match A2sUdpServer::bind(&query_bind, a2s_state) {
            Ok(a) => a,
            Err(e) => {
                last_err = format!("bind A2S {query_bind}: {e}");
                drop(udp);
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
        };
        let (rcon_tx, rcon_rx) = mpsc::channel::<RconMsg>();
        let rcon_bind = format!("{}:{}", cfg.bind_ip, cfg.rcon_port);
        let tx = rcon_tx.clone();
        let rcon = match RconServer::bind(&rcon_bind, cfg.rcon_password.clone(), move |cmd| {
            let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
            if tx
                .send(RconMsg {
                    cmd: cmd.to_string(),
                    reply_tx,
                })
                .is_err()
            {
                return "Server shutting down".into();
            }
            reply_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| "RCON timed out".into())
        }) {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("bind RCON {rcon_bind}: {e}");
                drop(a2s);
                drop(udp);
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
        };

        return Ok(BoundSockets {
            udp,
            a2s,
            rcon,
            rcon_rx,
        });
    }

    Err(format!(
        "failed to bind live sockets within {:.1} s ({last_err})",
        timeout.as_secs_f64()
    ))
}
