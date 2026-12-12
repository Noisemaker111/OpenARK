use super::*;
use crate::{manifest::StreamInstallReceipt, server_info::Info, workshop::Mod};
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
    pub options: ark_contracts::client_options::Options,
    pub mods: Vec<Mod>,
    pub info: HashMap<String, Info>,
    pub receipt: Option<StreamInstallReceipt>,
    pub cache: u32,
    pub editing: bool,
    pub verified: Option<String>,
    pub fingerprint: Option<String>,
    pub probing: bool,
    pub jobs: Vec<JoinHandle<Event>>,
    pub enabled: Arc<AtomicBool>,
    pub checking: bool,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            tab: 0,
            header: Vec::new(),
            header_size: (0, 0),
            page: 0,
            options: Default::default(),
            mods: Vec::new(),
            info: HashMap::new(),
            receipt: None,
            // New Tiny installs default to DEFAULT_STREAM_CACHE_MB; an
            // existing receipt replaces this in `restore_stream` (retained).
            cache: DEFAULT_STREAM_CACHE_MB,
            editing: false,
            verified: None,
            fingerprint: None,
            probing: false,
            jobs: Vec::new(),
            enabled: Arc::new(AtomicBool::new(false)),
            checking: false,
        }
    }
}
pub(super) enum Event {
    Server(String, Option<Info>),
    Origin(String, Result<String, String>),
    Update(Result<String, String>),
    Mods(Vec<Mod>),
    Installed(Result<String, String>),
}
fn check_origin(url: &str, expected: Option<&str>) -> Result<String, String> {
    let uri = url
        .parse::<ureq::http::Uri>()
        .map_err(|_| "Enter an HTTPS server URL.")?;
    if !(url.starts_with("https://") || (url.starts_with("http://") && uri.host() == Some("127.0.0.1")))
        || uri.host().is_none()
        || uri.query().is_some()
        || url.contains(['@', '#', '\\'])
    {
        return Err("Use HTTPS or a local 127.0.0.1 server.".into());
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
        .map_err(|_| "Streaming server unreachable. Check the address.")?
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
    if expected.is_some_and(|fp| Some(fp) != j["catalog_fingerprint"].as_str()) {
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
    Ok(format!("Server online   /   {n} files available"))
}
impl AppState {
    pub(super) fn tiny_ready(&self) -> bool {
        self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready)
            && self
                .lib
                .receipt
                .as_ref()
                .is_some_and(|r| self.lib.verified.as_ref() == Some(&r.stream_origin_url))
    }
    pub(super) fn live_stats(&mut self) {
        for s in self.choices().into_iter().take(if self.lib.tab == 1 {
            24
        } else {
            self.recent.len().min(1)
        }) {
            self.lib.jobs.push(std::thread::spawn(move || {
                Event::Server(s.key(), crate::server_info::query(&s))
            }))
        }
    }
    pub(super) fn restore_stream(&mut self) {
        // Retain the receipt's choice when Tiny is installed; only a fresh
        // (no-receipt) folder gets the new default. No migration.
        self.lib.cache = crate::game::resolve_stream_cache_mb(
            None,
            self.lib.receipt.as_ref().map(|r| r.stream_cache_mb),
        );
        if let Some(r) = &self.lib.receipt {
            self.stream_origin_url = Some(r.stream_origin_url.clone());
        }
    }
    pub(super) fn update_check(&mut self) {
        self.lib.enabled.store(self.prefs.auto_update, Ordering::Release);
        if self.prefs.auto_update && !self.lib.checking {
            self.lib.checking = true;
            let flag = self.lib.enabled.clone();
            self.lib
                .jobs
                .push(std::thread::spawn(move || Event::Update(crate::releases::check(&flag))));
        }
    }
    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for i in (0..self.lib.jobs.len()).rev() {
            if !self.lib.jobs[i].is_finished() {
                continue;
            }
            changed = true;
            match self.lib.jobs.swap_remove(i).join() {
                Ok(Event::Server(k, Some(v))) => {
                    self.lib.info.insert(k, v);
                }
                Ok(Event::Mods(v)) => self.lib.mods = v,
                Ok(Event::Origin(url, r)) => {
                    self.lib.probing = false;
                    if Some(&url) != self.stream_origin_url.as_ref() {
                        continue;
                    }
                    match r {
                        Ok(msg) => {
                            self.lib.verified = Some(url);
                            self.notice = Some(msg)
                        }
                        Err(e) => self.error_message = Some(e),
                    }
                }
                Ok(Event::Update(r)) => {
                    self.lib.checking = false;
                    if self.prefs.auto_update {
                        self.notice = Some(r.unwrap_or_else(|e| e))
                    }
                }
                Ok(Event::Installed(result)) => {
                    self.busy_message = None;
                    self.refresh();
                    self.restore_stream();
                    if self.status.stream_installed {
                        self.remember_tiny_folder();
                    }
                    match result {
                        Ok(m) => self.notice = Some(m),
                        Err(e) => self.error_message = Some(e),
                    }
                }
                Err(_) => {
                    self.busy_message = None;
                    self.error_message = Some("Background task failed.".into())
                }
                _ => {}
            }
        }
        changed
    }
    pub(super) fn select_tab(&mut self, tab: u8) {
        self.lib.tab = tab;
        self.lib.page = 0;
        self.prompt = None;
        self.password.clear();
        self.lib.editing = false;
        self.lib.options = ark_contracts::client_options::Options::load();
        if tab == 1 && self.lib.jobs.len() < 3 {
            self.lib.info.clear();
            self.live_stats();
        }
        if tab == 2 && self.lib.jobs.len() < 28 {
            let a = self.status.game_dir.clone();
            let b = self.status.steam_root.clone();
            self.lib.jobs.push(std::thread::spawn(move || {
                Event::Mods(crate::workshop::inventory(a.as_deref(), b.as_deref()))
            }));
        }
    }
    pub(super) fn test_origin(&mut self) {
        if self.lib.probing {
            return;
        }
        self.lib.probing = true;
        let fp = self.lib.fingerprint.clone();
        self.lib.editing = false;
        self.lib.verified = None;
        let url = self
            .stream_origin_url
            .clone()
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        self.stream_origin_url = Some(url.clone());
        self.notice = Some("Checking catalog…".into());
        self.lib.jobs.push(std::thread::spawn(move || {
            let result = check_origin(&url, fp.as_deref());
            Event::Origin(url, result)
        }));
    }
    pub(super) fn install_tiny(&mut self) {
        let mut cfg = self.current_config();
        let game = self.game;
        cfg.stream_dir_override = self.status.stream_dir.clone();
        if cfg.stream_dir_override.is_none() {
            self.error_message = Some("Choose a separate folder.".into());
            return;
        }
        if self.lib.verified.is_none() || self.lib.verified != cfg.stream_origin_url {
            return;
        }
        let download = !self.status.game_dir_valid;
        self.busy_message = Some(
            if download {
                "Getting DepotDownloader. Scan the Steam QR code when it appears."
            } else {
                "Copying startup files to your Tiny folder…"
            }
            .into(),
        );
        self.lib.jobs.push(std::thread::spawn(move || {
            Event::Installed((|| {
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
                Ok(if report.stream_readiness.is_some_and(|r| r.runnable_ready) {
                    "Tiny installed. Choose Launch Tiny or join from Servers."
                } else {
                    "Installation incomplete."
                }
                .into())
            })())
        }));
    }
}
