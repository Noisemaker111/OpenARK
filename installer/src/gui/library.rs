use super::*;
use crate::{server_info::Info, workshop::Mod};
use std::{
    collections::HashMap,
    thread::JoinHandle,
};
pub(super) struct Library {
    pub tab: u8,
    pub header: Vec<u8>,
    pub header_size: (i32, u32),
    /// Pixel scroll offset of the one long list (Servers/Mods tabs).
    pub scroll_px: i32,
    /// (drag start mouse y, thumb grab offset) in physical px while the
    /// scrollbar thumb is being dragged.
    pub scroll_drag: Option<(i32, i32)>,
    /// Main window handle (0 until WM_CREATE), so job threads can wake the
    /// UI thread with WM_JOB_DONE instead of waiting for the 250 ms poll.
    pub hwnd: usize,
    pub detail: Option<usize>,
    pub search: String,
    pub typing: bool,
    pub local_only: bool,
    pub server_sort: u8,
    /// Servers segmented filter: 0 All | 1 Tiny | 2 OpenARK (mirrors tiny_only).
    pub server_filter: u8,
    /// Mods segmented filter: 0 All | 1 Installed | 2 Updates.
    pub mod_filter: u8,
    /// Mod sort cycle: 0 Popular | 1 Name | 2 Updated.
    pub mod_sort: u8,
    pub tiny_only: bool,
    pub loading: bool,
    /// A follow-up Steam batch is being fetched and appended.
    pub loading_more: bool,
    /// More Workshop rows exist beyond those loaded (per Steam total_count).
    pub more: bool,
    /// Total Workshop results Steam reported for the current query.
    pub mod_total: Option<u64>,
    /// Last Steam batch (30 rows/request) loaded; 0 = none/local-only.
    pub mod_steam_page: usize,
    /// Query the loaded Workshop rows belong to (typed search may differ
    /// while a debounced Steam search is pending).
    pub mod_query: String,
    /// Debounce deadline for Workshop Steam search after typing pauses.
    pub search_due: Option<std::time::Instant>,
    /// A debounced search fired while a request was in flight; run it when
    /// that request lands (one request in flight, newest query wins).
    pub workshop_pending: bool,
    pub pending: usize,
    pub generation: u64,
    pub options: ark_contracts::client_options::Options,
    /// Home "Send diagnostics" switch (mirrors `crate::diagnostics::enabled()`).
    pub diagnostics: bool,
    pub mods: Vec<Mod>,
    pub info: HashMap<String, Info>,
    /// Servers whose live info was asked for and answered (or failed), so
    /// a tab round-trip does not re-query ones that already filled in.
    pub queried: std::collections::HashSet<String>,
    /// Workshop batches kept for the session, keyed by (local_only, search,
    /// steam page), so switching tabs shows rows at once.
    pub mod_cache: HashMap<(bool, String, usize), (Vec<Mod>, Option<u64>)>,
    /// Mod ids whose background enrichment is already running, so repeated
    /// paints and tab switches do not queue duplicate detail fetches.
    pub enriching: std::collections::HashSet<u64>,
    /// Mod ids with a thumbnail fetch already queued (visible rows only).
    pub thumb_pending: std::collections::HashSet<u64>,
    pub selected_server: Option<String>,
    pub jobs: Vec<(JobKind, JoinHandle<Event>)>,
    pub checking: bool,
    pub updating: bool,
    /// A StatusRefresh/StartupSync job is in flight.
    pub refreshing: bool,
    /// Bounded LRU of decoded GDI+ images (pointer as usize), freed on destroy.
    pub image_cache: HashMap<std::path::PathBuf, usize>,
    pub image_cache_order: Vec<std::path::PathBuf>,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            tab: 0,
            header: Vec::new(),
            header_size: (0, 0),
            scroll_px: 0,
            scroll_drag: None,
            hwnd: 0,
            detail: None,
            search: String::new(),
            typing: false,
            local_only: false,
            server_sort: 0,
            server_filter: 0,
            mod_filter: 0,
            mod_sort: 0,
            tiny_only: false,
            loading: false,
            loading_more: false,
            more: false,
            mod_total: None,
            mod_steam_page: 0,
            mod_query: String::new(),
            search_due: None,
            workshop_pending: false,
            pending: 0,
            generation: 0,
            options: Default::default(),
            diagnostics: false,
            mods: Vec::new(),
            info: HashMap::new(),
            queried: std::collections::HashSet::new(),
            mod_cache: HashMap::new(),
            enriching: std::collections::HashSet::new(),
            thumb_pending: std::collections::HashSet::new(),
            selected_server: None,
            jobs: Vec::new(),
            checking: false,
            updating: false,
            refreshing: false,
            image_cache: HashMap::new(),
            image_cache_order: Vec::new(),
        }
    }
}
/// Every background job kind. `poll()` uses this to clean up exactly the
/// flags a failed/panicked/stale job owned, so state can never wedge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobKind {
    StatusRefresh,
    StartupSync,
    Launch,
    ModuleToggle,
    DiagnosticsToggle,
    UpdateCheck,
    UpdateInstall,
    ServerInfo,
    ServerOrigin,
    ModSearch,
    ModExtras,
    TinyInstall,
    SyncGameFiles,
}

impl JobKind {
    /// Jobs shown as the window's busy message, with its buttons off. `poll` clears the message
    /// when the last of them ends, however it ends, so no result handler has to.
    pub(super) fn shows_busy(self) -> bool {
        matches!(
            self,
            JobKind::Launch
                | JobKind::ModuleToggle
                | JobKind::DiagnosticsToggle
                | JobKind::UpdateInstall
                | JobKind::TinyInstall
                | JobKind::SyncGameFiles
        )
    }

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
            JobKind::ServerInfo => "server query",
            JobKind::ServerOrigin => "server query",
            JobKind::ModSearch => "Workshop search",
            JobKind::ModExtras => "mod details",
            JobKind::TinyInstall => "Tiny Install",
            JobKind::SyncGameFiles => "game file sync",
        }
    }
}

pub(super) enum Event {
    /// A worker panicked; `push_job` caught it and still posted WM_JOB_DONE.
    JobPanicked { kind: JobKind, message: String },
    /// Background inspect_status + recent + artwork.
    StatusRefreshed((crate::patcher::GameStatus, Vec<Server>, Option<std::path::PathBuf>, bool)),
    /// Startup payload sync + refresh finished off-thread.
    StartupSynced((crate::patcher::GameStatus, Vec<Server>, Option<std::path::PathBuf>, Option<String>, Option<String>)),
    /// Background launch/join finished (pipe send included).
    LaunchedJob(Result<super::play::Launched, String>, Option<Server>),
    /// Background module install/uninstall; bool = steam-running warning.
    ModuleToggled(Result<bool, String>),
    /// Background diagnostics toggle.
    DiagnosticsToggled(Result<(bool, &'static str), String>),
    /// A2S_INFO for one server, returned as soon as it lands; its origin
    /// probe runs beside it and reports through `Origin`.
    Server(u64, String, Option<Info>, Option<JoinHandle<Event>>),
    /// Tiny origin discovered on its own slower A2S_RULES round trip, after
    /// the row already filled in from A2S_INFO.
    Origin(
        u64,
        String,
        Option<ark_contracts::stream_origin::StreamOriginAdvertisement>,
        Option<Vec<steam_content::modcache::AdvertisedMod>>,
    ),
    /// Thumbnail paths fetched in the background for the visible rows,
    /// plus every id that was requested (so failures also clear pending).
    Thumbnails(Vec<u64>, Vec<(u64, std::path::PathBuf)>),
    /// One mod's missing detail fields, fetched in the background.
    Enriched(Mod),
    UpdateAvailable(Result<Option<crate::releases::ReleaseCandidate>, String>, bool),
    /// `Ok(tag)` of an installed exe (relaunch) or payload-only release (`payload` = message).
    AppUpdated(Result<String, String>, Option<String>),
    Mods(u64, ModPageKey, Result<(Vec<Mod>, Option<u64>), String>),
    TinyInstalled(Result<String, String>),
    Synced(Result<crate::api::preflight::PreflightReport, String>),
}
use super::scroll::{mods_more, visible_range_vh, ModPageKey};
/// No timer polling. Updates are checked at launch, on the user's click, and
/// when the window comes back to the front at most this often. GitHub's
/// anonymous API allows 60 requests/hour per IP, so this also stays well clear.
// Switching back to the window re-checks (cached ETag / tiny version.json), at most once a minute.
const UPDATE_RECHECK_ON_FOCUS: std::time::Duration = std::time::Duration::from_secs(60);
/// Mid-session update notice: re-check this often while idle (GitHub anonymous
/// limit is 60/h per IP; one call per 5 min stays well clear).
const UPDATE_PERIODIC: std::time::Duration = std::time::Duration::from_secs(300);

impl AppState {
    pub(super) fn load_browser(&mut self) {
        // Screenshot proof: never spawn network jobs (capture waits on jobs).
        if self.screenshot_path.is_some() {
            return;
        }
        self.lib.detail = None;
        self.lib.typing = false;
        self.lib.generation += 1;
        let generation = self.lib.generation;
        self.error_message = None;
        self.notice = None;
        if self.lib.tab == 1 {
            // Rows already filled in stay on screen: only servers never
            // queried this session get a fresh A2S_INFO, and each fills in
            // as soon as its reply lands instead of waiting for a batch.
            // The slower A2S_RULES origin lookup runs beside it.
            self.lib.pending = 0;
            for server in self.choices().into_iter().take(24) {
                let key = server.key();
                if self.lib.queried.contains(&key) {
                    continue;
                }
                self.lib.queried.insert(key.clone());
                self.lib.pending += 1;
                let wake_hwnd = self.lib.hwnd;
                self.push_job(JobKind::ServerInfo, move || {
                    // INFO and RULES run beside each other, not one after
                    // the other: the row draws on INFO alone.
                    let origin_server = server.clone();
                    let key2 = key.clone();
                    let origin_job = std::thread::spawn(move || {
                        let (origin, mods) = crate::server_info::query_origin_and_mods(&origin_server);
                        if let Some(fresh) = &mods {
                            crate::server_info::remember_server_mods(&origin_server, fresh);
                        }
                        if wake_hwnd != 0 {
                            unsafe {
                                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                                    wake_hwnd as HWND,
                                    WM_JOB_DONE,
                                    0,
                                    0,
                                );
                            }
                        }
                        Event::Origin(generation, key2, origin, mods)
                    });
                    Event::Server(
                        generation,
                        key,
                        crate::server_info::query_info(&server),
                        Some(origin_job),
                    )
                });
            }
        } else if self.lib.tab == 2 {
            if self.lib.local_only {
                // One unfiltered local list; the paint filters it instantly
                // as the user types, so the search never reloads inventory.
                let key: ModPageKey = (true, String::new(), 0);
                if let Some((mods, total)) = self.lib.mod_cache.get(&key).cloned() {
                    self.lib.mods = mods;
                    self.lib.mod_total = total;
                    self.lib.mod_steam_page = 0;
                    self.lib.mod_query = String::new();
                    self.lib.more = false;
                    self.lib.loading = false;
                    self.lib.loading_more = false;
                    self.queue_mod_extras();
                    return;
                }
                let game = self.status.game_dir.clone();
                let steam = self.status.steam_root.clone();
                self.lib.mods.clear();
                self.lib.loading = true;
                self.lib.loading_more = false;
                self.lib.more = false;
                self.lib.mod_total = None;
                self.lib.mod_steam_page = 0;
                self.lib.mod_query = String::new();
                self.push_job(JobKind::ModSearch, move || {
                    let mut local = crate::workshop::inventory(game.as_deref(), steam.as_deref());
                    local.sort_by(|a, b| {
                        b.subscribers
                            .cmp(&a.subscribers)
                            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    });
                    for item in &mut local {
                        if item.preview.is_none() {
                            item.preview = crate::workshop::cached_preview_path(item.id);
                        }
                    }
                    let total = Some(local.len() as u64);
                    Event::Mods(generation, key, Ok((local, total)))
                });
            } else {
                // First Steam batch (30 requested rows); further batches
                // append through maybe_load_more() near the end of the list.
                let query = self.lib.search.trim().to_owned();
                let key: ModPageKey = (false, query.clone(), 1);
                if let Some((mods, total)) = self.lib.mod_cache.get(&key).cloned() {
                    // Seen this session: show it at once, no refetch on tab
                    // switches.
                    let more = mods_more(mods.len(), total, mods.len());
                    self.lib.mods = mods;
                    self.lib.mod_total = total;
                    self.lib.mod_steam_page = 1;
                    self.lib.mod_query = query;
                    self.lib.more = more;
                    self.lib.loading = false;
                    self.lib.loading_more = false;
                    self.queue_mod_extras();
                    return;
                }
                let game = self.status.game_dir.clone();
                let steam = self.status.steam_root.clone();
                self.lib.mods.clear();
                self.lib.loading = true;
                self.lib.loading_more = false;
                self.lib.more = false;
                self.lib.mod_total = None;
                self.lib.mod_steam_page = 0;
                self.lib.mod_query = query.clone();
                self.push_job(JobKind::ModSearch, move || {
                    let local = crate::workshop::inventory(game.as_deref(), steam.as_deref());
                    Event::Mods(
                        generation,
                        key,
                        crate::workshop::browse_steam(local, &query, 1),
                    )
                });
            }
        }
    }

    /// Queue background thumbnail downloads and missing-detail enrichment
    /// for the rows near view only (a long accumulated list must not fetch
    /// previews for rows the user has never scrolled to). Runs once per row
    /// per session; results merge into the rows by id when they arrive.
    pub(super) fn queue_mod_extras(&mut self) {
        if self.screenshot_path.is_some() {
            return;
        }
        if self.lib.tab == 2 && self.lib.detail.is_none() {
            let indices = self.lib.filtered_mods();
            let (start, end) = visible_range_vh(self.lib.scroll_px, indices.len(), self.list_view_h());
            let missing: Vec<Mod> = indices[start..end]
                .iter()
                .filter_map(|&i| self.lib.mods.get(i))
                .filter(|m| {
                    m.preview.is_none()
                        && m.preview_url.is_some()
                        && !self.lib.thumb_pending.contains(&m.id)
                })
                .cloned()
                .collect();
            if !missing.is_empty() {
                let requested: Vec<u64> = missing.iter().map(|m| m.id).collect();
                self.lib.thumb_pending.extend(requested.iter().copied());
                self.push_job(JobKind::ModExtras, move || {
                    Event::Thumbnails(requested, crate::workshop::fetch_thumbnails(&missing))
                });
            }
        }
        let detail = self.lib.detail.and_then(|i| self.lib.mods.get(i).cloned());
        let targets: Vec<Mod> = if self.lib.local_only {
            let indices = self.lib.filtered_mods();
            let (start, end) = visible_range_vh(self.lib.scroll_px, indices.len(), self.list_view_h());
            let mut v: Vec<Mod> = indices[start..end]
                .iter()
                .filter_map(|&i| self.lib.mods.get(i))
                .filter(|m| !self.lib.enriching.contains(&m.id))
                .cloned()
                .collect();
            if let Some(d) = &detail {
                if !v.iter().any(|m| m.id == d.id) {
                    v.push(d.clone());
                }
            }
            v
        } else {
            detail.into_iter().collect()
        };
        for item in targets {
            if self.lib.enriching.insert(item.id) {
                self.push_job(JobKind::ModExtras, move || Event::Enriched(crate::workshop::enrich_one(&item)));
            }
        }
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
    /// Install the available update (bottom-left card + footer button share this).
    /// Blocked tags clear + explain; a >120 s stale check refreshes instead.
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

    /// Home "Sync now"/"Repair now": background `ensure_launch_ready` + refresh.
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
        self.busy_message = Some("Syncing game files…".into());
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
    /// Clean up every flag owned by `kind` after a panic/join failure.
    pub(super) fn cleanup_panicked(&mut self, kind: JobKind) {
        match kind {
            JobKind::StatusRefresh | JobKind::StartupSync => self.lib.refreshing = false,
            JobKind::Launch | JobKind::ModuleToggle | JobKind::DiagnosticsToggle | JobKind::SyncGameFiles => {}
            JobKind::UpdateCheck => self.lib.checking = false,
            JobKind::UpdateInstall => self.lib.updating = false,
            JobKind::ServerInfo => self.lib.pending = self.lib.pending.saturating_sub(1),
            JobKind::ServerOrigin => {}
            JobKind::ModSearch => {
                if !self.has_pending_kind(JobKind::ModSearch) {
                    self.lib.loading = false;
                    self.lib.loading_more = false;
                    self.lib.workshop_pending = false;
                }
            }
            JobKind::ModExtras => {
                self.lib.thumb_pending.clear();
                self.lib.enriching.clear();
            }
            JobKind::TinyInstall => {
                if let Some(walk) = self.tiny_walk.as_mut() {
                    walk.step = tiny_walkthrough::Step::Failed("Tiny Install was interrupted. Try again.".into());
                }
            }
        }
    }

    /// Background `inspect_status` + recent + artwork; never blocks WndProc.
    pub(super) fn refresh_status_job(&mut self, reload_browser: bool) {
        if self.lib.refreshing {
            return;
        }
        self.lib.refreshing = true;
        let cfg = self.current_config();
        let game = self.game;
        self.push_job(JobKind::StatusRefresh, move || {
            let status = inspect_status(&cfg, game);
            let recent = launcher::recent(status.game_dir.as_deref(), status.steam_root.as_deref());
            let artwork = status.steam_root.as_deref().and_then(super::play::artwork_path);
            Event::StatusRefreshed((status, recent, artwork, reload_browser))
        });
    }

    /// Background startup payload sync + refresh (window paints immediately).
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

    /// Periodic (5 min) background update check while idle.
    pub(super) fn maybe_periodic_update_check(&mut self) -> bool {
        if self.screenshot_path.is_none()
            && !self.lib.checking
            && !self.lib.updating
            && self.busy_message.is_none()
            && self.last_update_check.elapsed() >= UPDATE_PERIODIC
        {
            self.check_updates(false);
            true
        } else {
            false
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for i in (0..self.lib.jobs.len()).rev() {
            if !self.lib.jobs[i].1.is_finished() {
                continue;
            }
            changed = true;
            let (kind, handle) = self.lib.jobs.swap_remove(i);
            // Before the result is handled: handling it may start the next job.
            if kind.shows_busy() && !self.lib.jobs.iter().any(|(k, _)| k.shows_busy()) {
                self.busy_message = None;
            }
            match handle.join() {
                Ok(Event::JobPanicked { kind, message }) => {
                    self.cleanup_panicked(kind);
                    self.error_message = Some(format!("{} failed: {message}", kind.label()));
                    if kind == JobKind::TinyInstall {
                        self.publish_tiny_walk_snapshot(true);
                    }
                }
                Ok(Event::StatusRefreshed((status, recent, artwork, reload_browser))) => {
                    self.lib.refreshing = false;
                    self.status = status;
                    self.recent = recent;
                    self.artwork = artwork;
                    if reload_browser && self.lib.tab != 0 && self.tiny_walk.is_none() && self.prompt.is_none() {
                        self.load_browser();
                    }
                }
                Ok(Event::StartupSynced((status, recent, artwork, notice, error))) => {
                    self.lib.refreshing = false;
                    self.status = status;
                    self.recent = recent;
                    self.artwork = artwork;
                    if let Some(n) = notice {
                        self.notice = Some(n);
                    }
                    if let Some(e) = error {
                        self.error_message = Some(e);
                    }
                }
                Ok(Event::LaunchedJob(result, server)) => match result {
                    Ok(l) => self.launched_with(server.as_ref(), l),
                    Err(e) => self.error_message = Some(e),
                },
                Ok(Event::ModuleToggled(result)) => {
                    match result {
                        Ok(warn) => {
                            self.error_message = None;
                            self.needs_steam_restart = warn;
                        }
                        Err(e) => self.error_message = Some(humanize_error(&e)),
                    }
                    self.refresh_status_job(false);
                }
                Ok(Event::DiagnosticsToggled(result)) => {
                    match result {
                    Ok((on, line)) => {
                        self.lib.diagnostics = on;
                        self.notice = Some(line.into());
                    }
                    Err(e) => self.error_message = Some(e),
                    }
                }
                Ok(Event::Server(g, k, v, origin_job)) => {
                    if let Some(job) = origin_job {
                        self.lib.jobs.push((JobKind::ServerOrigin, job));
                    }
                    if g == self.lib.generation {
                        self.lib.pending = self.lib.pending.saturating_sub(1);
                        if let Some(v) = v {
                            self.lib.info.insert(k, v);
                        }
                    }
                }
                Ok(Event::Origin(g, k, origin, mods)) if g == self.lib.generation => {
                    if let Some(v) = self.lib.info.get_mut(&k) {
                        v.origin = origin;
                        if let Some(mods) = mods {
                            v.mods = mods;
                        }
                    }
                }
                Ok(Event::Thumbnails(requested, paths)) => {
                    for id in &requested {
                        self.lib.thumb_pending.remove(id);
                    }
                    for (id, path) in paths {
                        for m in &mut self.lib.mods {
                            if m.id == id && m.preview.is_none() {
                                m.preview = Some(path.clone());
                            }
                        }
                        for (cached, _) in self.lib.mod_cache.values_mut() {
                            for m in cached.iter_mut() {
                                if m.id == id && m.preview.is_none() {
                                    m.preview = Some(path.clone());
                                }
                            }
                        }
                    }
                }
                Ok(Event::Enriched(fresh)) => {
                    self.lib.enriching.remove(&fresh.id);
                    for m in &mut self.lib.mods {
                        if m.id == fresh.id {
                            *m = fresh.clone();
                        }
                    }
                    for (cached, _) in self.lib.mod_cache.values_mut() {
                        for m in cached.iter_mut() {
                            if m.id == fresh.id {
                                *m = fresh.clone();
                            }
                        }
                    }
                }
                Ok(Event::Mods(g, key, result)) => {
                    if g != self.lib.generation {
                        // Stale generation: never wedge loading flags, but do
                        // not clear a newer search still in flight.
                        if !self.has_pending_kind(JobKind::ModSearch) {
                            self.lib.loading = false;
                            self.lib.loading_more = false;
                            if self.lib.workshop_pending {
                                self.lib.workshop_pending = false;
                                if self.lib.tab == 2 && !self.lib.local_only {
                                    self.lib.scroll_px = 0;
                                    self.load_browser();
                                }
                            }
                        }
                        continue;
                    }
                    let was_more = self.lib.loading_more;
                    self.lib.loading = false;
                    self.lib.loading_more = false;
                    match result {
                        Ok((batch, total)) => {
                            let batch_len = batch.len();
                            let more = !key.0 && mods_more(
                                if key.2 > 1 {
                                    self.lib.mods.len() + batch_len
                                } else {
                                    batch_len
                                },
                                total,
                                batch_len,
                            );
                            self.lib.mod_cache.insert(key.clone(), (batch.clone(), total));
                            if key.2 > 1 {
                                self.append_mods(batch);
                                self.lib.mod_steam_page = key.2;
                            } else {
                                self.lib.mods = batch;
                                self.lib.mod_steam_page = if key.0 { 0 } else { 1 };
                            }
                            self.lib.mod_total = total;
                            self.lib.more = more;
                            self.queue_mod_extras();
                            self.maybe_load_more();
                        }
                        Err(e) => {
                            if !was_more {
                                self.lib.mods.clear();
                            }
                            self.lib.more = false;
                            self.error_message = Some(e);
                        }
                    }
                    if self.lib.workshop_pending {
                        self.lib.workshop_pending = false;
                        if self.lib.tab == 2
                            && !self.lib.local_only
                            && self.lib.search.trim() != key.1
                        {
                            self.lib.scroll_px = 0;
                            self.load_browser();
                        }
                    }
                }
                Ok(Event::UpdateAvailable(res, user_initiated)) => {
                    self.lib.checking = false;
                    match res {
                        Ok(Some(cand)) => {
                            if self.update_blocked(&cand.tag) {
                                self.available_update = None;
                            } else {
                                self.available_update = Some(cand.clone());
                                self.prompted_update_tag = Some(cand.tag.clone());
                                // Bottom-left card visibility is derived in
                                // paint/banner.rs (dismissed tag != this tag).
                                self.notice = Some(if cand.payload.is_some() {
                                    format!("Game fixes {} are available (no restart needed).", cand.tag)
                                } else {
                                    format!("OpenARK {} is available.", cand.tag)
                                });
                            }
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
                        Err(e) => {
                            self.error_message = Some(e);
                        }
                    }
                }
                Ok(Event::Synced(result)) => {
                    match result {
                        Ok(report) if report.ok => {
                            self.notice = Some("Game files synced with this app.".into());
                        }
                        Ok(report) => {
                            self.error_message = Some(
                                report.blocked_reason.or(report.loader_last_error)
                                    .unwrap_or_else(|| "Game files need repair — try Sync again.".into()),
                            );
                        }
                        Err(e) => self.error_message = Some(e),
                    }
                    self.refresh_status_job(false);
                }
                Ok(Event::TinyInstalled(result)) => self.tiny_install_finished(result),
                Ok(_) => {}
                Err(_) => {
                    self.cleanup_panicked(kind);
                    self.error_message = Some(format!("{} failed.", kind.label()));
                }
            }
        }
        changed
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
    pub(super) fn select_tab(&mut self, tab: u8) {
        // Keep the Workshop search for this session when re-selecting the
        // same tab: switching away and back must show the same rows at once
        // (session cache), not a blank "Loading Workshop…" restart. Servers
        // keep their filled-in info the same way (load_browser skips
        // already-queried servers). A different tab starts at the top.
        let keep = tab == 2 && self.lib.tab == 2;
        self.lib.tab = tab;
        if !keep {
            self.lib.scroll_px = 0;
            self.lib.search_due = None;
            self.lib.workshop_pending = false;
        }
        self.close_prompt();
        self.lib.options = ark_contracts::client_options::Options::load();
        if !keep {
            self.lib.search.clear();
        }
        self.load_browser();
    }
    pub(super) fn prepare_menu(&mut self) {
        self.start_tiny(None);
    }
    /// Home Tiny-row button when Tiny is not installed yet: open the Tiny Install walkthrough.
    /// (A ready row reads "Installed" and its click is routed to Uninstall in events.rs.)
    /// Installing never auto-launches; the walkthrough ends on a Launch button.
    pub(super) fn tiny_home_action(&mut self) {
        if !self.tiny_ready() {
            self.begin_tiny_walkthrough(None);
        }
    }
}
