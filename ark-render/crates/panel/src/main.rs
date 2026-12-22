//! `ark` binary entrypoint: process verbs (serve, init, supervise, mcp, save tools) here;
//! every owner action goes through the command table (`api::COMMANDS`).
// The Linux server panel ships only on Linux; elsewhere only its tests build, so its
// Linux-only paths read as dead there. Linux CI builds it with `warnings = "deny"` and no allow.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]
mod analytics;
mod api;
mod arksplit;
mod auth;
mod bob;
mod bob_kb;
mod bootsync;
mod client_feed;
mod config;
mod dinos;
mod env;
mod gate;
mod handover;
mod http;
mod live_truth;
mod modinstall;
mod mods;
mod pack;
mod pelican;
mod people;
mod rent;
mod routes;
mod server;
mod settings_history;
mod settings_propose;
mod state;
mod steam;
mod testmap;
mod util;
mod wait;

use auth::{GoogleOAuth, hash_password};
use config::Config;
use state::{App, load_token, spawn_bob_chat_watcher, spawn_status_poller};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

/// The verbs `main` handles itself (process lifecycle and offline file tools, not owner actions).
/// `api::tests` fails when `main` matches a verb that is not listed here.
pub const PROCESS_VERBS: &[&str] = &["init", "supervise", "handover", "split-save", "unpack-mod", "serve", "mcp"];

pub const PROCESS_HELP: &str = "\
ark mcp                      MCP server over stdio (every command above as a tool)
ark serve                    run the website (the ark-panel service does this)
ark supervise <map>          run one map inside its systemd unit (start.sh does this; --engine rust|cpp)
ark handover <map|testmap>   seamless handover (--engine rust|cpp, --wait-players <secs>, --json)
ark init <ark_dir> <host>    write a first panel.json
ark split-save <src.ark> <warm.ark|-> <delta.ark|->
ark unpack-mod <id> <workshop dir> <mods dir>";

fn config_path() -> PathBuf {
    std::env::var_os("ARK_CONFIG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/srv/ark/panel.json"))
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let path = config_path();
    match a.first().map(String::as_str) {
        Some("init") if a.len() == 3 => {
            if path.exists() {
                eprintln!("{} already exists", path.display());
                std::process::exit(1);
            }
            let (owner, friend) = (util::random_password(), util::random_password());
            let c = Config {
                listen: "127.0.0.1:8080".into(),
                public_host: a[2].clone(),
                ark_dir: PathBuf::from(&a[1]),
                steamcmd: PathBuf::from(&a[1]).join("steamcmd/steamcmd.sh"),
                cluster_id: format!("ark-{}", util::random_token(8)),
                owner_password: hash_password(&owner),
                friend_password: hash_password(&friend),
                owner_emails: vec![],
                friend_emails: vec![],
                people: vec![],
                roles_on: false,
                signups_on: false,
                allow_password_login: None,
                friends_can_use_console: true,
                game: config::Game::new(util::random_password().replace('-', "")[..8].to_string(), util::random_token(12)),
                maps: config::DEFAULT_MAPS.iter().map(|m| m.to_string()).collect(),
                custom_maps: vec![],
                mods: vec![],
                hide_vanilla_reusable_engrams: true,
                hide_vanilla_splus_engrams: true,
                auto_engrams: None,
                auto_engrams_include_tek: None,
                admins: vec![],
                ark_whitelist_enabled: false,
                ark_whitelist: vec![],
                settings: Default::default(),
                map_settings: Default::default(),
                templates: vec![],
                extra_ini: Default::default(),
            };
            c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            println!("owner password: {owner}\nfriend password: {friend}\njoin password: {}", c.game.server_password);
        }
        Some("supervise") => {
            let c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            let parsed = handover::engine::parse_supervise_cli_args(&a[1..]).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(2);
            });
            let engine = handover::EngineKind::resolve(parsed.engine).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(2);
            });
            match parsed.target {
                handover::engine::SuperviseCliTarget::TestMap(name) => {
                    handover::supervise_testmap_with_engine(&c, &name, engine);
                }
                handover::engine::SuperviseCliTarget::ClusterMap(map) => {
                    handover::supervise_with_engine(&c, &map, engine);
                }
            }
        }
        Some("handover") => {
            let c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            let parsed = handover::engine::parse_handover_cli_args(&a[1..]).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(2);
            });
            let engine = handover::EngineKind::resolve(parsed.engine).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(2);
            });
            let site = handover::switch::Site::resolve(&c, &parsed.target).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(1);
            });
            match handover::switch::run_with_engine(&c, &site, parsed.wait_players, engine).await {
                Ok(tm) => {
                    if parsed.json {
                        println!("{}", serde_json::to_string(&tm).unwrap_or_default());
                    } else {
                        println!("{}", tm.summary());
                    }
                    if !tm.lost.is_empty() {
                        eprintln!("players lost state: {}", tm.lost.join("; "));
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("split-save") => {
            let a: Vec<String> = std::env::args().skip(2).collect();
            let (Some(src), Some(warm), Some(delta)) = (a.first(), a.get(1), a.get(2)) else {
                eprintln!("usage: ark split-save <src.ark> <warm.ark|-> <delta.ark|->");
                std::process::exit(2);
            };
            let warm_opt = (warm != "-").then(|| std::path::Path::new(warm));
            let delta_opt = (delta != "-").then(|| std::path::Path::new(delta));
            let t0 = Instant::now();
            match arksplit::split_save(std::path::Path::new(src), warm_opt, delta_opt) {
                Ok(st) => println!(
                    "split in {:.1} ms: total={} warm={} delta={} ({} bytes)",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    st.total_objects,
                    st.warm_objects,
                    st.delta_objects,
                    st.delta_bytes
                ),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("unpack-mod") => {
            let a: Vec<String> = std::env::args().skip(2).collect();
            let (Some(id), Some(src), Some(dst)) = (a.first().and_then(|s| s.parse().ok()), a.get(1), a.get(2)) else {
                eprintln!("usage: ark unpack-mod <id> <workshop dir> <mods dir>");
                std::process::exit(2);
            };
            match modinstall::unpack(std::path::Path::new(src), std::path::Path::new(dst), id) {
                Ok(n) => println!("{n} files"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("mcp") => {
            let c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            if let Err(e) = tokio::task::spawn_blocking(move || api::mcp::serve(&c)).await.unwrap() {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        Some("serve") => {
            let mut c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            if c.cluster_id.is_empty() {
                c.cluster_id = format!("ark-{}", util::random_token(8));
                c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            }
            let _ = std::fs::create_dir_all(&c.ark_dir);
            let _ = ark_contracts::friends::ensure_initialized(&c.friends_file());
            let token = load_token(&c.ark_dir);
            let listen = c.listen.clone();
            let google: Option<GoogleOAuth> = std::fs::read_to_string(c.ark_dir.join("google-oauth.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok());
            if google.is_some() {
                println!("Google Sign-In enabled");
            }
            let dev_test_user = std::env::var("ARK_DEV_TEST_USER").is_ok_and(|v| v == "1");
            if dev_test_user {
                if let Err(reason) = auth::dev_test_user_allowed(&listen, &c.public_host, google.is_some()) {
                    eprintln!("refusing to start: {reason}");
                    std::process::exit(2);
                }
                println!("DEV TEST USER enabled (loopback only, non-owner test session)");
            }
            let pelican = pelican::PelicanConfig::load(&c.ark_dir);
            if pelican.is_some() {
                println!("Pelican + Wings multi-game engine enabled");
            }
            let sessions = std::fs::read_to_string(c.ark_dir.join("sessions.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let app = Arc::new(App {
                path,
                token,
                google,
                dev_test_user,
                pelican,
                cfg: RwLock::new(c),
                sessions: Mutex::new(sessions),
                oauth_states: Mutex::default(),
                failures: Mutex::default(),
                friends_check_limits: Mutex::default(),
                events: tokio::sync::broadcast::channel(64).0,
                live_maps: RwLock::new(Vec::new()),
                poll_nudge: tokio::sync::Notify::new(),
                shutdown: tokio::sync::watch::channel(false).0,
            });
            // Every live (cluster) map must come back after a reboot: sync the enabled set
            // with the panel's map list, in the background so boot of the website never waits.
            {
                let boot_cfg = app.cfg();
                tokio::spawn(async move {
                    bootsync::sync_enabled_maps(&boot_cfg).await;
                });
            }
            // Keep the client payload feed on the latest release (Stage 93).
            client_feed::spawn(app.cfg());
            spawn_status_poller(app.clone());
            spawn_bob_chat_watcher(app.clone());
            live_truth::spawn_drift_watcher(app.clone());
            handover::boot_mods::spawn_watcher(app.clone());
            let shutdown_tx = app.shutdown.clone();
            let app_router = routes::router(app);
            let l = tokio::net::TcpListener::bind(&listen).await.unwrap_or_else(|e| panic!("{listen}: {e}"));
            println!("ark panel on http://{listen}");
            #[cfg(unix)]
            let shutdown = async move {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
                term.recv().await;
                server::jobs_finished().await;
                let _ = shutdown_tx.send(true);
            };
            #[cfg(not(unix))]
            let shutdown = async move {
                let _ = tokio::signal::ctrl_c().await;
                server::jobs_finished().await;
                let _ = shutdown_tx.send(true);
            };
            axum::serve(l, app_router).with_graceful_shutdown(shutdown).await.unwrap();
        }
        _ => {
            // `ark restart X | tail -2` closes stdout early: exit quietly instead of panicking on SIGPIPE.
            #[cfg(unix)]
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            let args = a.clone();
            let r = tokio::task::spawn_blocking(move || api::cli::run(&args, &path)).await.unwrap();
            if let Err(e) = r {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
}
