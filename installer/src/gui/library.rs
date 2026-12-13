use super::*;
use crate::{server_info::Info, workshop::Mod};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};
pub(super) struct Library {
    pub tab: u8,
    pub header: Vec<u8>,
    pub header_size: (i32, u32),
    pub page: usize,
    pub detail: Option<usize>,
    pub search: String,
    pub typing: bool,
    pub local_only: bool,
    pub server_sort: u8,
    pub tiny_only: bool,
    pub loading: bool,
    pub more: bool,
    pub pending: usize,
    pub generation: u64,
    pub options: ark_contracts::client_options::Options,
    pub mods: Vec<Mod>,
    pub info: HashMap<String, Info>,
    /// Servers whose live info was asked for and answered (or failed), so
    /// a tab round-trip does not re-query ones that already filled in.
    pub queried: std::collections::HashSet<String>,
    /// Workshop pages kept for the session, keyed by (local_only, search,
    /// page), so switching tabs or paging back shows rows at once.
    pub mod_cache: HashMap<(bool, String, usize), (Vec<Mod>, bool)>,
    /// Mod ids whose background enrichment is already running, so repeated
    /// paints and tab switches do not queue duplicate detail fetches.
    pub enriching: std::collections::HashSet<u64>,
    pub selected_server: Option<String>,
    pub jobs: Vec<JoinHandle<Event>>,
    pub enabled: Arc<AtomicBool>,
    pub checking: bool,
    pub updating: bool,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            tab: 0,
            header: Vec::new(),
            header_size: (0, 0),
            page: 0,
            detail: None,
            search: String::new(),
            typing: false,
            local_only: false,
            server_sort: 0,
            tiny_only: false,
            loading: false,
            more: false,
            pending: 0,
            generation: 0,
            options: Default::default(),
            mods: Vec::new(),
            info: HashMap::new(),
            queried: std::collections::HashSet::new(),
            mod_cache: HashMap::new(),
            enriching: std::collections::HashSet::new(),
            selected_server: None,
            jobs: Vec::new(),
            enabled: Arc::new(AtomicBool::new(false)),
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
    /// Thumbnail paths fetched in the background for the visible rows.
    Thumbnails(Vec<(u64, std::path::PathBuf)>),
    /// One mod's missing detail fields, fetched in the background.
    Enriched(Mod),
    UpdateAvailable(Result<Option<crate::releases::ReleaseCandidate>, String>, bool),
    AppUpdated(Result<String, String>),
    Mods(u64, ModPageKey, Result<(Vec<Mod>, bool), String>),
    Prepared(Option<Server>, Result<String, String>),
    TinyInstalled(Result<String, String>),
}
/// (local_only, search text, page) identifying one Workshop page.
type ModPageKey = (bool, String, usize);
fn prepare_source(
    origin: Option<ark_contracts::stream_origin::StreamOriginAdvertisement>,
    ready: bool,
    verify: impl FnOnce(&str, &str) -> Result<(), String>,
    install: impl FnOnce(&str) -> Result<(), String>,
) -> Result<String, String> {
    let origin = origin.ok_or("This server doesn't offer Tiny Install.")?;
    if !origin.url.starts_with("https://") {
        return Err("This server has no secure Tiny source.".into());
    }
    verify(&origin.url, &origin.fingerprint_hex())?;
    if !ready {
        install(&origin.url)?;
    }
    Ok(origin.url)
}

/// Home Tiny install without a chosen server: walk advertised origins lazily
/// (cluster first, then recent servers) and let the first one that passes the
/// same `prepare_source` verification as Join win. An origin that fails
/// verification never installs and never blocks the next candidate; once an
/// origin verifies, an install failure is reported instead of retrying the
/// next server.
fn install_from_first_valid(
    origins: impl Iterator<Item = Option<ark_contracts::stream_origin::StreamOriginAdvertisement>>,
    ready: bool,
    mut verify: impl FnMut(&str, &str) -> Result<(), String>,
    mut install: impl FnMut(&str) -> Result<(), String>,
) -> Result<String, String> {
    let mut advertised = false;
    for origin in origins {
        let Some(origin) = origin else { continue };
        advertised = true;
        let mut verified = false;
        let mut verify_once = |url: &str, fp: &str| {
            let result = verify(url, fp);
            verified = result.is_ok();
            result
        };
        match prepare_source(Some(origin), ready, &mut verify_once, &mut install) {
            Ok(url) => return Ok(url),
            Err(e) if verified => return Err(e),
            Err(_) => continue,
        }
    }
    Err(if advertised {
        "No usable Tiny source was found. Try again.".into()
    } else {
        "No server offers Tiny downloads yet.".into()
    })
}

fn check_origin(url: &str, expected: &str) -> Result<(), String> {
    let uri = url.parse::<ureq::http::Uri>().map_err(|_| "Invalid Tiny server.")?;
    if !url.starts_with("https://") || uri.host().is_none() || uri.query().is_some() || url.contains(['@', '#', '\\']) {
        return Err("This server has no secure Tiny source.".into());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .max_redirects(0)
        .timeout_global(Some(std::time::Duration::from_secs(6)))
        .build()
        .into();
    let bytes = agent
        .get(format!("{url}/healthz"))
        .call()
        .map_err(|_| "Tiny is unavailable on this server.")?
        .body_mut()
        .with_config()
        .limit(65536)
        .read_to_vec()
        .map_err(|_| "Invalid health response.")?;
    let j: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid streaming server.")?;
    let n = j["files"].as_u64().unwrap_or_default();
    if j["ok"] != true || n == 0 || j["catalog_fingerprint"].as_str().is_none_or(|s| s.len() != 16) {
        return Err("Server has no usable catalog.".into());
    }
    if Some(expected) != j["catalog_fingerprint"].as_str() {
        return Err("Server catalog changed. Refresh the server list.".into());
    }
    // Verify the actual catalog, not just an HTTP health endpoint.
    use sha2::{Digest, Sha256};
    let digest = j["catalog_sha256"].as_str().ok_or("Missing catalog checksum.")?;
    let catalog = agent
        .get(format!("{url}/catalog.bin.zst"))
        .call()
        .map_err(|_| "Catalog download unavailable.")?
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()
        .map_err(|_| "Incomplete or oversized catalog.")?;
    if catalog.is_empty() || format!("{:x}", Sha256::digest(&catalog)) != digest {
        return Err("Catalog checksum mismatch. Try another host.".into());
    }
    Ok(())
}
/// No timer polling. Updates are checked at launch, on the user's click, and
/// when the window comes back to the front at most this often. GitHub's
/// anonymous API allows 60 requests/hour per IP, so this also stays well clear.
const UPDATE_RECHECK_ON_FOCUS: std::time::Duration = std::time::Duration::from_secs(15 * 60);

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
                self.lib.jobs.push(std::thread::spawn(move || {
                    // INFO and RULES run beside each other, not one after
                    // the other: the row draws on INFO alone.
                    let origin_server = server.clone();
                    let key2 = key.clone();
                    let origin_job = std::thread::spawn(move || {
                        Event::Origin(
                            generation,
                            key2,
                            crate::server_info::query_stream_origin(&origin_server),
                        )
                    });
                    Event::Server(
                        generation,
                        key,
                        crate::server_info::query_info(&server),
                        Some(origin_job),
                    )
                }));
            }
        } else if self.lib.tab == 2 {
            let key = (
                self.lib.local_only,
                self.lib.search.trim().to_owned(),
                self.lib.page,
            );
            if let Some((mods, more)) = self.lib.mod_cache.get(&key).cloned() {
                // Seen this session: show it at once, no refetch on tab
                // switches or paging back and forth.
                self.lib.mods = mods;
                self.lib.more = more;
                self.lib.loading = false;
                self.queue_mod_extras();
                return;
            }
            let game = self.status.game_dir.clone();
            let steam = self.status.steam_root.clone();
            let page = self.lib.page;
            let local_only = self.lib.local_only;
            let query = key.1.clone();
            self.lib.mods.clear();
            self.lib.loading = true;
            self.lib.more = false;
            self.lib.jobs.push(std::thread::spawn(move || {
                let mut local = crate::workshop::inventory(game.as_deref(), steam.as_deref());
                let cache = key.clone();
                let result = if local_only {
                    // Rows first, with cached thumbnails only. Detail
                    // fields fill in afterwards through Event::Enriched;
                    // before, five serial detail pages (measured ~0.4-6 s)
                    // were fetched before any row could be drawn.
                    let q = query.to_lowercase();
                    local.retain(|m| m.name.to_lowercase().contains(&q) || m.id.to_string().contains(&q));
                    local.sort_by(|a, b| {
                        b.subscribers.cmp(&a.subscribers)
                            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    });
                    let more = local.len() > (page + 1) * 5;
                    let mut visible: Vec<_> = local.into_iter().skip(page * 5).take(5).collect();
                    for item in &mut visible {
                        if item.preview.is_none() {
                            item.preview = crate::workshop::cached_preview_path(item.id);
                        }
                    }
                    Ok((visible, more))
                } else {
                    crate::workshop::browse(local, &query, page as u32 + 1)
                };
                match &result {
                    Ok((mods, more)) => Event::Mods(generation, cache, Ok((mods.clone(), *more))),
                    Err(e) => Event::Mods(generation, cache, Err(e.clone())),
                }
            }));
        }
    }

    /// Queue background thumbnail downloads and missing-detail enrichment
    /// for the visible mod rows. Runs once per row per session; results
    /// merge into the rows by id when they arrive.
    pub(super) fn queue_mod_extras(&mut self) {
        let missing: Vec<Mod> = self
            .lib
            .mods
            .iter()
            .filter(|m| m.preview.is_none() && m.preview_url.is_some())
            .cloned()
            .collect();
        if !missing.is_empty() {
            self.lib.jobs.push(std::thread::spawn(move || {
                Event::Thumbnails(crate::workshop::fetch_thumbnails(&missing))
            }));
        }
        let detail = self.lib.detail.and_then(|i| self.lib.mods.get(i).cloned());
        let targets: Vec<Mod> = if self.lib.local_only {
            let mut v: Vec<Mod> = self
                .lib
                .mods
                .iter()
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
                self.lib.jobs.push(std::thread::spawn(move || {
                    Event::Enriched(crate::workshop::enrich_one(&item))
                }));
            }
        }
    }
    pub(super) fn check_updates(&mut self, user_initiated: bool) {
        self.lib.enabled.store(self.prefs.auto_update, Ordering::Release);
        self.last_update_check = std::time::Instant::now();
        if !self.lib.checking && !self.lib.updating {
            self.lib.checking = true;
            self.lib.jobs.push(std::thread::spawn(move || {
                Event::UpdateAvailable(crate::releases::check_available(), user_initiated)
            }));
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
        self.lib
            .jobs
            .push(std::thread::spawn(move || Event::AppUpdated(crate::releases::install_update(&candidate))));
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
                Ok(Event::Thumbnails(paths)) => {
                    for (id, path) in paths {
                        for m in &mut self.lib.mods {
                            if m.id == id && m.preview.is_none() {
                                m.preview = Some(path.clone());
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
                    if let Some((mods, _)) = self.lib.mod_cache.get_mut(&self.mod_page_key()) {
                        for m in mods.iter_mut() {
                            if m.id == fresh.id {
                                *m = fresh.clone();
                            }
                        }
                    }
                }
                Ok(Event::Mods(g, key, result)) if g == self.lib.generation => {
                    self.lib.loading = false;
                    match result {
                        Ok((mods, more)) => {
                            self.lib.mod_cache.insert(key, (mods.clone(), more));
                            self.lib.mods = mods;
                            self.lib.more = more;
                            self.queue_mod_extras();
                        }
                        Err(e) => self.error_message = Some(e),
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
                            } else if self.prefs.auto_update && self.busy_message.is_none() && !blocked {
                                self.start_app_update(cand);
                            } else {
                                if self.prompt.is_none()
                                    && (self.prompted_update_tag.as_deref() != Some(cand.tag.as_str())
                                        || user_initiated)
                                {
                                    self.prompted_update_tag = Some(cand.tag.clone());
                                    self.pending_update_prompt = Some(cand.clone());
                                }
                                self.notice = Some(format!("OpenARK {} is available.", cand.tag));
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
                Ok(Event::AppUpdated(res)) => {
                    self.lib.updating = false;
                    self.busy_message = None;
                    match res {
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
                Ok(Event::TinyInstalled(result)) => {
                    self.busy_message = None;
                    self.refresh();
                    match result {
                        Ok(_) => {
                            self.error_message = None;
                            self.remember_tiny_folder();
                            self.notice = Some("Tiny installed.".into());
                        }
                        Err(e) => self.error_message = Some(e),
                    }
                }
                Ok(Event::Prepared(server, result)) => {
                    self.busy_message = None;
                    self.refresh();
                    let password = self.password.clone();
                    match result.and_then(|url| {
                        self.remember_tiny_folder();
                        self.launch(server.as_ref(), &password, Some(&url))
                    }) {
                        Ok(m) => {
                            self.close_prompt();
                            self.notice = Some(m);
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
                    self.busy_message = None;
                    self.error_message = Some("Background task failed.".into())
                }
                _ => {}
            }
        }
        changed
    }
    fn mod_page_key(&self) -> ModPageKey {
        (
            self.lib.local_only,
            self.lib.search.trim().to_owned(),
            self.lib.page,
        )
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
        // Keep the Workshop search and page for this session: switching
        // away and back must show the same rows at once, not a blank
        // "Loading Workshop…" restart. Servers keep their filled-in info
        // the same way (load_browser skips already-queried servers).
        let keep = tab == 2 && self.lib.tab == 2;
        self.lib.tab = tab;
        if !keep {
            self.lib.page = 0;
        }
        self.close_prompt();
        self.lib.options = ark_contracts::client_options::Options::load();
        if !keep {
            self.lib.search.clear();
        }
        self.load_browser();
    }
    pub(super) fn prepare_menu(&mut self) {
        let Some(root) = self.status.stream_dir.clone().filter(|_| self.status.stream_dir_valid) else {
            self.error_message = Some("Tiny installation unavailable.".into());
            return;
        };
        let game = self.game;
        self.busy_message = Some("Opening Tiny…".into());
        self.lib.jobs.push(std::thread::spawn(move || {
            let result = crate::manifest::StreamInstallReceipt::load(game, &root).and_then(|r| {
                let url = r.ok_or("Tiny installation unavailable.")?.stream_origin_url;
                if !url.starts_with("https://") {
                    return Err("Choose a server with Tiny support.".into());
                }
                Ok(url)
            });
            Event::Prepared(None, result)
        }));
    }
    /// Home Tiny-row button: start the installed Tiny folder when runnable,
    /// otherwise install from the first server-advertised origin that passes
    /// the same verification as Join. Installing never auto-launches; the
    /// button becomes Start when the install is runnable.
    pub(super) fn tiny_home_action(&mut self) {
        self.refresh();
        if self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready) {
            self.prefs.tiny_install = true;
            self.save_preferences();
            self.prepare_menu();
        } else {
            self.prepare_home_tiny_install();
        }
    }
    pub(super) fn prepare_home_tiny_install(&mut self) {
        if !self.status.stream_dir_valid {
            self.error_message = Some("Can't create a separate Tiny folder. Check your Steam library.".into());
            return;
        }
        self.prefs.tiny_install = true;
        self.save_preferences();
        self.error_message = None;
        self.notice = None;
        let mut cfg = self.current_config();
        cfg.stream_dir_override = self.status.stream_dir.clone();
        let game = self.game;
        let ready = self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready);
        let download = !ready && !self.status.game_dir_valid;
        // Known cluster first, then recent servers, deduped by endpoint.
        let mut candidates: Vec<Server> = Vec::new();
        for server in launcher::cluster().into_iter().chain(self.choices()) {
            if !candidates.iter().any(|s| s.key() == server.key()) {
                candidates.push(server);
            }
            if candidates.len() >= 12 {
                break;
            }
        }
        self.busy_message = Some(
            if download {
                "Preparing Tiny. Scan the Steam QR code when prompted."
            } else {
                "Preparing Tiny…"
            }
            .into(),
        );
        self.lib.jobs.push(std::thread::spawn(move || {
            let result = (|| {
                if crate::steam::process_running("ShooterGame.exe") {
                    return Err("Close ARK before installing Tiny.".into());
                }
                let origins = candidates
                    .into_iter()
                    .map(|server| crate::server_info::query(&server).and_then(|info| info.origin));
                install_from_first_valid(origins, ready, check_origin, |url| {
                    cfg.stream_origin_url = Some(url.to_owned());
                    let _temp = if download {
                        let dir = tempfile::tempdir().map_err(|_| "Cannot create Steam staging folder.")?;
                        let root = dir.path().join("ARK");
                        super::depot::download(&root)?;
                        cfg.game_dir_override = Some(root);
                        Some(dir)
                    } else {
                        None
                    };
                    let report = install_modules(&cfg, game, &[PatchModule::Stream])?;
                    if !report.stream_readiness.is_some_and(|r| r.runnable_ready) {
                        return Err("Tiny installation incomplete.".into());
                    }
                    Ok(())
                })
            })();
            Event::TinyInstalled(result)
        }));
    }
    pub(super) fn prepare_join(&mut self, server: Server) {
        let mut cfg = self.current_config();
        let game = self.game;
        cfg.stream_dir_override = self.status.stream_dir.clone();
        if !self.status.stream_dir_valid {
            self.error_message = Some("Can't create a separate Tiny folder. Check your Steam library.".into());
            return;
        }
        let ready = self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready);
        let download = !ready && !self.status.game_dir_valid;
        self.busy_message = Some(
            if download {
                "Preparing Tiny. Scan the Steam QR code when prompted."
            } else {
                "Preparing Tiny…"
            }
            .into(),
        );
        self.lib.jobs.push(std::thread::spawn(move || {
            let result = (|| {
                if crate::steam::process_running("ShooterGame.exe") {
                    return Err("Close ARK before joining.".into());
                }
                let info = crate::server_info::query(&server).ok_or("Server unreachable. Try again.")?;
                prepare_source(info.origin, ready, check_origin, |url| {
                    cfg.stream_origin_url = Some(url.to_owned());
                    let _temp = if download {
                        let dir = tempfile::tempdir().map_err(|_| "Cannot create Steam staging folder.")?;
                        let root = dir.path().join("ARK");
                        super::depot::download(&root)?;
                        cfg.game_dir_override = Some(root);
                        Some(dir)
                    } else {
                        None
                    };
                    let report = install_modules(&cfg, game, &[PatchModule::Stream])?;
                    if !report.stream_readiness.is_some_and(|r| r.runnable_ready) {
                        return Err("Tiny installation incomplete.".into());
                    }
                    Ok(())
                })
            })();
            Event::Prepared(Some(server), result)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::stream_origin::StreamOriginAdvertisement;

    fn advertised() -> Option<StreamOriginAdvertisement> {
        StreamOriginAdvertisement::new("https://assets.example.test", 42, &["zstd"], true)
    }

    #[test]
    fn tiny_first_join_installs_once_and_rejoins_use_the_selected_server() {
        let mut installs = 0;
        for ready in [false, true] {
            let url = prepare_source(
                advertised(),
                ready,
                |url, fp| {
                    assert_eq!(url, "https://assets.example.test");
                    assert_eq!(fp, "000000000000002a");
                    Ok(())
                },
                |url| {
                    assert_eq!(url, "https://assets.example.test");
                    installs += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(url, "https://assets.example.test");
        }
        assert_eq!(installs, 1);
    }

    #[test]
    fn unavailable_tiny_never_installs_or_falls_back_to_a_previous_host() {
        for ready in [false, true] {
            assert!(prepare_source(None, ready, |_, _| panic!(), |_| panic!()).is_err());
            assert!(prepare_source(advertised(), ready, |_, _| Err("wrong catalog".into()), |_| panic!()).is_err());
        }
        let insecure = StreamOriginAdvertisement::new("http://example.test", 42, &["zstd"], true);
        assert!(prepare_source(insecure, false, |_, _| panic!(), |_| panic!()).is_err());
        assert!(prepare_source(advertised(), false, |_, _| Ok(()), |_| Err("disk full".into())).is_err());
    }

    #[test]
    fn home_install_uses_first_verified_origin() {
        let second = StreamOriginAdvertisement::new("https://second.example.test", 43, &["zstd"], true);
        let mut installs = Vec::new();
        let url = install_from_first_valid(
            [None, advertised(), second].into_iter(),
            false,
            |url, _| {
                if url.contains("assets") {
                    Err("bad catalog".into())
                } else {
                    Ok(())
                }
            },
            |url| {
                installs.push(url.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(url, "https://second.example.test");
        assert_eq!(installs, ["https://second.example.test"]);
    }

    #[test]
    fn home_install_without_origin_reports_plain_message_and_never_installs() {
        let err = install_from_first_valid([None, None].into_iter(), false, |_, _| panic!(), |_| panic!()).unwrap_err();
        assert_eq!(err, "No server offers Tiny downloads yet.");
        // An insecure advertised origin also never installs or falls back unverified.
        let insecure = StreamOriginAdvertisement::new("http://example.test", 7, &["zstd"], true);
        let err = install_from_first_valid([insecure].into_iter(), false, |_, _| panic!(), |_| panic!()).unwrap_err();
        assert_eq!(err, "No usable Tiny source was found. Try again.");
    }

    #[test]
    fn home_install_does_not_retry_after_verified_install_failure() {
        let second = StreamOriginAdvertisement::new("https://second.example.test", 43, &["zstd"], true);
        let mut installs = Vec::new();
        let err = install_from_first_valid(
            [advertised(), second].into_iter(),
            false,
            |_, _| Ok(()),
            |url| {
                installs.push(url.to_owned());
                Err("disk full".into())
            },
        )
        .unwrap_err();
        assert_eq!(err, "disk full");
        assert_eq!(installs, ["https://assets.example.test"]);
    }

    #[test]
    fn home_install_when_ready_verifies_without_installing() {
        let url = install_from_first_valid([advertised()].into_iter(), true, |_, _| Ok(()), |_| panic!()).unwrap();
        assert_eq!(url, "https://assets.example.test");
    }
}
