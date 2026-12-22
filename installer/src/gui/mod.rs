//! The app's state: what is installed, what is running, the join being
//! followed and the background jobs. `host` shows it in the window.

#![cfg(windows)]

use crate::cli::GuiLaunchArgs;
use crate::game::{Game, PatchModule};
use crate::launcher::{self, Preferences, Server};
use crate::patcher::{inspect_status, install_modules, uninstall_modules, GameStatus, PatcherConfig};
use std::path::{Path, PathBuf};

mod directory;
mod disk;
mod host;
mod library;
pub(crate) mod passwords;
mod play;
mod tiny_walkthrough;
use library::Library;

pub use host::run_gui;

/// The one line that says what is happening, and whether it is a warning.
pub fn status_footer_line(
    busy_message: Option<&str>,
    error_message: Option<&str>,
    game_status: Option<&crate::join_observer::ObservedStatus>,
    notice: Option<&str>,
    footer_hint: &str,
    needs_steam_restart: bool,
) -> (String, bool) {
    let watch_msg = game_status
        .filter(|s| s.snapshot.stage != ark_contracts::join::JoinStage::Idle)
        .map(|s| s.line.as_str());
    let watch_is_error = game_status.is_some_and(crate::join_observer::ObservedStatus::is_warning_or_error);
    let msg = busy_message
        .or(error_message)
        .or(watch_msg)
        .or(notice)
        .unwrap_or(if !footer_hint.is_empty() {
            footer_hint
        } else if needs_steam_restart {
            "Restart Steam once before launching."
        } else {
            ""
        });
    let is_warning = error_message.is_some() || watch_is_error || !footer_hint.is_empty();
    (msg.to_string(), is_warning)
}

/// Destructive action awaiting the in-app bottom-left Confirm card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfirmAction {
    UninstallPerf,
    UninstallTiny,
}

/// PC game-file sync classification for the Home "Your PC & Sync Status" card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncState {
    Synced,
    Behind,
    NeedsRepair,
    NotInstalled,
}

pub(super) fn classify_sync(installed_any: bool, installed: Option<u64>, bundled: Option<u64>, needs_repair: bool) -> SyncState {
    if needs_repair {
        SyncState::NeedsRepair
    } else if !installed_any || installed.is_none() {
        SyncState::NotInstalled
    } else if let (Some(i), Some(b)) = (installed, bundled) {
        if i < b {
            SyncState::Behind
        } else {
            SyncState::Synced
        }
    } else {
        SyncState::Synced
    }
}
struct AppState {
    prefs: Preferences,
    recent: Vec<Server>,
    lib: Library,
    /// Other keys the server list merged into each listed server (see `saved_password`).
    aliases: std::collections::HashMap<String, Vec<String>>,
    prompt: Option<Server>,
    password: String,
    password_visible: bool,
    /// Prompt: save the password once a join with it starts (on by default).
    password_remember: bool,
    /// Prompt: the prompted server already has a saved password (shows Forget).
    password_saved: bool,
    /// Sealed password store (`passwords::store_path`); `None` disables remembering.
    password_store: Option<PathBuf>,
    notice: Option<String>,
    game: Game,
    steam_root_override: Option<PathBuf>,
    game_dir_override: Option<PathBuf>,
    stream_dir_override: Option<PathBuf>,
    payload_dir_override: Option<PathBuf>,
    stream_origin_url: Option<String>,
    steam_running_override: Option<bool>,
    status: GameStatus,
    needs_steam_restart: bool,
    busy_message: Option<String>,
    error_message: Option<String>,
    screenshot_path: Option<PathBuf>,
    available_update: Option<crate::releases::ReleaseCandidate>,
    /// Update the player put off; a newer one is offered again.
    dismissed_update_tag: Option<String>,
    /// Removal waiting for a yes on the settings page.
    pending_confirm: Option<ConfirmAction>,
    /// Tag just installed; the relaunched copy is told via `OPENARK_UPDATED_TO`.
    pending_relaunch: Option<String>,
    /// A tag whose install did not change the running version; never auto-installed again this session.
    blocked_update_tag: Option<String>,
    relaunch_exe: Option<PathBuf>,
    last_update_check: std::time::Instant,
    /// Tiny Install walkthrough in progress (replaces the Play block while open).
    tiny_walk: Option<tiny_walkthrough::Walkthrough>,
    low_disk_space: Option<disk::LowDiskSpace>,
    /// Live launch/join observer (`openark-join-state.json` + legacy fallback).
    join_observer: Option<crate::join_observer::JoinObserver>,
    /// Exit code of the launched game, filled by its waiter thread.
    game_exit: Option<std::sync::Arc<std::sync::Mutex<Option<i64>>>>,
    /// Latest observer snapshot.
    game_status: Option<crate::join_observer::ObservedStatus>,
    /// Carried from `SetupTiny` into `LaunchGame` so both stages share one `join_id`.
    pending_join_handoff: Option<play::PendingJoinHandoff>,
    /// Set on close: the window is going away no matter what is running.
    closing: bool,
    /// Tripped on close so cooperative background work can stop.
    update_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    fn new(args: GuiLaunchArgs) -> Self {
        let mut state = Self {
            prefs: Default::default(),
            recent: Vec::new(),
            lib: Library::default(),
            aliases: Default::default(),
            prompt: None,
            password: String::new(),
            password_visible: false,
            password_remember: true,
            password_saved: false,
            password_store: passwords::store_path(),
            notice: None,
            game: args.initial_game,
            steam_root_override: args.steam_root,
            game_dir_override: args.game_dir,
            stream_dir_override: args.stream_dir.or_else(play::saved_tiny_folder),
            payload_dir_override: args.payload_dir,
            stream_origin_url: args.stream_origin_url,
            steam_running_override: args.steam_running_override,
            status: inspect_status(&PatcherConfig::default(), args.initial_game),
            needs_steam_restart: false,
            busy_message: None,
            error_message: None,
            screenshot_path: args.screenshot_path.clone(),
            available_update: None,
            dismissed_update_tag: None,
            pending_confirm: None,
            pending_relaunch: None,
            blocked_update_tag: None,
            relaunch_exe: std::env::current_exe().ok(),
            last_update_check: std::time::Instant::now(),
            tiny_walk: None,
            low_disk_space: None,
            join_observer: None,
            game_exit: None,
            game_status: None,
            pending_join_handoff: None,
            closing: false,
            update_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        state.refresh();
        state.prefs = state.read_preferences();
        if let Some(tag) = std::env::var("OPENARK_UPDATED_TO").ok().filter(|t| !t.is_empty()) {
            std::env::remove_var("OPENARK_UPDATED_TO");
            if crate::releases::update_took_effect(&tag, crate::releases::VERSION) {
                state.notice = Some(format!("Updated to {tag}."));
            } else {
                state.error_message = Some(format!(
                    "Update to {tag} did not change this copy (still {}). Automatic updates to {tag} are paused.",
                    crate::releases::display_version(crate::releases::VERSION)
                ));
                state.blocked_update_tag = Some(tag);
            }
        }
        state.lib.options = ark_contracts::client_options::Options::load();
        state.lib.diagnostics = crate::diagnostics::enabled();
        state
    }

    /// Stop background work before the window goes, so no thread outlives it.
    fn shutdown(&mut self) {
        self.closing = true;
        self.update_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(w) = self.tiny_walk.as_mut() {
            w.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.join_observer = None;
    }

    pub(super) fn tiny_ready(&self) -> bool {
        self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready)
    }

    /// Unified blocked-update check (session + persisted previous-session refusal).
    pub(super) fn update_blocked(&self, tag: &str) -> bool {
        self.blocked_update_tag.as_deref() == Some(tag) || crate::releases::is_blocked_update_tag(tag)
    }

    /// Installed game payload version (v1018-style code) for the active folder.
    pub(super) fn installed_payload_version(&self) -> Option<u64> {
        let tiny_first = self.prefs.tiny_install;
        let tiny = crate::api::paths::tiny_win64(&self.status)
            .and_then(|w| crate::api::paths::active_payload_version(&w));
        let full = crate::api::paths::full_win64(&self.status)
            .and_then(|w| crate::api::paths::active_payload_version(&w));
        if tiny_first {
            tiny.or(full)
        } else {
            full.or(tiny)
        }
    }

    pub(super) fn bundled_payload_version(&self) -> Option<u64> {
        crate::payloads::bundled_payload_version(self.payload_dir_override.as_deref())
    }

    pub(super) fn sync_state(&self) -> SyncState {
        let needs_repair = !self.status.integrity_warnings.is_empty();
        let installed_any = self.status.stream_installed || self.status.perf_installed;
        classify_sync(installed_any, self.installed_payload_version(), self.bundled_payload_version(), needs_repair)
    }

    pub(super) fn sync_repair_reason(&self) -> Option<String> {
        self.status.integrity_warnings.first().cloned()
    }

    fn current_config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root_override.clone(),
            game_dir_override: self.game_dir_override.clone(),
            stream_dir_override: self.stream_dir_override.clone(),
            payload_dir_override: self.payload_dir_override.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            ram_mb: None,
            steam_running_override: self.steam_running_override,
        }
    }

    fn refresh(&mut self) {
        let cfg = self.current_config();
        self.status = inspect_status(&cfg, self.game);
        self.recent = launcher::recent(self.status.game_dir.as_deref(), self.status.steam_root.as_deref());
    }

    /// Open the password prompt for `server` with a focused, hidden, unselected field,
    /// pre-filled (masked) with its saved password when there is one.
    pub(super) fn open_prompt(&mut self, server: Server) {
        passwords::wipe(&mut self.password);
        if let Some(saved) = self.saved_password(&server) {
            self.password = saved;
        }
        self.password_saved = !self.password.is_empty();
        self.password_remember = true;
        self.prompt = Some(server);
        self.password_visible = false;
    }

    /// Close the prompt and drop every trace of the typed password.
    pub(super) fn close_prompt(&mut self) {
        self.prompt = None;
        passwords::wipe(&mut self.password);
        self.password_saved = false;
        self.password_visible = false;
    }

    /// True when joining `server` needs its password prompt instead of launching directly.
    /// When live A2S info has not arrived yet, prompt safely (blank password is still allowed).
    pub(super) fn needs_password(&self, server: &Server) -> bool {
        self.lib.info.get(&server.key()).map_or(true, |v| v.locked)
    }

    /// Server-row Join (and double-click): select, then launch / open the password
    /// prompt depending on live server info. Without a working install, `start` walks
    /// the player through Tiny Install and then joins.
    pub(super) fn join_server(&mut self, server: Server) {
        self.lib.selected_server = Some(server.key());
        if !self.check_friends(&server) {
            self.join_with_password(server);
        }
    }

    /// Join the usual way: with the saved password, or by asking for it.
    pub(super) fn join_with_password(&mut self, server: Server) {
        if self.needs_password(&server) {
            let saved = self.saved_password(&server).is_some();
            self.open_prompt(server);
            if saved {
                // Saved password: join in one click. On failure the pre-filled prompt stays open.
                self.join_prompt();
            }
        } else {
            self.start(Some(server));
        }
    }

    /// Join-button handler: keeps prompt/password on failure, clears them on success.
    pub(super) fn join_prompt(&mut self) {
        let Some(server) = self.prompt.clone() else { return };
        self.start(Some(server));
    }

    pub(super) fn toggle_module(&mut self, module: PatchModule) {
        if self.busy_message.is_some() {
            return;
        }
        let installed = match module {
            PatchModule::Perf => self.status.perf_installed,
            PatchModule::Stream => self.status.stream_installed,
        };
        self.busy_message = Some(if installed { "Removing…".into() } else { "Installing…".into() });
        self.error_message = None;
        let cfg = self.current_config();
        let game = self.game;
        self.push_job(library::JobKind::ModuleToggle, move || {
            let res = if installed {
                uninstall_modules(&cfg, game, &[module])
            } else {
                install_modules(&cfg, game, &[module])
            };
            library::Event::ModuleToggled(res.map(|rep| rep.steam_running_warning).map_err(|e| e))
        });
    }
}

/// Startup payload sync on a background thread: live-drop when ARK runs,
/// otherwise bring Tiny/Perf payloads up to the bundled one, then refresh.
/// Returns (status, recent, notice, error).
pub(super) fn startup_sync_background(
    cfg: PatcherConfig,
    game: Game,
    status: GameStatus,
    payload_dir_override: Option<PathBuf>,
) -> (GameStatus, Vec<Server>, Option<String>, Option<String>) {
    let mut notice: Option<String> = None;
    let mut error: Option<String> = None;
    let fresh = |cfg: &PatcherConfig| {
        let st = inspect_status(cfg, game);
        let recent = launcher::recent(st.game_dir.as_deref(), st.steam_root.as_deref());
        (st, recent)
    };
    if crate::steam::process_running("ShooterGame.exe") {
        if let Ok((src, code, sha)) = crate::payload_release::bundled_for_live(payload_dir_override.as_deref()) {
            let targets = crate::payload_release::install_targets(&status);
            let sent = crate::payload_release::live_drop(&src, code, &sha, &targets);
            if sent.iter().any(|d| d.sent) {
                let label = ark_contracts::release::version_label(code);
                notice = Some(format!("Game fixes {label} sent to the running ARK; they apply within seconds."));
            }
        }
        let (st, recent) = fresh(&cfg);
        return (st, recent, notice, error);
    }
    // Tiny payload sync (same-version dev bytes must still be replaced).
    if status.stream_installed {
        let manifest_sha = |path: &Path| {
            let raw = std::fs::read(path).ok()?;
            let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            v["sha256"].as_str().map(|s| s.trim().to_ascii_lowercase())
        };
        let roots = crate::payloads::payload_search_roots(payload_dir_override.as_deref());
        let bundled = crate::payloads::find_signed_ase_payload_bundle(&roots)
            .ok()
            .flatten()
            .map(|b| (b.version, manifest_sha(&b.manifest_source)));
        let installed = crate::api::paths::tiny_win64(&status).and_then(|w| {
            let v = crate::api::paths::active_payload_version(&w)?;
            let sha = manifest_sha(&w.join("ark-payload").join(format!("payload-v{v}.manifest.json")));
            let owned = status.stream_dir.as_deref().and_then(|d| {
                let r = crate::manifest::StreamInstallReceipt::load(game, d).ok().flatten()?;
                crate::payloads::receipt_payload_version(r.files.keys())
            });
            Some(match owned {
                Some(o) if o < v => (o, None),
                _ => (v, sha),
            })
        });
        if let (Some(bundled), Some(installed)) = (bundled, installed) {
            if tiny_payload_behind(&bundled, &installed) {
                let mut tcfg = cfg.clone();
                tcfg.stream_dir_override = status.stream_dir.clone();
                tcfg.stream_origin_url = crate::api::paths::tiny_origin(&status);
                if let Err(e) = install_modules(&tcfg, game, &[PatchModule::Stream]) {
                    error = Some(humanize_error(&e));
                }
            }
        }
    }
    // Perf payload sync.
    if status.perf_installed
        && status.game_dir_valid
        && status.payloads.perf_ready
        && !crate::steam::process_running("ShooterGame.exe")
    {
        let bundled = crate::payloads::bundled_payload_version(payload_dir_override.as_deref());
        let installed = status.game_dir.as_ref().and_then(|d| {
            let active =
                crate::payloads::validate_installed_loader_state(&game.win64_dir(d).join("ark-payload")).ok()?;
            let owned = crate::manifest::PatcherReceipt::load(game, d)
                .ok()
                .flatten()
                .and_then(|r| crate::payloads::receipt_payload_version(r.files.keys()));
            Some(owned.map_or(active, |o| o.min(active)))
        });
        if let (Some(bundled), Some(installed)) = (bundled, installed) {
            if bundled > installed {
                let _ = install_modules(&cfg, game, &[PatchModule::Perf]);
            }
        }
    }
    let (st, recent) = fresh(&cfg);
    (st, recent, notice, error)
}


/// `(version, manifest sha256)` of the bundled vs installed Tiny payload: behind when the
/// bundle is newer, or the same version with different signed bytes (a dev build).
fn tiny_payload_behind(bundled: &(u64, Option<String>), installed: &(u64, Option<String>)) -> bool {
    bundled.0 > installed.0 || (bundled.0 == installed.0 && bundled.1.is_some() && bundled.1 != installed.1)
}

fn humanize_error(raw: &str) -> String {
    if raw.contains("separate folder")
        || raw.contains("already contains a full")
        || raw.contains("already contains full ARK")
    {
        "Pick a separate folder — Tiny Install never modifies your Steam copy.".to_string()
    } else if raw.contains("already belongs to") {
        "That folder already holds a different ARK stream install.".to_string()
    } else if raw.contains("Missing required") || raw.contains("payload") {
        "Patch files missing — re-extract the full OpenARK folder.".to_string()
    } else if raw.contains("checksum mismatch") {
        "Patch file check failed — re-download OpenARK.".to_string()
    } else if raw.contains("does not exist") || raw.contains("Could not find") {
        "Selected folder doesn't contain this ARK game.".to_string()
    } else {
        raw.lines().next().unwrap_or("Something went wrong.").to_string()
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_sync_moves_dev_build_n_to_release_n() {
        let s = |x: &str| Some(x.to_string());
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1011, s("old"))));
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1012, s("dev"))), "dev N -> release N");
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1012, None)), "unreadable installed manifest");
        assert!(!tiny_payload_behind(&(1012, s("rel")), &(1012, s("rel"))));
        assert!(!tiny_payload_behind(&(1012, None), &(1012, s("dev"))), "unreadable bundle never forces a reinstall");
        assert!(!tiny_payload_behind(&(1011, s("rel")), &(1012, s("dev"))), "dev N+1 is never downgraded");
    }

    /// Never the real Steam/ARK install: every path points into a folder that
    /// does not exist, so Join/Install in a test can only fail, never launch
    /// ShooterGame.exe or touch the player's game.
    fn test_state() -> AppState {
        static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fake = std::env::temp_dir().join(format!(
            "openark-gui-test-{}-{seq}-absent",
            std::process::id()
        ));
        let mut state = AppState {
            prefs: Default::default(),
            recent: Vec::new(),
            lib: Library::default(),
            aliases: Default::default(),
            prompt: None,
            password: String::new(),
            password_visible: false,
            password_remember: true,
            password_saved: false,
            // Never the player's real store: a per-test scratch file under a missing folder.
            password_store: Some(fake.join(format!("pw-{:?}", std::thread::current().id())).join("server-passwords.dpapi")),
            notice: None,
            game: Game::Ase,
            steam_root_override: Some(fake.join("Steam")),
            game_dir_override: Some(fake.join("ARK")),
            stream_dir_override: Some(fake.join("ARK (Stream)")),
            payload_dir_override: Some(fake.join("payload")),
            stream_origin_url: None,
            steam_running_override: Some(false),
            status: inspect_status(
                &PatcherConfig {
                    steam_root_override: Some(fake.join("Steam")),
                    game_dir_override: Some(fake.join("ARK")),
                    stream_dir_override: Some(fake.join("ARK (Stream)")),
                    steam_running_override: Some(false),
                    ..Default::default()
                },
                Game::Ase,
            ),
            needs_steam_restart: false,
            busy_message: None,
            error_message: None,
            screenshot_path: None,
            available_update: None,
            dismissed_update_tag: None,
            pending_confirm: None,
            pending_relaunch: None,
            blocked_update_tag: None,
            relaunch_exe: None,
            last_update_check: std::time::Instant::now(),
            tiny_walk: None,
            low_disk_space: None,
            join_observer: None,
            game_exit: None,
            game_status: None,
            pending_join_handoff: None,
            closing: false,
            update_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        state.refresh();
        assert!(!state.status.game_dir_valid && !state.status.perf_installed, "test state must not see a real install");
        state
    }

    #[test]
    fn tiny_home_button_without_valid_folder_spawns_nothing() {
        let mut state = test_state();
        // Point the Tiny folder at the (absent) game folder so validation fails closed.
        state.stream_dir_override = state.game_dir_override.clone();
        state.tiny_home_action();
        assert!(state.lib.jobs.is_empty());
        assert!(state.busy_message.is_none());
        assert_eq!(
            state.error_message.as_deref(),
            Some("Can't create a separate Tiny folder. Check your Steam library.")
        );
    }

    #[test]
    fn failed_launch_preserves_prompt_and_password() {
        let mut state = test_state();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        state.password = "secret".into();
        // Not installed and Tiny off: Join opens the Tiny walkthrough (or explains why it
        // can't) without dropping the prompt, and never launches.
        state.join_prompt();
        assert_eq!(state.prompt.as_ref(), Some(&server));
        assert_eq!(state.password, "secret");
        match &state.tiny_walk {
            Some(walk) => {
                assert_eq!(walk.join.as_ref(), Some(&server));
                assert_eq!(walk.step, tiny_walkthrough::Step::Unlock, "fake Steam has no key");
                assert!(state.lib.jobs.is_empty());
            }
            None => assert!(state.error_message.is_some()),
        }
        // Cancel leaves Steam alone and the prompt as it was.
        state.cancel_tiny_walkthrough();
        assert!(state.tiny_walk.is_none());
        assert_eq!(state.prompt.as_ref(), Some(&server));
    }

    #[test]
    fn failed_join_saves_no_password() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        assert!(state.password_remember, "Remember is on by default");
        assert!(!state.password_saved);
        state.password = "typed-test".into();
        state.join_prompt();
        assert!(!store.exists(), "a join that never started must not save the password");
        assert_eq!(passwords::get(&store, &server.key()), None);
        // Something other than a started join (e.g. "Opening Steam") saves nothing either.
        state.launched(Some(&server), "Opening Steam. Once signed in, press Launch or Join again.".into());
        assert!(!store.exists());
    }

    #[test]
    fn started_join_remembers_prefills_and_forgets() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        state.password = "typed-test".into();
        state.launched(Some(&server), play::JOINING.into());
        assert!(state.prompt.is_none() && state.password.is_empty());
        assert_eq!(passwords::get(&store, &server.key()).as_deref(), Some("typed-test"));
        // Reopening pre-fills it masked, with Forget available.
        state.open_prompt(server.clone());
        assert_eq!(state.password, "typed-test");
        assert!(state.password_saved && !state.password_visible);
        state.forget_password();
        assert!(state.password.is_empty() && !state.password_saved);
        assert_eq!(passwords::get(&store, &server.key()), None);
        // Remember off: a started join keeps nothing (and drops a stale one).
        assert!(passwords::set(&store, &server.key(), "stale-test"));
        state.open_prompt(server.clone());
        state.password_remember = false;
        state.launched(Some(&server), play::JOINING.into());
        assert_eq!(passwords::get(&store, &server.key()), None);
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn a_steam_game_without_the_patch_joins_on_the_steam_game_not_tiny() {
        let mut state = test_state();
        state.status.game_dir_valid = true;
        state.status.perf_installed = false;
        state.status.stream_installed = false;
        state.status.integrity_warnings = vec!["Patch files changed".into()];
        assert!(play::joins_on_full_game(&state.status), "the preflight patches the Steam game; Tiny is a multi-GB download");
        state.status.game_dir_valid = false;
        assert!(!play::joins_on_full_game(&state.status), "no ARK folder: Tiny is the only way in");
    }

    #[test]
    fn saved_password_joins_without_waiting_on_the_prompt() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        assert!(passwords::set(&store, &server.key(), "saved-test"));
        state.join_server(server.clone());
        // The join was attempted straight away (fake install: walkthrough or an error),
        // with the saved password ready in the pre-filled prompt for a retry.
        assert!(state.tiny_walk.is_some() || state.error_message.is_some());
        assert_eq!(state.password, "saved-test");
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn a_cluster_password_is_typed_once_for_every_map_and_never_leaves_the_cluster() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let maps = launcher::cluster();
        let (island, ragnarok) = (maps[0].clone(), maps[1].clone());
        state.open_prompt(island.clone());
        state.password = "typed-test".into();
        state.launched(Some(&island), play::JOINING.into());
        assert_eq!(state.saved_password(&ragnarok).as_deref(), Some("typed-test"));
        let mut stranger = island.clone();
        stranger.address = "203.0.113.9:7777".into();
        assert_eq!(state.saved_password(&stranger), None, "never offered to someone else's server");
        // A newer one typed on any map replaces the old one on all of them.
        state.open_prompt(ragnarok.clone());
        state.password = "newer-test".into();
        state.launched(Some(&ragnarok), play::JOINING.into());
        assert_eq!(state.saved_password(&island).as_deref(), Some("newer-test"));
        state.open_prompt(island.clone());
        state.forget_password();
        assert_eq!(state.saved_password(&ragnarok), None);
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn the_friends_list_answer_decides_whether_a_password_is_asked_for() {
        use ark_contracts::friends::FriendCheckStatus as Friend;
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        // Listed: straight to the join, no password box, even with one saved.
        assert!(passwords::set(&store, &server.key(), "saved-test"));
        state.friend_checked(server.clone(), Friend::Allowed);
        assert!(state.prompt.is_none() && state.password.is_empty());
        assert!(state.tiny_walk.is_some() || state.error_message.is_some(), "a join was attempted");
        state.cancel_tiny_walkthrough();
        // Removed: said plainly, nothing retried with the saved password.
        state.friend_checked(server.clone(), Friend::Removed);
        assert!(state.prompt.is_none() && state.tiny_walk.is_none() && state.password.is_empty());
        assert_eq!(state.error_message.as_deref(), Some(play::REMOVED_FROM_FRIENDS));
        // Not listed yet: the saved password, or the box.
        state.friend_checked(server.clone(), Friend::PasswordRequired);
        assert_eq!(state.password, "saved-test");
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn path_a_keep_both_skips_the_uninstall() {
        let mut state = test_state();
        state.screenshot_tiny_step("a2");
        assert!(state.tiny_walk.as_ref().is_some_and(|w| w.from_full));
        state.tiny_walk_keep_both();
        assert_eq!(
            state.tiny_walk.as_ref().map(|w| w.step.clone()),
            Some(tiny_walkthrough::Step::Ready { note: None })
        );
        assert!(state.lib.jobs.is_empty());
    }

    #[test]
    fn setup_tiny_and_launch_game_publish_into_app_observer_and_footer() {
        use ark_contracts::join::{display_line, JoinOwner, JoinStage, StageSubstate};

        let mut state = test_state();
        let fake_steam = state.steam_root_override.clone().unwrap();
        let fake_tiny = state.stream_dir_override.clone().unwrap();
        let win64 = state.game.win64_dir(&fake_tiny);
        std::fs::create_dir_all(fake_steam.join("steamapps")).unwrap();
        std::fs::create_dir_all(&win64).unwrap();
        let server = launcher::cluster()[0].clone();

        // 1. SetupTiny walkthrough for a server join -> publishes SetupTiny into JoinObserver & footer
        //    (construct Walkthrough directly so the test passes even while Jon's ARK is open on this PC).
        let mut walk = tiny_walkthrough::Walkthrough::new(
            steam_content::SteamRoot::at(fake_steam),
            fake_tiny.clone(),
            Some(server.clone()),
        );
        walk.step = tiny_walkthrough::Step::Unlock;
        state.tiny_walk = Some(walk);
        state.publish_tiny_walk_snapshot(true);

        let status = state.game_status.as_ref().expect("SetupTiny published");
        assert!(status.typed);
        assert_eq!(status.snapshot.owner, JoinOwner::App);
        assert_eq!(status.snapshot.stage, JoinStage::SetupTiny);
        assert_eq!(status.snapshot.substate, StageSubstate::TinyUnlockSteam);
        let setup_join_id = status.snapshot.join_id.clone();
        assert!(!setup_join_id.is_empty());
        let (footer, is_warn) = status_footer_line(
            state.busy_message.as_deref(),
            state.error_message.as_deref(),
            state.game_status.as_ref(),
            state.notice.as_deref(),
            "",
            false,
        );
        assert_eq!(footer, display_line(&status.snapshot));
        assert!(!is_warn);
        let on_disk = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64))
            .expect("SetupTiny persisted to win64/openark-join-state.json");
        assert_eq!(on_disk.join_id, setup_join_id);

        // 2. Simulate SetupTiny handoff -> LaunchGame via `launched_with` on the same observer.
        state.pending_join_handoff = Some(play::PendingJoinHandoff {
            join_id: setup_join_id.clone(),
            started_unix_ms: status.snapshot.started_unix_ms,
            seq: status.snapshot.seq,
            completed: vec![ark_contracts::join::StageTiming {
                stage: JoinStage::SetupTiny,
                duration_ms: 5_000,
                bytes_served: 0,
                bytes_network: 0,
                assets_opened: 0,
            }],
        });
        state.tiny_walk = None;
        state.launched_with(
            Some(&server),
            play::Launched {
                note: play::JOINING.into(),
                pid: 4242,
                win64: win64.clone(),
                exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
                join_id: Some(setup_join_id.clone()),
                started_unix_ms: Some(status.snapshot.started_unix_ms),
                via_pipe: false,
            },
        );
        let on_disk_launch = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64))
            .expect("LaunchGame persisted to win64/openark-join-state.json");
        assert_eq!(on_disk_launch.join_id, setup_join_id, "SetupTiny -> LaunchGame must keep one join_id");
        assert_eq!(on_disk_launch.owner, JoinOwner::App);
        assert_eq!(on_disk_launch.stage, JoinStage::LaunchGame);
        assert_eq!(on_disk_launch.pid, Some(4242));
        assert_eq!(on_disk_launch.completed_stages.len(), 1);
        assert_eq!(on_disk_launch.completed_stages[0].stage, JoinStage::SetupTiny);
        let _ = std::fs::remove_dir_all(fake_tiny.parent().unwrap());
    }

    #[test]
    fn join_while_ark_running_dispatches_agent_join_with_join_id_instead_of_refusing() {
        use ark_contracts::agent::{AgentRequest, AgentResponse};

        let mut state = test_state();
        let dir = tempfile::tempdir().unwrap();
        let win64 = state.game.win64_dir(dir.path());
        std::fs::create_dir_all(&win64).unwrap();
        let server = launcher::cluster()[1].clone();

        let mut seen_pid = None;
        let mut seen_req = None;
        let launched = play::join_running_ark_with(
            9876,
            win64.clone(),
            &server,
            "pw-123",
            "j-pipe-77".into(),
            1_700_000_000_000,
            |pid, req| {
                seen_pid = Some(pid);
                seen_req = Some(req.clone());
                Ok(AgentResponse::ok())
            },
        )
        .expect("pipe join must succeed instead of refusing");

        assert_eq!(seen_pid, Some(9876));
        assert_eq!(
            seen_req,
            Some(AgentRequest::Join {
                address: server.address.clone(),
                password: Some("pw-123".into()),
                timeout_ms: Some(0),
                query_port: Some(server.query),
                join_id: Some("j-pipe-77".into()),
            })
        );
        assert!(launched.via_pipe);
        assert_eq!(launched.pid, 9876);
        assert_eq!(launched.join_id.as_deref(), Some("j-pipe-77"));

        // Older payload returning "join timed out" (pending) is also accepted as queued.
        let launched_old = play::join_running_ark_with(
            9876,
            win64.clone(),
            &server,
            "",
            "j-pipe-78".into(),
            1_700_000_001_000,
            |_pid, req| {
                assert_eq!(
                    req,
                    &AgentRequest::Join {
                        address: server.address.clone(),
                        password: None,
                        timeout_ms: Some(0),
                        query_port: Some(server.query),
                        join_id: Some("j-pipe-78".into()),
                    }
                );
                Err("join timed out (still connecting)".into())
            },
        )
        .expect("pending reply from older payload must count as queued");
        assert!(launched_old.via_pipe);

        // Feeding the pipe launch into `launched_with` arms JoinObserver without overwriting
        // the running payload's `openark-join-state.json` with `LaunchGame`.
        let payload_snap = ark_contracts::join::JoinSnapshot {
            schema: ark_contracts::join::JOIN_STATE_SCHEMA,
            join_id: "j-pipe-77".into(),
            seq: 2,
            owner: ark_contracts::join::JoinOwner::Payload,
            source: ark_contracts::join::JoinSource::AgentPipe,
            pid: Some(9876),
            stage: ark_contracts::join::JoinStage::QueryServer,
            target_label: "Ragnarok".into(),
            ..Default::default()
        };
        crate::join_observer::write_snapshot_file(&crate::join_observer::state_file_path(&win64), &payload_snap).unwrap();
        state.launched_with(Some(&server), launched);
        let on_disk = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64)).unwrap();
        assert_eq!(on_disk.owner, ark_contracts::join::JoinOwner::Payload);
        assert_eq!(on_disk.join_id, "j-pipe-77");
        assert_eq!(on_disk.stage, ark_contracts::join::JoinStage::QueryServer);
        assert!(state.busy_message.is_none(), "zero 'Joining with Tiny...' dead screen");
    }

    #[test]
    fn job_kind_cleanup_clears_owned_flags() {
        let mut state = test_state();
        state.lib.checking = true;
        state.cleanup_panicked(library::JobKind::UpdateCheck);
        assert!(!state.lib.checking);
        state.busy_message = Some("Installing…".into());
        state.cleanup_panicked(library::JobKind::ModuleToggle);
        assert!(state.busy_message.is_none());
        state.lib.updating = true;
        state.busy_message = Some("Updating…".into());
        state.cleanup_panicked(library::JobKind::UpdateInstall);
        assert!(!state.lib.updating && state.busy_message.is_none());
        state.lib.refreshing = true;
        state.cleanup_panicked(library::JobKind::StartupSync);
        assert!(!state.lib.refreshing);
    }

    #[test]
    fn panicking_job_becomes_job_panicked_event() {
        let mut state = test_state();
        state.push_job(library::JobKind::ModInstall, || panic!("boom"));
        // Poll until the worker lands (bounded spin; test-only).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_error = false;
        while std::time::Instant::now() < deadline {
            state.poll();
            if state.error_message.as_deref().is_some_and(|e| e.contains("failed")) {
                saw_error = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(saw_error, "panic must surface as an error, never wedge");
        assert!(state.lib.jobs.is_empty());
    }

    fn fake_candidate(tag: &str) -> crate::releases::ReleaseCandidate {
        crate::releases::ReleaseCandidate {
            tag: tag.into(),
            url: String::new(),
            size: 1024,
            sha256: String::new(),
            payload: None,
        }
    }

    #[test]
    fn an_update_put_aside_stays_aside_until_a_newer_one() {
        let mut state = test_state();
        assert!(host::update_offer(&state).is_none());
        state.available_update = Some(fake_candidate("v0.1.21"));
        assert!(host::update_offer(&state).is_some());
        state.dismissed_update_tag = Some("v0.1.21".into());
        assert!(host::update_offer(&state).is_none(), "dismissed same tag hides");
        state.available_update = Some(fake_candidate("v0.1.22"));
        assert!(host::update_offer(&state).is_some(), "newer tag reopens");
        state.blocked_update_tag = Some("v0.1.22".into());
        assert!(host::update_offer(&state).is_none(), "blocked tag hides");
    }

    #[test]
    fn sync_classification_synced_behind_repair_not_installed() {
        assert_eq!(classify_sync(true, Some(1018), Some(1018), false), SyncState::Synced);
        assert_eq!(classify_sync(true, Some(1019), Some(1018), false), SyncState::Synced);
        assert_eq!(classify_sync(true, Some(1017), Some(1018), false), SyncState::Behind);
        assert_eq!(classify_sync(true, Some(1017), Some(1018), true), SyncState::NeedsRepair);
        assert_eq!(classify_sync(false, None, Some(1018), false), SyncState::NotInstalled);
        assert_eq!(classify_sync(true, None, Some(1018), false), SyncState::NotInstalled);
        assert_eq!(classify_sync(true, Some(1018), None, false), SyncState::Synced);
    }

    /// The join watch runs threads; they must be stopped while the window
    /// closes, not by thread-local destructors after Windows killed them
    /// (app-crash.json, 2026-12-21 08:41Z).
    #[test]
    fn shutting_down_stops_a_join_watch() {
        let mut state = test_state();
        let win64 = state.game.win64_dir(state.stream_dir_override.as_ref().unwrap());
        std::fs::create_dir_all(&win64).unwrap();
        state.lib.wake_active = true;
        state.ensure_join_observer(win64, "tiny", Some("The Island".into()), None);
        assert!(state.join_observer.as_ref().is_some_and(|o| o.watching() > 0), "join watch must run threads");
        state.shutdown();
        assert!(state.join_observer.is_none() && state.closing);
        let _ = std::fs::remove_dir_all(state.stream_dir_override.as_ref().unwrap().parent().unwrap());
    }
}
