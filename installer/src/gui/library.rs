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
#[derive(Default)]
pub(super) struct Library {
    pub tab: u8,
    pub page: usize,
    pub options: ark_contracts::client_options::Options,
    pub mods: Vec<Mod>,
    pub info: HashMap<String, Info>,
    pub receipt: Option<StreamInstallReceipt>,
    pub cache: u32,
    pub editing: bool,
    pub verified: Option<String>,
    pub jobs: Vec<JoinHandle<Event>>,
    pub enabled: Arc<AtomicBool>,
    pub checking: bool,
}
pub(super) enum Event {
    Server(String, Option<Info>),
    Origin(String, Result<String, String>),
    Update(Result<String, String>),
    Mods(Vec<Mod>),
    Installed(Result<String, String>),
}
fn check_origin(url: &str) -> Result<String, String> {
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
    Ok(format!("Server online   /   {n} files available"))
}
impl AppState {
    pub(super) fn restore_stream(&mut self) {
        self.lib.cache = 128;
        if let Some(r) = &self.lib.receipt {
            self.lib.cache = r.stream_cache_mb;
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
                Ok(Event::Origin(url, r)) if Some(&url) == self.stream_origin_url.as_ref() => match r {
                    Ok(msg) => {
                        self.lib.verified = Some(url);
                        self.notice = Some(msg)
                    }
                    Err(e) => self.error_message = Some(e),
                },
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
            for s in self.choices().into_iter().take(24) {
                self.lib.jobs.push(std::thread::spawn(move || {
                    Event::Server(s.key(), crate::server_info::query(&s))
                }))
            }
        }
        if tab == 2 && self.lib.jobs.len() < 4 {
            let a = self.status.game_dir.clone();
            let b = self.status.steam_root.clone();
            self.lib.jobs.push(std::thread::spawn(move || {
                Event::Mods(crate::workshop::inventory(a.as_deref(), b.as_deref()))
            }));
        }
    }
    pub(super) fn test_origin(&mut self) {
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
            let result = check_origin(&url);
            Event::Origin(url, result)
        }));
    }
    pub(super) fn install_tiny(&mut self) {
        let mut cfg = self.current_config();
        let game = self.game;
        if self.lib.verified.is_none() || self.lib.verified != cfg.stream_origin_url {
            return;
        }
        let download = !self.status.game_dir_valid;
        self.busy_message = Some(
            if download {
                "Scan the Steam QR code in the download window."
            } else {
                "Copying startup files to your Tiny folder…"
            }
            .into(),
        );
        self.lib.jobs.push(std::thread::spawn(move || {
            Event::Installed((|| {
                let _temp = if download {
                    let dir = tempfile::tempdir().map_err(|_| "Cannot create Steam staging folder.")?;
                    let list = dir.path().join("core.txt");
                    std::fs::write(&list, include_str!("core.txt")).map_err(|_| "Cannot prepare Steam file list.")?;
                    let root = dir.path().join("ARK");
                    let tool = std::env::current_exe()
                        .map_err(|_| "Cannot locate OpenARK.")?
                        .with_file_name("DepotDownloader.exe");
                    if !tool.is_file() {
                        return Err("Place DepotDownloader.exe beside OpenARK to sign in with Steam.".into());
                    }
                    use std::os::windows::process::CommandExt;
                    let ok = std::process::Command::new(tool)
                        .creation_flags(0x10)
                        .args(["-app", "346110", "-depot", "346111", "-qr", "-filelist"])
                        .arg(list)
                        .arg("-dir")
                        .arg(&root)
                        .status()
                        .map_err(|_| "Steam download could not start.")?;
                    if !ok.success() || !game.exe_path(&root).is_file() {
                        return Err("Steam startup download incomplete.".into());
                    }
                    cfg.game_dir_override = Some(root);
                    Some(dir)
                } else {
                    None
                };
                let report = install_modules(&cfg, game, &[PatchModule::Stream])?;
                Ok(if report.stream_installed {
                    "Tiny files installed. Check the server before launch."
                } else {
                    "Installation incomplete."
                }
                .into())
            })())
        }));
    }
}
