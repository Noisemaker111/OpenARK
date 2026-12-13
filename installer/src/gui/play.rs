//! Launch a verified patch directly. Passwords never enter process arguments or history.
use super::*;
use std::{fs, io::Write, os::windows::fs::OpenOptionsExt, process::Command};

/// `launch` note for a join that actually started ARK.
pub(super) const JOINING: &str = "Joining…";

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
            if self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready) {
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
            Ok(note) => self.launched(server.as_ref(), note),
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
        self.notice = Some(note);
    }

    pub(super) fn launch(
        &self,
        server: Option<&Server>,
        password: &str,
        origin: Option<&str>,
    ) -> Result<String, String> {
        let tiny = origin.is_some();
        // Unit tests must never start Steam or ShooterGame.exe on the dev PC.
        #[cfg(test)]
        if self.status.perf_installed || self.status.stream_installed || self.status.steam_running {
            panic!("test reached a real launch: test state sees an installed game or running Steam");
        }
        if !tiny && (!self.status.perf_installed || !self.status.game_dir_valid) {
            return Err("Install OpenARK or turn on Tiny Install on Home first.".into());
        }
        if tiny && !self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready) {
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
                return Ok("Opening Steam. Once signed in, press Launch or Join again.".into());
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
        let current = std::fs::read(dir.join("d3d11.dll"))
            .ok()
            .is_some_and(|b| b.windows(11).any(|v| v == b"-arkupdates"));
        cmd.arg(if current && self.prefs.auto_update {
            "-arkupdates"
        } else {
            "-arkoffline"
        });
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
        std::thread::spawn(move || {
            if let Some(file) = ticket {
                use std::os::windows::io::AsRawHandle;
                // Bound the lifetime even if ARK hangs before the join watcher starts.
                unsafe {
                    windows_sys::Win32::System::Threading::WaitForSingleObject(child.as_raw_handle(), 120_000);
                }
                drop(file);
            }
            let _ = child.wait();
        });
        Ok(if server.is_some() {
            JOINING
        } else {
            "Launching ARK…"
        }
        .into())
    }
}
