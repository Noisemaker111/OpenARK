//! Launch a verified patch directly. Passwords never enter process arguments or history.
use super::*;
use ark_contracts::join::{InstallMode, JoinSource, JoinStage, StageTiming};
use std::{fs, io::Write, os::windows::fs::OpenOptionsExt, process::Command};

/// Continuity from `SetupTiny` into `LaunchGame` so both stages share one `join_id`.
#[derive(Clone, Debug)]
pub(super) struct PendingJoinHandoff {
    pub(super) join_id: String,
    pub(super) started_unix_ms: u64,
    pub(super) seq: u64,
    pub(super) completed: Vec<StageTiming>,
}

/// `launch` note for a join that actually started ARK.
pub(super) const JOINING: &str = "Joining…";
/// `launch` note for a menu launch that actually started ARK.
pub(super) const LAUNCHING: &str = "Launching ARK…";

/// A started game process: what the watcher needs to follow this run.
pub(super) struct Launched {
    pub(super) note: String,
    pub(super) pid: u32,
    pub(super) win64: PathBuf,
    /// Filled with the process exit code when the waiter thread reaps it.
    pub(super) exit: std::sync::Arc<std::sync::Mutex<Option<i64>>>,
}

/// Path B at launch: install every missing subscribed mod into Tiny (copy /
/// unpack / one anonymous SteamCMD batch) before the game starts. Returns a
/// note for failures: the game still launches, but the player is told which
/// mods are missing instead of Join silently landing without them.
/// Installs the joined server's mods (from its A2S rules) into Tiny — only
/// those, at the advertised versions (Stage 59: another server's subscribed
/// set is `mods install`'s job, and a repeat join costs zero mod bytes).
pub(super) fn ensure_tiny_mods(
    cfg: &crate::patcher::PatcherConfig,
    root: &Path,
    copies: &[PathBuf],
    server_mods: &[steam_content::modcache::AdvertisedMod],
) -> Option<String> {
    let steam_root = cfg.steam_root_override.clone().or_else(|| steam_content::SteamRoot::discover().ok().map(|s| s.path().to_path_buf()))?;
    let steam = steam_content::SteamRoot::at(steam_root);
    let target_mods = root.join("ShooterGame/Content/Mods");
    if let Err(e) = std::fs::create_dir_all(&target_mods) {
        return Some(format!("Mods folder unavailable: {e}"));
    }
    let outcome = crate::workshop_install::install_missing(&steam, &target_mods, copies, &std::collections::BTreeMap::new(), server_mods, false, &|_| {});
    let problems: Vec<String> = outcome
        .errors
        .iter()
        .map(|(id, e)| format!("mod {id}: {e}"))
        .chain(outcome.pending.iter().map(|(id, r)| format!("mod {id}: {r}")))
        .collect();
    (!problems.is_empty()).then(|| problems.join("; "))
}

pub(super) fn artwork_path(steam: &Path) -> Option<PathBuf> {
    let root = steam.join("appcache/librarycache");
    [
        root.join("346110/library_hero.jpg"),
        root.join("346110_library_hero.jpg"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn pref_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK/launcher.json"))
}

pub(super) fn saved_tiny_folder() -> Option<PathBuf> {
    let path = pref_path()?.with_file_name("tiny-folder.json");
    let dir: PathBuf = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    dir.is_absolute().then_some(dir)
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

    pub(super) fn choices(&self) -> Vec<Server> {
        let mut rows = self.recent.clone();
        for server in launcher::cluster() {
            if !rows.iter().any(|s| s.key() == server.key()) {
                rows.push(server)
            }
        }
        rows
    }

    pub(super) fn start(&mut self, server: Option<Server>) {
        self.refresh();
        self.prefs.skip_intro = ark_contracts::client_options::Options::load().0[ark_contracts::client_options::SPLASH];
        self.notice = None;
        self.error_message = None;
        // Keep prompt/password alive until a launch actually succeeds, so a
        // failure (not installed, Steam closed, game already running, ...)
        // leaves the typed password untouched for an immediate retry.
        let full_ready = self.status.perf_installed
            && self.status.game_dir_valid
            && self.status.integrity_warnings.is_empty();
        if self.prefs.tiny_install || (server.is_some() && !full_ready) {
            // Tiny: launch when runnable, otherwise walk through Tiny Install first
            // (a Join continues straight into the server afterwards). The prompt and
            // password stay until a launch succeeds (see library.rs Event::Prepared).
            if self.tiny_ready() {
                self.prepare_launch(server);
            } else {
                self.begin_tiny_walkthrough(server);
            }
            return;
        }
        let mut pw = self.password.clone();
        let result = self.launch(server.as_ref(), &pw, None);
        super::passwords::wipe(&mut pw);
        match result {
            Ok(l) => self.launched_with(server.as_ref(), l),
            Err(e) => self.error_message = Some(e),
        }
    }

    /// The saved password for `server`, if remembering is available and one is saved.
    pub(super) fn saved_password(&self, server: &Server) -> Option<String> {
        super::passwords::get(self.password_store.as_deref()?, &server.key())
    }

    /// Prompt "Forget": drop the saved password for the prompted server and clear the field.
    pub(super) fn forget_password(&mut self) {
        if let (Some(path), Some(server)) = (self.password_store.as_deref(), self.prompt.as_ref()) {
            if !super::passwords::forget(path, &server.key()) {
                self.error_message = Some("Could not forget the saved password.".into());
                return;
            }
        }
        self.password_saved = false;
        super::passwords::wipe(&mut self.password);
        self.password_selected = false;
        self.password_focused = true;
    }

    /// A launch succeeded. Only a join that actually started (not "Opening Steam") saves the
    /// prompt's password when Remember is on; Remember off or a blank password forgets it.
    pub(super) fn launched(&mut self, server: Option<&Server>, note: String) {
        if let (Some(path), Some(server)) = (self.password_store.as_deref(), server) {
            if note == JOINING && self.prompt.as_ref() == Some(server) {
                let ok = if self.password_remember && !self.password.is_empty() {
                    super::passwords::set(path, &server.key(), &self.password)
                } else {
                    super::passwords::forget(path, &server.key())
                };
                if !ok {
                    self.error_message = Some("Joined, but could not remember the password.".into());
                }
            }
        }
        self.close_prompt();
        let started_game = note == JOINING || note == LAUNCHING;
        self.notice = Some(note);
        if started_game && self.join_observer.is_none() {
            self.arm_game_watch(server, None, None);
        }
    }

    /// A real launch succeeded (game process exists): follow it live and publish `LaunchGame`.
    pub(super) fn launched_with(&mut self, server: Option<&Server>, l: Launched) {
        let started = l.note == JOINING || l.note == LAUNCHING;
        self.launched(server, l.note.clone());
        if !started {
            return; // e.g. "Opening Steam…": no game process to follow yet
        }
        self.game_exit = Some(l.exit);
        self.arm_game_watch(server, Some(l.win64), Some(l.pid));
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
            // Wake-up thread: a join state or diag change posts WM_JOB_DONE so the new status
            // paints at once; the 250 ms timer stays as the backstop.
            let hwnd = self.lib.hwnd;
            if hwnd != 0 {
                obs.start_watching(move || {
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                            hwnd as HWND,
                            super::WM_JOB_DONE,
                            0,
                            0,
                        );
                    }
                });
            }
            self.join_observer = Some(obs);
        } else if let Some(pid) = pid {
            if let Some(obs) = self.join_observer.as_mut() {
                obs.set_pid(pid);
            }
        }
        self.join_observer.as_mut().expect("observer initialized")
    }

    fn arm_game_watch(&mut self, server: Option<&Server>, win64_override: Option<PathBuf>, pid: Option<u32>) {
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
            Some(h) => (h.join_id, h.started_unix_ms, h.seq.saturating_add(1), h.completed),
            None => (crate::join_observer::new_join_id(), now_ms, 1, Vec::new()),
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
        let exit = self.game_exit.as_ref().and_then(|a| a.lock().ok()).and_then(|g| *g);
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

    pub(super) fn launch(
        &self,
        server: Option<&Server>,
        password: &str,
        origin: Option<&str>,
    ) -> Result<Launched, String> {
        let tiny = origin.is_some();
        // Unit tests must never start Steam or ShooterGame.exe on the dev PC.
        #[cfg(test)]
        if self.status.perf_installed || self.status.stream_installed || self.status.steam_running {
            panic!("test reached a real launch: test state sees an installed game or running Steam");
        }
        if !tiny && (!self.status.perf_installed || !self.status.game_dir_valid) {
            return Err("Install OpenARK or turn on Tiny Install on Home first.".into());
        }
        if tiny && !self.tiny_ready() {
            return Err("Tiny installation incomplete.".into());
        }
        if !self.status.integrity_warnings.is_empty() {
            return Err("Patch files changed. Check the installation before playing.".into());
        }
        if crate::steam::process_running("ShooterGame.exe") {
            return Err("ARK is already running. Close it before launching again.".into());
        }
        if !self.status.steam_running {
            if let Some(steam) = self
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
                });
            }
            return Err("Open Steam and sign in first.".into());
        }
        let root = if tiny {
            self.status.stream_dir.as_ref()
        } else {
            self.status.game_dir.as_ref()
        }
        .ok_or("Select your ARK folder.")?;
        let dir = self.game.win64_dir(root);
        let mut cmd = Command::new(self.game.exe_path(root));
        cmd.current_dir(&dir);
        // No auto-update anywhere: the payload updates only when OpenARK itself is updated.
        cmd.arg("-arkoffline");
        if let Some(url) = origin {
            cmd.arg(format!("-arkstream={url}"));
        }
        let mut ticket = None;
        if let Some(s) = server.filter(|_| !password.is_empty()) {
            // v14 reads this handoff on startup. DELETE_ON_CLOSE also clears it if
            // the child fails to start or the launcher terminates before consumption.
            const DELETE_ON_CLOSE: u32 = 0x04000000;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .custom_flags(DELETE_ON_CLOSE)
                .open(dir.join("ark-join-now.txt"))
                .map_err(|_| "Could not queue this join. Check the game folder.")?;
            write!(file, "{}|{}|{}", s.address, s.query, password).map_err(|_| "Could not prepare join.")?;
            ticket = Some(file);
        }
        cmd.args(launcher::launch_args(self.prefs, server.filter(|_| ticket.is_none())));
        let mut child = cmd.spawn().map_err(|e| format!("ARK could not start. {e}"))?;
        let pid = child.id();
        let exit = std::sync::Arc::new(std::sync::Mutex::new(None));
        let exit_tx = exit.clone();
        std::thread::spawn(move || {
            if let Some(file) = ticket {
                use std::os::windows::io::AsRawHandle;
                // Bound the lifetime even if ARK hangs before the join watcher starts.
                unsafe {
                    windows_sys::Win32::System::Threading::WaitForSingleObject(child.as_raw_handle(), 120_000);
                }
                drop(file);
            }
            if let Ok(status) = child.wait() {
                if let Ok(mut g) = exit_tx.lock() {
                    *g = status.code().map(i64::from);
                }
            }
        });
        Ok(Launched {
            note: if server.is_some() { JOINING } else { LAUNCHING }.into(),
            pid,
            win64: dir,
            exit,
        })
    }
}
