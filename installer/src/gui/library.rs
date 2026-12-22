//! Background jobs: everything that reads the disk, the network or the game runs
//! on its own thread, and `poll` folds each result back into the app.

use super::*;
use crate::server_info::Info;
use std::{collections::HashMap, thread::JoinHandle};

#[derive(Default)]
pub(super) struct Library {
    /// Rune window waker so background job threads wake the UI at once instead of waiting on a poll.
    pub waker: Option<rune::Waker>,
    /// True in tests that want `JoinObserver` to spawn real watcher threads without a live window.
    pub wake_active: bool,
    pub options: ark_contracts::client_options::Options,
    /// The "Send diagnostics" switch (mirrors `crate::diagnostics::enabled()`).
    pub diagnostics: bool,
    /// Live server facts by key, for the password prompt.
    pub info: HashMap<String, Info>,
    pub selected_server: Option<String>,
    pub jobs: Vec<(JobKind, JoinHandle<Event>)>,
    pub checking: bool,
    pub updating: bool,
    /// A StatusRefresh/StartupSync job is in flight.
    pub refreshing: bool,
}

/// Every background job kind. `poll()` uses this to clean up exactly the
/// flags a failed/panicked job owned, so state can never wedge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobKind {
    StatusRefresh,
    StartupSync,
    Launch,
    ModuleToggle,
    DiagnosticsToggle,
    UpdateCheck,
    UpdateInstall,
    ModInstall,
    TinyInstall,
    SyncGameFiles,
    FriendCheck,
}

impl JobKind {
    /// Short label for error messages.
    pub(super) fn label(self) -> &'static str {
        match self {
            JobKind::StatusRefresh => "refresh",
            JobKind::StartupSync => "startup sync",
            JobKind::Launch => "launch",
            JobKind::ModuleToggle => "install change",
            JobKind::DiagnosticsToggle => "diagnostics switch",
            JobKind::UpdateCheck => "update check",
            JobKind::UpdateInstall => "update install",
            JobKind::ModInstall => "mod download",
            JobKind::TinyInstall => "Small install",
            JobKind::SyncGameFiles => "game file sync",
            JobKind::FriendCheck => "friends list check",
        }
    }
}

pub(super) enum Event {
    /// A worker panicked; `push_job` caught it and still woke the window.
    JobPanicked { kind: JobKind, message: String },
    /// Background inspect_status + recent.
    StatusRefreshed((GameStatus, Vec<Server>)),
    /// Startup payload sync + refresh finished off-thread.
    StartupSynced((GameStatus, Vec<Server>, Option<String>, Option<String>)),
    /// Background launch/join finished (pipe send included).
    LaunchedJob(Result<super::play::Launched, String>, Option<Server>),
    /// Background module install/uninstall; bool = steam-running warning.
    ModuleToggled(Result<bool, String>),
    DiagnosticsToggled(Result<(bool, &'static str), String>),
    UpdateAvailable(Result<Option<crate::releases::ReleaseCandidate>, String>, bool),
    /// `Ok(tag)` of an installed exe (relaunch) or payload-only release (`payload` = message).
    AppUpdated(Result<String, String>, Option<String>),
    /// One Workshop mod downloaded into the game (or why not).
    ModInstalled(Result<(), String>),
    TinyInstalled(Result<String, String>),
    Synced(Result<crate::api::preflight::PreflightReport, String>),
    /// What the friends list says about this player joining one of OpenARK's maps.
    FriendChecked(Server, ark_contracts::friends::FriendCheckStatus),
}

/// Updates are checked at launch, on the player's click, when the window comes
/// back to the front (at most once a minute) and every five minutes while idle.
/// GitHub's anonymous API allows 60 requests an hour per address.
const UPDATE_RECHECK_ON_FOCUS: std::time::Duration = std::time::Duration::from_secs(60);
const UPDATE_PERIODIC: std::time::Duration = std::time::Duration::from_secs(300);

impl AppState {
    pub(super) fn push_job(&mut self, kind: JobKind, fill: impl FnOnce() -> Event + Send + 'static) {
        let waker = self.lib.waker.clone();
        self.lib.jobs.push((
            kind,
            std::thread::spawn(move || {
                // A panicking worker must never wedge the UI: convert the panic
                // into an event and always wake the window.
                let event = std::panic::catch_unwind(std::panic::AssertUnwindSafe(fill)).unwrap_or_else(|payload| {
                    let message = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic".into());
                    Event::JobPanicked { kind, message }
                });
                if let Some(waker) = waker {
                    waker();
                }
                event
            }),
        ));
    }

    /// True when another job of `kind` is still queued or running.
    pub(super) fn has_pending_kind(&self, kind: JobKind) -> bool {
        self.lib.jobs.iter().any(|(k, _)| *k == kind)
    }

    pub(super) fn check_updates(&mut self, user_initiated: bool) {
        self.last_update_check = std::time::Instant::now();
        if !self.lib.checking && !self.lib.updating {
            self.lib.checking = true;
            let floor = crate::payload_release::installed_floor(&self.status, self.payload_dir_override.as_deref());
            self.push_job(JobKind::UpdateCheck, move || {
                Event::UpdateAvailable(crate::releases::check_available(floor), user_initiated)
            });
        }
    }

    /// Install the available update. Blocked tags clear and explain; a check older
    /// than two minutes is refreshed first.
    pub(super) fn install_available_update(&mut self) {
        let Some(cand) = self.available_update.clone() else { return };
        if self.update_blocked(&cand.tag) {
            self.available_update = None;
            self.notice = Some(format!(
                "Update {} was refused earlier (it did not match its release), so it is blocked. OpenARK will not offer it again automatically.",
                cand.tag
            ));
            return;
        }
        if self.last_update_check.elapsed() > std::time::Duration::from_secs(120) && !self.lib.checking {
            self.check_updates(true);
            return;
        }
        self.dismissed_update_tag = None;
        self.start_app_update(cand);
    }

    /// "Repair": background `ensure_launch_ready` + refresh.
    pub(super) fn start_sync_job(&mut self) {
        if self.busy_message.is_some() || self.lib.refreshing {
            return;
        }
        let opts = crate::api::preflight::PreflightOptions {
            game_dir: self.status.game_dir.clone().or_else(|| self.game_dir_override.clone()),
            stream_dir: self.status.stream_dir.clone().or_else(|| self.stream_dir_override.clone()),
            tiny: self.prefs.tiny_install,
            check_remote: false,
            allow_stale: true,
            server_wanted_payload: None,
        };
        self.busy_message = Some("Repairing game files…".into());
        self.error_message = None;
        self.push_job(JobKind::SyncGameFiles, move || {
            Event::Synced(Ok(crate::api::preflight::ensure_launch_ready(&opts)))
        });
    }

    pub(super) fn start_app_update(&mut self, candidate: crate::releases::ReleaseCandidate) {
        if self.lib.updating {
            return;
        }
        self.lib.updating = true;
        self.busy_message = Some(format!("Updating to {}…", candidate.tag));
        self.error_message = None;
        self.notice = None;
        if candidate.payload.is_some() {
            // Payload-only: no new exe, no relaunch; a running ARK swaps it in live.
            let targets = crate::payload_release::install_targets(&self.status);
            self.push_job(JobKind::UpdateInstall, move || match crate::payload_release::install(&candidate, &targets) {
                Ok(msg) => Event::AppUpdated(Ok(candidate.tag.clone()), Some(msg)),
                Err(e) => Event::AppUpdated(Err(e), None),
            });
            return;
        }
        self.push_job(JobKind::UpdateInstall, move || Event::AppUpdated(crate::releases::install_update(&candidate), None));
    }

    /// Clean up every flag owned by `kind` after a panic or join failure.
    pub(super) fn cleanup_panicked(&mut self, kind: JobKind) {
        match kind {
            JobKind::StatusRefresh | JobKind::StartupSync => self.lib.refreshing = false,
            JobKind::Launch | JobKind::ModuleToggle | JobKind::SyncGameFiles | JobKind::FriendCheck => self.busy_message = None,
            JobKind::DiagnosticsToggle | JobKind::ModInstall => {}
            JobKind::UpdateCheck => self.lib.checking = false,
            JobKind::UpdateInstall => {
                self.lib.updating = false;
                self.busy_message = None;
            }
            JobKind::TinyInstall => {
                self.busy_message = None;
                if let Some(walk) = self.tiny_walk.as_mut() {
                    walk.step = tiny_walkthrough::Step::Failed("The download was interrupted. Try again.".into());
                }
            }
        }
    }

    /// Background `inspect_status` + recent.
    pub(super) fn refresh_status_job(&mut self) {
        if self.lib.refreshing {
            return;
        }
        self.lib.refreshing = true;
        let cfg = self.current_config();
        let game = self.game;
        self.push_job(JobKind::StatusRefresh, move || {
            let status = inspect_status(&cfg, game);
            let recent = launcher::recent(status.game_dir.as_deref(), status.steam_root.as_deref());
            Event::StatusRefreshed((status, recent))
        });
    }

    /// Background startup payload sync + refresh (the window paints at once).
    pub(super) fn start_startup_sync_job(&mut self) {
        if self.lib.refreshing {
            return;
        }
        self.lib.refreshing = true;
        let cfg = self.current_config();
        let game = self.game;
        let status = self.status.clone();
        let payload_override = self.payload_dir_override.clone();
        self.push_job(JobKind::StartupSync, move || {
            Event::StartupSynced(super::startup_sync_background(cfg, game, status, payload_override))
        });
    }

    /// Periodic background update check while idle.
    pub(super) fn maybe_periodic_update_check(&mut self) -> bool {
        let due = self.screenshot_path.is_none()
            && !self.lib.checking
            && !self.lib.updating
            && self.busy_message.is_none()
            && self.last_update_check.elapsed() >= UPDATE_PERIODIC;
        if due {
            self.check_updates(false);
        }
        due
    }

    /// Folds finished jobs back in. Returns true when anything changed, and
    /// reports whether a mod finished downloading so the list is rescanned.
    pub(super) fn poll(&mut self) -> Polled {
        let mut polled = Polled::default();
        for i in (0..self.lib.jobs.len()).rev() {
            if !self.lib.jobs[i].1.is_finished() {
                continue;
            }
            polled.changed = true;
            let (kind, handle) = self.lib.jobs.swap_remove(i);
            match handle.join() {
                Ok(Event::JobPanicked { kind, message }) => {
                    self.cleanup_panicked(kind);
                    self.error_message = Some(format!("{} failed: {message}", kind.label()));
                    if kind == JobKind::TinyInstall {
                        self.publish_tiny_walk_snapshot(true);
                    }
                }
                Ok(Event::StatusRefreshed((status, recent))) => {
                    self.lib.refreshing = false;
                    self.status = status;
                    self.recent = recent;
                    polled.status = true;
                }
                Ok(Event::StartupSynced((status, recent, notice, error))) => {
                    self.lib.refreshing = false;
                    self.status = status;
                    self.recent = recent;
                    polled.status = true;
                    if let Some(n) = notice {
                        self.notice = Some(n);
                    }
                    if let Some(e) = error {
                        self.error_message = Some(e);
                    }
                }
                Ok(Event::LaunchedJob(result, server)) => match result {
                    Ok(l) => {
                        polled.joined = server.as_ref().filter(|_| l.note == play::JOINING).map(Server::key);
                        self.launched_with(server.as_ref(), l);
                    }
                    Err(e) => {
                        self.busy_message = None;
                        self.error_message = Some(e);
                    }
                },
                Ok(Event::ModuleToggled(result)) => {
                    self.busy_message = None;
                    match result {
                        Ok(warn) => {
                            self.error_message = None;
                            self.needs_steam_restart = warn;
                        }
                        Err(e) => self.error_message = Some(humanize_error(&e)),
                    }
                    self.refresh_status_job();
                }
                Ok(Event::DiagnosticsToggled(result)) => match result {
                    Ok((on, line)) => {
                        self.lib.diagnostics = on;
                        self.notice = Some(line.into());
                    }
                    Err(e) => self.error_message = Some(e),
                },
                Ok(Event::UpdateAvailable(res, user_initiated)) => {
                    self.lib.checking = false;
                    match res {
                        Ok(Some(cand)) => {
                            self.available_update = (!self.update_blocked(&cand.tag)).then_some(cand);
                        }
                        Ok(None) => {
                            self.available_update = None;
                            if user_initiated {
                                self.notice = Some("OpenARK is up to date.".into());
                            }
                        }
                        Err(e) => {
                            if user_initiated {
                                self.notice = Some(e);
                            }
                        }
                    }
                }
                Ok(Event::AppUpdated(res, payload_msg)) => {
                    self.lib.updating = false;
                    self.busy_message = None;
                    match res {
                        Ok(_) if payload_msg.is_some() => {
                            self.available_update = None;
                            self.notice = payload_msg;
                            self.start_startup_sync_job();
                        }
                        Ok(tag) => {
                            self.available_update = None;
                            self.notice = Some(format!("Updated to {tag}. Restarting…"));
                            self.pending_relaunch = Some(tag);
                        }
                        Err(e) => self.error_message = Some(e),
                    }
                }
                Ok(Event::ModInstalled(result)) => {
                    polled.mods = true;
                    if let Err(e) = result {
                        self.notice = Some(e);
                    }
                }
                Ok(Event::FriendChecked(server, status)) => {
                    self.busy_message = None;
                    self.friend_checked(server, status);
                }
                Ok(Event::Synced(result)) => {
                    self.busy_message = None;
                    match result {
                        Ok(report) if report.ok => self.notice = Some("Game files repaired.".into()),
                        Ok(report) => {
                            self.error_message = Some(
                                report
                                    .blocked_reason
                                    .or(report.loader_last_error)
                                    .unwrap_or_else(|| "Game files still need repair. Try again.".into()),
                            );
                        }
                        Err(e) => self.error_message = Some(e),
                    }
                    self.refresh_status_job();
                }
                Ok(Event::TinyInstalled(result)) => self.tiny_install_finished(result),
                Err(_) => {
                    self.cleanup_panicked(kind);
                    self.error_message = Some(format!("{} failed.", kind.label()));
                }
            }
        }
        polled
    }

    /// Called when the window is activated again.
    pub(super) fn recheck_updates_on_focus(&mut self) {
        if self.screenshot_path.is_none()
            && !self.lib.checking
            && !self.lib.updating
            && self.busy_message.is_none()
            && self.last_update_check.elapsed() >= UPDATE_RECHECK_ON_FOCUS
        {
            self.check_updates(false);
        }
    }

    pub(super) fn prepare_menu(&mut self) {
        self.start_tiny(None);
    }

    /// Set up the small install; a ready one is left alone. Installing never
    /// launches by itself: the walkthrough ends on a Launch button.
    pub(super) fn tiny_home_action(&mut self) {
        if !self.tiny_ready() {
            self.begin_tiny_walkthrough(None);
        }
    }
}

/// What one `poll` changed.
#[derive(Debug, Default)]
pub(super) struct Polled {
    pub changed: bool,
    /// The install status or join history was re-read.
    pub status: bool,
    /// A Workshop download finished.
    pub mods: bool,
    /// The server a join just started on.
    pub joined: Option<String>,
}
