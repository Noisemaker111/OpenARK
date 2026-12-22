//! Launch a verified patch directly, or dispatch a join to a running ARK over the agent pipe.
//! Passwords never enter process arguments, logs, or snapshots (Stage 115.4).
use super::library::Event;
use super::*;
use ark_contracts::agent::{AgentRequest, AgentResponse};
use ark_contracts::join::{InstallMode, JoinSource, JoinStage, StageTiming, JOIN_REQUEST_FILE};
use std::{fs, process::Command};

/// Continuity from `SetupTiny` into `LaunchGame` so both stages share one `join_id`.
#[derive(Clone, Debug)]
pub(super) struct PendingJoinHandoff {
    pub(super) join_id: String,
    pub(super) started_unix_ms: u64,
    pub(super) seq: u64,
    pub(super) completed: Vec<StageTiming>,
}

/// `launch` note for a join that actually started ARK (or queued over the running game's pipe).
pub(super) const JOINING: &str = "Joining…";
/// What a player reads when the server's owner took them off the friends list.
pub(super) const REMOVED_FROM_FRIENDS: &str = "The server owner took you off their friends list. Ask them to add you again.";
/// `launch` note for a menu launch that actually started ARK.
pub(super) const LAUNCHING: &str = "Launching ARK…";

/// A started (or already-running) game process: what the observer needs to follow this join.
pub(super) struct Launched {
    pub(super) note: String,
    pub(super) pid: u32,
    pub(super) win64: PathBuf,
    /// Filled with the process exit code when the waiter thread reaps it.
    pub(super) exit: std::sync::Arc<std::sync::Mutex<Option<i64>>>,
    /// Continuous join identifier written into `openark-join-request.json` or `AgentRequest::Join`.
    pub(super) join_id: Option<String>,
    pub(super) started_unix_ms: Option<u64>,
    /// True when dispatched to an already-running ARK over the agent pipe (no new process spawned).
    pub(super) via_pipe: bool,
}

/// Dispatches `AgentRequest::Join` (carrying `join_id`) over the agent pipe to an already-running
/// ARK process instead of refusing with `"ARK is already running"`. Pure over `send` so unit tests
/// can prove the exact request shape without a live `ShooterGame.exe`.
pub(super) fn join_running_ark_with<F>(
    pid: u32,
    win64: PathBuf,
    server: &Server,
    password: &str,
    join_id: String,
    started_unix_ms: u64,
    send: F,
) -> Result<Launched, String>
where
    F: FnOnce(u32, &AgentRequest) -> Result<AgentResponse, String>,
{
    let req = AgentRequest::Join {
        address: server.address.clone(),
        password: (!password.is_empty()).then(|| password.to_string()),
        timeout_ms: Some(0),
        query_port: Some(server.query),
        join_id: Some(join_id.clone()),
    };
    let reply = send(pid, &req);
    match reply {
        Ok(_) => {}
        Err(e) if crate::api::game_agent::is_join_pending(&e) => {}
        Err(e) => return Err(e),
    }
    Ok(Launched {
        note: JOINING.into(),
        pid,
        win64,
        exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
        join_id: Some(join_id),
        started_unix_ms: Some(started_unix_ms),
        via_pipe: true,
    })
}

fn pref_path() -> Option<PathBuf> {
    Some(crate::app_data_dir()?.join("launcher.json"))
}

pub(super) fn saved_tiny_folder() -> Option<PathBuf> {
    crate::api::paths::saved_tiny_folder()
}
impl AppState {
    pub(super) fn remember_tiny_folder(&mut self) {
        if let (Some(file), Some(dir)) = (pref_path(), &self.status.stream_dir) {
            let path = file.with_file_name("tiny-folder.json");
            if fs::create_dir_all(path.parent().unwrap())
                .and_then(|_| fs::write(path, serde_json::to_vec(dir)?))
                .is_err()
            {
                self.error_message = Some("Could not remember the Tiny folder.".into());
            }
        }
    }
    pub(super) fn read_preferences(&self) -> Preferences {
        pref_path()
            .and_then(|p| fs::read(p).ok())
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default()
    }

    pub(super) fn save_preferences(&mut self) {
        if let Some(path) = pref_path() {
            let saved = fs::create_dir_all(path.parent().unwrap())
                .and_then(|_| fs::write(path, serde_json::to_vec(&self.prefs)?));
            if saved.is_err() {
                self.error_message = Some("Settings apply only to this session.".into())
            }
        }
    }

    /// Resolve Tiny's recorded stream origin URL synchronously (local receipt read only —
    /// no pre-launch mod sync or `"Joining with Tiny…"` dead screen; `SyncMods` runs once
    /// inside the game with live progress in both app and overlay).
    /// Dispatch Play/Join to a background Launch job: the UI thread only
    /// sets the busy label, so the window stays responsive and closable
    /// while inspect/find-running/pipe-send (up to 70 s) run off-thread.
    pub(super) fn dispatch_launch(
        &mut self,
        server: Option<Server>,
        tiny: bool,
        origin_override: Option<String>,
        force_tiny_ready: bool,
    ) {
        if self.busy_message.is_some() {
            return;
        }
        self.busy_message = Some(if server.is_some() { "Joining…".into() } else { "Launching…".into() });
        self.error_message = None;
        let ctx = LaunchCtx {
            status: self.status.clone(),
            game: self.game,
            prefs: self.prefs,
            tiny_ready: force_tiny_ready || self.tiny_ready(),
            handoff: self.pending_join_handoff.clone(),
        };
        let pw = self.password.clone();
        let server_ev = server.clone();
        self.push_job(super::library::JobKind::Launch, move || {
            let origin = match origin_override {
                Some(u) => Some(u),
                None if tiny => match tiny_origin_url_ctx(&ctx) {
                    Ok(u) => Some(u),
                    Err(e) => return Event::LaunchedJob(Err(e), server_ev),
                },
                None => None,
            };
            let result = launch_ctx_run(&ctx, server.as_ref(), &pw, origin.as_deref());
            Event::LaunchedJob(result, server_ev)
        });
    }

    pub(super) fn start_tiny(&mut self, server: Option<Server>) {
        self.dispatch_launch(server, true, None, false);
    }

    pub(super) fn start(&mut self, server: Option<Server>) {
        self.prefs.skip_intro = ark_contracts::client_options::Options::load().0[ark_contracts::client_options::SPLASH];
        self.notice = None;
        self.error_message = None;
        // Keep prompt/password alive until a launch actually succeeds, so a
        // failure (not installed, Steam closed, ...) leaves the typed password
        // untouched for an immediate retry. Decisions here use the current
        // in-memory status only; all heavy pre-work runs in the Launch job.
        if self.prefs.tiny_install || (server.is_some() && !joins_on_full_game(&self.status)) {
            if self.tiny_ready() {
                self.start_tiny(server);
            } else {
                self.begin_tiny_walkthrough(server);
            }
            return;
        }
        self.dispatch_launch(server, false, None, false);
    }

    /// For OpenARK's own maps: ask the friends list before asking for a password.
    /// False when there is nothing to ask (no list on the server, or no Steam
    /// account on this PC), and the join carries on with the password.
    pub(super) fn check_friends(&mut self, server: &Server) -> bool {
        if !server.is_cluster() {
            return false;
        }
        let advertised = self.lib.info.get(&server.key()).map(|i| i.friends_list.clone());
        if advertised == Some(None) {
            return false;
        }
        let Some(steam_id) = self.status.steam_root.as_deref().and_then(crate::steam::active_steam_id64) else {
            return false;
        };
        if self.busy_message.is_some() {
            return true;
        }
        self.busy_message = Some("Checking the friends list…".into());
        self.error_message = None;
        let server = server.clone();
        self.push_job(super::library::JobKind::FriendCheck, move || {
            let list = advertised.flatten().or_else(|| crate::server_info::query_friends_list(&server));
            let status = list.map_or(ark_contracts::friends::FriendCheckStatus::Unavailable, |list| {
                crate::friends_check::check_cluster_friend_status(
                    crate::friends_check::DEFAULT_FRIENDS_PANEL_ORIGIN,
                    &list.salt,
                    steam_id,
                )
            });
            Event::FriendChecked(server, status)
        });
        true
    }

    pub(super) fn friend_checked(&mut self, server: Server, status: ark_contracts::friends::FriendCheckStatus) {
        use ark_contracts::friends::FriendCheckStatus as Friend;
        match status {
            // On the list, or no password at all: straight in.
            Friend::Allowed | Friend::Open => {
                self.close_prompt();
                self.start(Some(server));
            }
            Friend::Removed => {
                self.close_prompt();
                self.error_message = Some(REMOVED_FROM_FRIENDS.into());
            }
            Friend::PasswordRequired | Friend::Unavailable => self.join_with_password(server),
        }
    }

    /// Every key a password for `server` may be saved under: its own, the
    /// addresses the server list merged into it, and for OpenARK's own maps the
    /// other maps of the cluster, which share one password.
    fn password_keys(&self, server: &Server) -> Vec<String> {
        let key = server.key();
        let mut keys = vec![key.clone()];
        keys.extend(self.aliases.get(&key).into_iter().flatten().cloned());
        if server.is_cluster() {
            keys.extend(launcher::cluster().iter().map(Server::key).filter(|k| *k != key));
        }
        keys
    }

    /// The saved password for `server`, if remembering is available and one is saved.
    pub(super) fn saved_password(&self, server: &Server) -> Option<String> {
        let store = self.password_store.as_deref()?;
        self.password_keys(server).iter().find_map(|k| super::passwords::get(store, k))
    }

    /// Prompt "Forget": drop the saved password for the prompted server and clear the field.
    pub(super) fn forget_password(&mut self) {
        if let (Some(path), Some(server)) = (self.password_store.as_deref(), self.prompt.as_ref()) {
            let forgot = self.password_keys(server).iter().fold(true, |ok, k| super::passwords::forget(path, k) && ok);
            if !forgot {
                self.error_message = Some("Could not forget the saved password.".into());
                return;
            }
        }
        self.password_saved = false;
        super::passwords::wipe(&mut self.password);
    }

    /// Saves/forgets the prompted password when a join starts, closes the prompt, and sets `notice`.
    fn record_launched(&mut self, server: Option<&Server>, note: String) -> bool {
        if let (Some(path), Some(server)) = (self.password_store.as_deref(), server) {
            if note == JOINING && self.prompt.as_ref() == Some(server) {
                // One copy per password: stale ones under the server's other keys go.
                let keys = self.password_keys(server);
                let others = keys.iter().skip(1);
                let ok = if self.password_remember && !self.password.is_empty() {
                    super::passwords::set(path, &keys[0], &self.password)
                        && others.fold(true, |ok, k| super::passwords::forget(path, k) && ok)
                } else {
                    keys.iter().fold(true, |ok, k| super::passwords::forget(path, k) && ok)
                };
                if !ok {
                    self.error_message = Some("Joined, but could not remember the password.".into());
                }
            }
        }
        self.close_prompt();
        let started_game = note == JOINING || note == LAUNCHING;
        self.notice = Some(note);
        started_game
    }

    /// A launch succeeded. Only a join that actually started (not "Opening Steam") saves the
    /// prompt's password when Remember is on; Remember off or a blank password forgets it.
    #[cfg(test)]
    pub(super) fn launched(&mut self, server: Option<&Server>, note: String) {
        let started_game = self.record_launched(server, note);
        if started_game && self.join_observer.is_none() {
            self.arm_game_watch(server, None, None, None, None);
        }
    }

    /// A real launch or running-ARK pipe join succeeded: follow it live in `JoinObserver`.
    pub(super) fn launched_with(&mut self, server: Option<&Server>, l: Launched) {
        let started = self.record_launched(server, l.note);
        if !started {
            return; // e.g. "Opening Steam…": no game process to follow yet
        }
        self.game_exit = Some(l.exit);
        if l.via_pipe {
            // ARK is already running and the payload now owns `openark-join-state.json`
            // for `l.join_id`: attach the observer without overwriting it with `LaunchGame`.
            let target_label = server
                .map(|s| if !s.map.is_empty() { s.map.clone() } else { s.name.clone() })
                .unwrap_or_else(|| "ARK".into());
            let install_label = if self.prefs.tiny_install && self.tiny_ready() { "tiny" } else { "full" };
            let obs = self.ensure_join_observer(l.win64, install_label, Some(target_label), Some(l.pid));
            obs.mark_running();
            obs.ignore_prior_terminal();
        } else {
            self.arm_game_watch(server, Some(l.win64), Some(l.pid), l.join_id, l.started_unix_ms);
        }
        let _ = self.tick_game_watch();
    }

    /// Ensure an observer exists for `win64` (used by both `SetupTiny` and `LaunchGame`).
    pub(super) fn ensure_join_observer(
        &mut self,
        win64: PathBuf,
        install_label: &'static str,
        target: Option<String>,
        pid: Option<u32>,
    ) -> &mut crate::join_observer::JoinObserver {
        let needs_new = self
            .join_observer
            .as_ref()
            .is_none_or(|o| !win64.as_os_str().is_empty() && o.win64() != win64.as_path());
        if needs_new {
            let steamapps_dirs = self
                .status
                .steam_root
                .as_ref()
                .map(|r| {
                    crate::steam::discover_library_folders(r)
                        .into_iter()
                        .map(|lib| lib.join("steamapps"))
                        .collect()
                })
                .unwrap_or_default();
            #[cfg(test)]
            let app_state_file = None;
            #[cfg(not(test))]
            let app_state_file = crate::join_observer::app_state_file_path();
            let cfg = crate::join_observer::ObserverConfig {
                win64,
                steamapps_dirs,
                app_state_file,
            };
            let mut obs = crate::join_observer::JoinObserver::new(cfg, pid, Some(install_label), target);
            // Wake-up thread: a join state or diag change wakes Rune immediately so the new status
            // renders at once.
            if let Some(waker) = self.lib.waker.clone() {
                obs.start_watching(move || waker());
            } else if self.lib.wake_active {
                obs.start_watching(|| {});
            }
            self.join_observer = Some(obs);
        } else if let Some(pid) = pid {
            if let Some(obs) = self.join_observer.as_mut() {
                obs.set_pid(pid);
            }
        }
        self.join_observer.as_mut().expect("observer initialized")
    }

    fn arm_game_watch(
        &mut self,
        server: Option<&Server>,
        win64_override: Option<PathBuf>,
        pid: Option<u32>,
        join_id_override: Option<String>,
        started_override: Option<u64>,
    ) {
        let tiny = self.prefs.tiny_install && self.tiny_ready();
        let win64 = win64_override
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                if tiny {
                    crate::api::paths::tiny_win64(&self.status)
                } else {
                    crate::api::paths::full_win64(&self.status)
                }
            })
            .unwrap_or_default();
        let target_label = server
            .map(|s| if !s.map.is_empty() { s.map.clone() } else { s.name.clone() })
            .unwrap_or_else(|| "ARK".into());
        let map = server.map(|s| s.map.clone()).filter(|m| !m.is_empty());
        let target_address = server.map(|s| s.address.clone()).filter(|a| !a.is_empty());
        let source = if server.is_some() { JoinSource::AppButton } else { JoinSource::LocalLaunch };
        let install_mode = if tiny { InstallMode::Tiny } else { InstallMode::Full };

        let now_ms = crate::join_observer::now_unix_ms();
        let (join_id, started_unix_ms, seq, completed) = match self.pending_join_handoff.take() {
            Some(h) => (
                join_id_override.unwrap_or(h.join_id),
                started_override.unwrap_or(h.started_unix_ms),
                h.seq.saturating_add(1),
                h.completed,
            ),
            None => (
                join_id_override.unwrap_or_else(crate::join_observer::new_join_id),
                started_override.unwrap_or(now_ms),
                1,
                Vec::new(),
            ),
        };
        let snap = crate::join_observer::build_launch_snapshot(
            join_id,
            seq,
            started_unix_ms,
            now_ms,
            install_mode,
            source,
            pid,
            target_label.clone(),
            target_address,
            map,
            completed,
        );
        let install_label = if tiny { "tiny" } else { "full" };
        let obs = self.ensure_join_observer(win64, install_label, Some(target_label), pid);
        obs.publish_app_snapshot(snap.clone());
        crate::join_observer::record_app_join_diag(&snap, false);
        self.game_status = Some(crate::join_observer::ObservedStatus::from_typed(snap, true, None));
    }

    /// Poll the observer with the process state; true when the snapshot changed.
    pub(super) fn tick_game_watch(&mut self) -> bool {
        if self.screenshot_path.is_some() {
            return false; // proof screenshots show the seeded state, frozen
        }
        let Some(observer) = self.join_observer.as_mut() else { return false };
        let running = crate::steam::process_running("ShooterGame.exe");
        let exit = self.game_exit.as_ref().and_then(|a| { let g = a.lock().unwrap_or_else(|p| p.into_inner()); *g });
        let snap = observer.poll(crate::game_watch::Poll { running, exit_code: exit }, std::time::Instant::now());
        let was_urgent = self.game_status.as_ref().is_some_and(|prev| {
            prev.snapshot.stuck.is_some() || matches!(prev.snapshot.stage, JoinStage::Failed | JoinStage::Crashed)
        });
        let now_urgent = snap.snapshot.stuck.is_some()
            || matches!(snap.snapshot.stage, JoinStage::Failed | JoinStage::Crashed);
        if now_urgent && !was_urgent {
            crate::diagnostics::wake_background();
        }
        let changed = self.game_status.as_ref() != Some(&snap);
        self.game_status = Some(snap);
        changed
    }

    /// `--screenshot` proof of one game-status state: feed recorded diag lines
    /// through the real observer and freeze the resulting snapshot for the capture.
    pub(super) fn screenshot_game_status(&mut self, which: &str) {
        use std::time::{Duration, Instant};
        let win64 = crate::api::paths::full_win64(&self.status)
            .or_else(|| crate::api::paths::tiny_win64(&self.status))
            .unwrap_or_else(|| std::env::temp_dir().join("openark-gui-proof-win64"));
        let mut obs = crate::join_observer::JoinObserver::new(
            crate::join_observer::ObserverConfig::from_win64(win64),
            Some(4242),
            Some("full"),
            Some("TheIsland".into()),
        );
        let now = Instant::now();
        let menu: &[&str] = &[
            r#"{"t_ms":120,"kind":"payload_loaded","msg":"payload loaded","version":1001}"#,
            r#"{"t_ms":9000,"kind":"heartbeat","msg":"hb","map":"MainMenu","loading":false,"in_body":false}"#,
            r#"{"t_ms":9100,"kind":"stream_stats","msg":"stream milestone main_menu","milestone":"main_menu","map":"MainMenu","wire_fetched_bytes":500000,"files_opened":12}"#,
        ];
        let snap = match which {
            "starting" => obs.poll(crate::game_watch::Poll { running: true, exit_code: None }, now),
            "mods" => {
                let t0 = now - Duration::from_secs(75);
                let mut lines = menu.to_vec();
                lines.push(r#"{"t_ms":20000,"kind":"modsync_start","msg":"111,222,333,444,555,666,777"}"#);
                lines.push(r#"{"t_ms":26000,"kind":"modsync_progress","msg":"2/7 ready, 140 MB","ready":2,"mb":140}"#);
                obs.feed_legacy_lines(&lines, t0);
                obs.poll(crate::game_watch::Poll { running: true, exit_code: None }, now)
            }
            "in-game" => {
                let mut lines = menu.to_vec();
                lines.push(r#"{"t_ms":43000,"kind":"heartbeat","msg":"hb","map":"TheIsland","loading":true,"in_body":false}"#);
                lines.push(r#"{"t_ms":45000,"kind":"stream_stats","msg":"streaming","milestone":"streaming","map":"TheIsland","wire_fetched_bytes":12000000,"files_opened":300}"#);
                lines.push(r#"{"t_ms":60000,"kind":"heartbeat","msg":"hb","map":"TheIsland","loading":false,"in_body":true}"#);
                lines.push(r#"{"t_ms":60100,"kind":"stream_stats","msg":"stream milestone world_spawn","milestone":"world_spawn","map":"TheIsland","wire_fetched_bytes":25000000,"files_opened":900}"#);
                obs.feed_legacy_lines(&lines, now);
                obs.poll(crate::game_watch::Poll { running: true, exit_code: None }, now)
            }
            "closed" => {
                obs.feed_legacy_lines(menu, now);
                self.game_exit = Some(std::sync::Arc::new(std::sync::Mutex::new(Some(-1073741819))));
                obs.poll(crate::game_watch::Poll { running: false, exit_code: Some(-1073741819) }, now)
            }
            _ => return,
        };
        self.join_observer = Some(obs);
        self.game_status = Some(snap);
    }

}

/// Everything `launch_ctx_run` needs, owned so it can run on a job thread.
pub(super) struct LaunchCtx {
    status: GameStatus,
    game: Game,
    prefs: Preferences,
    tiny_ready: bool,
    handoff: Option<PendingJoinHandoff>,
}

pub(super) fn tiny_origin_url_ctx(ctx: &LaunchCtx) -> Result<String, String> {
    let root = ctx
        .status
        .stream_dir
        .as_ref()
        .filter(|_| ctx.status.stream_dir_valid)
        .ok_or_else(|| "Tiny installation unavailable.".to_string())?;
    let receipt = crate::manifest::StreamInstallReceipt::load(ctx.game, root)?;
    let url = receipt.ok_or("Tiny installation unavailable.")?.stream_origin_url;
    if !url.starts_with("https://") && crate::patcher::parse_steam_origin(&url).is_none() {
        return Err("Run Tiny Install again to update it.".into());
    }
    Ok(url)
}

pub(super) fn find_running_ark_bg(status: &GameStatus, game: Game, preferred_win64: &Path) -> Option<(u32, PathBuf)> {
    let exe = game.exe_name();
    if let Some(&pid) = crate::api::process::pids_in(preferred_win64, exe).first() {
        return Some((pid, preferred_win64.to_path_buf()));
    }
    for other in [
        crate::api::paths::tiny_win64(status),
        crate::api::paths::full_win64(status),
    ]
    .into_iter()
    .flatten()
    {
        if other != preferred_win64 {
            if let Some(&pid) = crate::api::process::pids_in(&other, exe).first() {
                return Some((pid, other));
            }
        }
    }
    #[cfg(not(test))]
    {
        let pids = crate::api::process::pids_named(exe);
        if let [pid] = pids.as_slice() {
            let win64 = crate::api::process::exe_of(*pid)
                .and_then(|e| e.parent().map(PathBuf::from))
                .unwrap_or_else(|| preferred_win64.to_path_buf());
            return Some((*pid, win64));
        }
    }
    None
}

/// A player who owns ARK in Steam joins on that game: the launch preflight installs the small OpenARK patch
/// onto it when it is missing and repairs changed patch files (Plan::Repair). Only a player with no ARK folder
/// goes to Tiny (a multi-GB download). Dec 21: a friend with the full game clicked Join and was walked into a
/// 3-4 GB Tiny download, because this used to require the patch to be installed and intact already.
pub(super) fn joins_on_full_game(status: &GameStatus) -> bool {
    status.game_dir_valid
}

pub(super) fn launch_ctx_run(
    ctx: &LaunchCtx,
    server: Option<&Server>,
    password: &str,
    origin: Option<&str>,
) -> Result<Launched, String> {
    let tiny = origin.is_some();
    #[cfg(test)]
    if ctx.status.perf_installed || ctx.status.stream_installed || ctx.status.steam_running {
        panic!("test reached a real launch: test state sees an installed game or running Steam");
    }
    // A full game without the patch is fine: the preflight below installs it (Plan::Repair).
    if !tiny && !joins_on_full_game(&ctx.status) {
        return Err("Select your ARK folder, or turn on Tiny Install on Home.".into());
    }
    if tiny && !ctx.tiny_ready {
        return Err("Tiny installation incomplete.".into());
    }
    let preflight = crate::api::preflight::ensure_launch_ready(&crate::api::preflight::PreflightOptions {
        game_dir: ctx.status.game_dir.clone(),
        stream_dir: ctx.status.stream_dir.clone(),
        tiny,
        check_remote: true,
        allow_stale: false,
        server_wanted_payload: None,
    });
    if !preflight.ok {
        return Err(preflight
            .blocked_reason
            .unwrap_or_else(|| "OpenARK preflight check failed before launch.".into()));
    }
    let root = if tiny {
        ctx.status.stream_dir.as_ref()
    } else {
        ctx.status.game_dir.as_ref()
    }
    .ok_or("Select your ARK folder.")?;
    let dir = preflight.win64_dir.unwrap_or_else(|| ctx.game.win64_dir(root));

    let now_ms = crate::join_observer::now_unix_ms();
    let (join_id, started_unix_ms) = match ctx.handoff.as_ref() {
        Some(h) => (h.join_id.clone(), h.started_unix_ms),
        None => (crate::join_observer::new_join_id(), now_ms),
    };

    if let Some((running_pid, running_win64)) = find_running_ark_bg(&ctx.status, ctx.game, &dir) {
        return match server {
            Some(s) => join_running_ark_with(
                running_pid,
                running_win64,
                s,
                password,
                join_id,
                started_unix_ms,
                |pid, req| crate::api::game_agent::send_request(pid, req, 10),
            ),
            None => Err("ARK is already running. Close it before launching again.".into()),
        };
    }
    if server.is_none() && crate::steam::process_running("ShooterGame.exe") {
        return Err("ARK is already running. Close it before launching again.".into());
    }
    if !ctx.status.steam_running {
        if let Some(steam) = ctx
            .status
            .steam_root
            .as_ref()
            .map(|r| r.join("steam.exe"))
            .filter(|p| p.is_file())
        {
            Command::new(steam).spawn().map_err(|_| "Could not open Steam.")?;
            return Ok(Launched {
                note: "Opening Steam. Once signed in, press Launch or Join again.".into(),
                pid: 0,
                win64: PathBuf::new(),
                exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
                join_id: None,
                started_unix_ms: None,
                via_pipe: false,
            });
        }
        return Err("Open Steam and sign in first.".into());
    }

    let mut cmd = Command::new(ctx.game.exe_path(root));
    cmd.current_dir(&dir);
    if let Some(url) = origin {
        cmd.arg(format!("-arkstream={url}"));
    }
    if preflight.offline {
        cmd.arg("-arkoffline");
    }
    let ticket = match server {
        Some(s) => {
            let mut req = crate::api::launch::build_join_request(
                join_id.clone(),
                JoinSource::AppButton,
                s,
                password,
                started_unix_ms,
            );
            let res = crate::api::launch::write_join_request_file(&dir, &req);
            req.scrub_password();
            res?
        }
        None => None,
    };
    cmd.args(launcher::launch_args(ctx.prefs, None));
    let mut child = cmd.spawn().map_err(|e| format!("ARK could not start. {e}"))?;
    let pid = child.id();
    let exit = std::sync::Arc::new(std::sync::Mutex::new(None));
    let exit_tx = exit.clone();
    let req_path = dir.join(JOIN_REQUEST_FILE);
    std::thread::spawn(move || {
        if let Some(file) = ticket {
            use std::os::windows::io::AsRawHandle;
            let mut waited = 0u32;
            while waited < 120_000 && req_path.exists() {
                let r = unsafe {
                    windows_sys::Win32::System::Threading::WaitForSingleObject(child.as_raw_handle(), 250)
                };
                if r == 0 {
                    break;
                }
                waited += 250;
            }
            drop(file);
        }
        if let Ok(status) = child.wait() {
            let mut g = exit_tx.lock().unwrap_or_else(|p| p.into_inner());
            *g = status.code().map(i64::from);
        }
    });
    Ok(Launched {
        note: if server.is_some() { JOINING } else { LAUNCHING }.into(),
        pid,
        win64: dir,
        exit,
        join_id: Some(join_id),
        started_unix_ms: Some(started_unix_ms),
        via_pipe: false,
    })
}
