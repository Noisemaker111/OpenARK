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
    pub options: ark_contracts::client_options::Options,
    pub mods: Vec<Mod>,
    pub info: HashMap<String, Info>,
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
            jobs: Vec::new(),
            enabled: Arc::new(AtomicBool::new(false)),
            checking: false,
        }
    }
}
pub(super) enum Event {
    Server(String, Option<Info>),
    Update(Result<String, String>),
    Mods(Vec<Mod>),
    Prepared(Server, Result<String, String>),
}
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
impl AppState {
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
                Ok(Event::Update(r)) => {
                    self.lib.checking = false;
                    if self.prefs.auto_update {
                        self.notice = Some(r.unwrap_or_else(|e| e))
                    }
                }
                Ok(Event::Prepared(server, result)) => {
                    self.busy_message = None;
                    self.refresh();
                    let password = std::mem::take(&mut self.password);
                    match result.and_then(|url| {
                        self.remember_tiny_folder();
                        self.launch(Some(&server), &password, Some(&url))
                    }) {
                        Ok(m) => self.notice = Some(m),
                        Err(e) => self.error_message = Some(e),
                    }
                }
                Err(_) => {
                    self.password.clear();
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
    pub(super) fn prepare_join(&mut self, server: Server) {
        let mut cfg = self.current_config();
        let game = self.game;
        cfg.stream_dir_override = self.status.stream_dir.clone();
        if !self.status.stream_dir_valid {
            self.error_message = Some("Can't create a separate Tiny folder. Check your Steam library.".into());
            self.password.clear();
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
            Event::Prepared(server, result)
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
}
