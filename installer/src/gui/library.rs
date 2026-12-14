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
    pub jobs: Vec<JoinHandle<Event>>,
    pub checking: bool,
    pub updating: bool,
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
        }
    }
}
pub(super) enum Event {
    /// A2S_INFO for one server, returned as soon as it lands; its origin
    /// probe runs beside it and reports through `Origin`.
    Server(u64, String, Option<Info>, Option<JoinHandle<Event>>),
    /// Tiny origin discovered on its own slower A2S_RULES round trip, after
    /// the row already filled in from A2S_INFO.
    Origin(u64, String, Option<ark_contracts::stream_origin::StreamOriginAdvertisement>),
    /// Thumbnail paths fetched in the background for the visible rows,
    /// plus every id that was requested (so failures also clear pending).
    Thumbnails(Vec<u64>, Vec<(u64, std::path::PathBuf)>),
    /// One mod's missing detail fields, fetched in the background.
    Enriched(Mod),
    UpdateAvailable(Result<Option<crate::releases::ReleaseCandidate>, String>, bool),
    /// `Ok(tag)` of an installed exe (relaunch) or payload-only release (`payload` = message).
    AppUpdated(Result<String, String>, Option<String>),
    Mods(u64, ModPageKey, Result<(Vec<Mod>, Option<u64>), String>),
    Prepared(Option<Server>, Result<(String, Option<String>), String>),
    TinyInstalled(Result<String, String>),
}
use super::scroll::{mods_more, visible_range, ModPageKey};
/// No timer polling. Updates are checked at launch, on the user's click, and
/// when the window comes back to the front at most this often. GitHub's
/// anonymous API allows 60 requests/hour per IP, so this also stays well clear.
// Switching back to the window re-checks (cached ETag / tiny version.json), at most once a minute.
const UPDATE_RECHECK_ON_FOCUS: std::time::Duration = std::time::Duration::from_secs(60);

impl AppState {
    pub(super) fn load_browser(&mut self) {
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
                self.push_job(move || {
                    // INFO and RULES run beside each other, not one after
                    // the other: the row draws on INFO alone.
                    let origin_server = server.clone();
                    let key2 = key.clone();
                    let origin_job = std::thread::spawn(move || {
                        let origin = crate::server_info::query_stream_origin(&origin_server);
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
                        Event::Origin(generation, key2, origin)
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
                self.push_job(move || {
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
                self.push_job(move || {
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
        if self.lib.tab == 2 && self.lib.detail.is_none() {
            let indices = self.lib.filtered_mods();
            let (start, end) = visible_range(self.lib.scroll_px, indices.len());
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
                self.push_job(move || {
                    Event::Thumbnails(requested, crate::workshop::fetch_thumbnails(&missing))
                });
            }
        }
        let detail = self.lib.detail.and_then(|i| self.lib.mods.get(i).cloned());
        let targets: Vec<Mod> = if self.lib.local_only {
            let indices = self.lib.filtered_mods();
            let (start, end) = visible_range(self.lib.scroll_px, indices.len());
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
                self.push_job(move || Event::Enriched(crate::workshop::enrich_one(&item)));
            }
        }
    }
    pub(super) fn check_updates(&mut self, user_initiated: bool) {
        self.last_update_check = std::time::Instant::now();
        if !self.lib.checking && !self.lib.updating {
            self.lib.checking = true;
            let floor = crate::payload_release::installed_floor(&self.status, self.payload_dir_override.as_deref());
            self.push_job(move || {
                Event::UpdateAvailable(crate::releases::check_available(floor), user_initiated)
            });
        }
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
            self.push_job(move || match crate::payload_release::install(&candidate, &targets) {
                Ok(msg) => Event::AppUpdated(Ok(candidate.tag.clone()), Some(msg)),
                Err(e) => Event::AppUpdated(Err(e), None),
            });
            return;
        }
        self.push_job(move || Event::AppUpdated(crate::releases::install_update(&candidate), None));
    }
    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for i in (0..self.lib.jobs.len()).rev() {
            if !self.lib.jobs[i].is_finished() {
                continue;
            }
            changed = true;
            match self.lib.jobs.swap_remove(i).join() {
                Ok(Event::Server(g, k, v, origin_job)) => {
                    if let Some(job) = origin_job {
                        self.lib.jobs.push(job);
                    }
                    if g == self.lib.generation {
                        self.lib.pending = self.lib.pending.saturating_sub(1);
                        if let Some(v) = v {
                            self.lib.info.insert(k, v);
                        }
                    }
                }
                Ok(Event::Origin(g, k, origin)) if g == self.lib.generation => {
                    if let Some(v) = self.lib.info.get_mut(&k) {
                        v.origin = origin;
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
                Ok(Event::Mods(g, key, result)) if g == self.lib.generation => {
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
                                // Append-only: scroll position is untouched.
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
                    // A debounced search queued behind this request now runs
                    // (newest query wins); stale replies were dropped above
                    // by the generation check.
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
                            self.available_update = Some(cand.clone());
                            let blocked = self.blocked_update_tag.as_deref() == Some(cand.tag.as_str());
                            if blocked && !user_initiated {
                                // Installing it again would restart into the same version: loop.
                            } else {
                                if self.prompt.is_none()
                                    && (self.prompted_update_tag.as_deref() != Some(cand.tag.as_str())
                                        || user_initiated)
                                {
                                    self.prompted_update_tag = Some(cand.tag.clone());
                                    self.pending_update_prompt = Some(cand.clone());
                                }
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
                    self.busy_message = None;
                    match res {
                        Ok(_) if payload_msg.is_some() => {
                            self.available_update = None;
                            // ARK closed: reinstall every patched copy from the new payload now
                            // (receipts stay exact). ARK open: the live drop already went in.
                            self.sync_installed_payload();
                            self.notice = payload_msg;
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
                Ok(Event::TinyInstalled(result)) => self.tiny_install_finished(result),
                Ok(Event::Prepared(server, result)) => {
                    self.busy_message = None;
                    self.refresh();
                    let mut password = self.password.clone();
                    let mut mods_note: Option<String> = None;
                    let launched = result.and_then(|(url, note)| {
                        mods_note = note;
                        self.remember_tiny_folder();
                        self.launch(server.as_ref(), &password, Some(&url))
                    });
                    super::passwords::wipe(&mut password);
                    match launched {
                        Ok(l) => {
                            self.launched_with(server.as_ref(), l);
                            if let Some(note) = mods_note {
                                self.notice = Some(note);
                            }
                        }
                        Err(e) => {
                            // Keep the prompt and password so the user can retry.
                            if self.prompt.is_none() {
                                self.prompt = server;
                            }
                            self.error_message = Some(e);
                        }
                    }
                }
                Err(_) => {
                    self.lib.loading = false;
                    self.lib.loading_more = false;
                    self.busy_message = None;
                    self.error_message = Some("Background task failed.".into())
                }
                _ => {}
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
        self.prepare_launch(None);
    }
    /// Launch the installed, runnable Tiny folder (Home Start, or Join `server`) with the
    /// origin recorded at install: Steam (`steam://depot/...`) or an older https host.
    pub(super) fn prepare_launch(&mut self, server: Option<Server>) {
        let Some(root) = self.status.stream_dir.clone().filter(|_| self.status.stream_dir_valid) else {
            self.error_message = Some("Tiny installation unavailable.".into());
            return;
        };
        let game = self.game;
        let cfg = self.current_config();
        let copies: Vec<PathBuf> = self
            .status
            .game_dir
            .as_ref()
            .filter(|_| self.status.game_dir_valid)
            .map(|d| d.join("ShooterGame/Content/Mods"))
            .filter(|m| m.is_dir())
            .into_iter()
            .collect();
        self.busy_message = Some(if server.is_some() { "Joining with Tiny…" } else { "Opening Tiny…" }.into());
        self.push_job(move || {
            // Before launch: the server's required mods (its MOD<n>_s rules) land in
            // Tiny at the advertised versions; anything missing comes from the mod
            // cache or one anonymous SteamCMD batch. The list is remembered per
            // server, so a repeat join starts at once and downloads 0 mod bytes.
            // A mod failure is reported after launch instead of blocking Join.
            let server_mods = server.as_ref().map(crate::server_info::query_server_advertised_cached).unwrap_or_default();
            let mods_note = crate::gui::play::ensure_tiny_mods(&cfg, &root, &copies, &server_mods);
            let result = crate::manifest::StreamInstallReceipt::load(game, &root).and_then(|r| {
                let url = r.ok_or("Tiny installation unavailable.")?.stream_origin_url;
                if !url.starts_with("https://") && crate::patcher::parse_steam_origin(&url).is_none() {
                    return Err("Run Tiny Install again to update it.".into());
                }
                Ok(url)
            });
            Event::Prepared(server, result.map(|url| (url, mods_note)))
        });
    }
    /// Home Tiny-row button when Tiny is not installed yet: open the Tiny Install walkthrough.
    /// (A ready row reads "Installed" and its click is routed to Uninstall in events.rs.)
    /// Installing never auto-launches; the walkthrough ends on a Launch button.
    pub(super) fn tiny_home_action(&mut self) {
        self.refresh();
        if !self.tiny_ready() {
            self.begin_tiny_walkthrough(None);
        }
    }
}
