//! HTTPS-only payload fetcher, local verified cache, state tracking, and status reporter.
//!
//! Security invariants:
//! - Updates are opt-in. Fetch only fixed GitHub release assets over HTTPS.
//! - Every downloaded AND every locally cached payload is verified against the baked-in
//!   Ed25519 public key (`verify::verify_manifest` + `verify::verify_payload_bytes`) before
//!   `LoadLibraryW` ever touches it.
//! - Monotonic version floor (`state.highest_version`) refuses downgrades even if the
//!   server replays an older validly signed payload.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use ark_loader_abi::shared::{
    PANEL_HOST, PANEL_PORT, json_escape, read_telemetry_config, sanitize_machine_name, wide,
};
use crate::verify::{
    self, MAX_PAYLOAD_BYTES, Manifest, extract_json_u64, extract_json_u64_array, parse_manifest_json,
    serialize_manifest_json,
};

pub const MIN_PAYLOAD_VERSION: u64 = 1;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoaderState {
    pub highest_version: u64,
    pub active_version: u64,
    pub prev_version: u64,
    pub pending_probe: u64,
    pub failed_versions: Vec<u64>,
    /// The `pending_probe` version a fatal exception hit before its probe confirmed (VEH witness).
    pub probe_crash: u64,
    /// Launches that found `pending_probe` set without a witnessed crash (a close inside the probe).
    pub probe_strikes: u64,
}

impl LoaderState {
    pub fn load(dir: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(dir.join("state.json")) else {
            return Self::default();
        };
        Self {
            highest_version: extract_json_u64(&raw, "highest_version").unwrap_or(0),
            active_version: extract_json_u64(&raw, "active_version").unwrap_or(0),
            prev_version: extract_json_u64(&raw, "prev_version").unwrap_or(0),
            pending_probe: extract_json_u64(&raw, "pending_probe").unwrap_or(0),
            failed_versions: extract_json_u64_array(&raw, "failed_versions"),
            probe_crash: extract_json_u64(&raw, "probe_crash").unwrap_or(0),
            probe_strikes: extract_json_u64(&raw, "probe_strikes").unwrap_or(0),
        }
    }

    pub fn save(&self, dir: &Path) {
        if let Err(why) = self.save_with_retry(dir, 2) {
            crate::log(&format!("[ERROR] loader: failed to save state.json in {} after retry: {why}", dir.display()));
        }
    }

    /// Atomic tmp+rename save; retries the whole write+rename once (the rename can lose a
    /// transient AV/indexer race on Windows). `Err` is the last failure, never swallowed.
    pub(crate) fn save_with_retry(&self, dir: &Path, attempts: usize) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let failed = self.failed_versions.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let body = format!(
            "{{\"highest_version\":{},\"active_version\":{},\"prev_version\":{},\"pending_probe\":{},\"failed_versions\":[{}],\"probe_crash\":{},\"probe_strikes\":{}}}\n",
            self.highest_version, self.active_version, self.prev_version, self.pending_probe, failed, self.probe_crash, self.probe_strikes,
        );
        let tmp = dir.join(format!("state.json.tmp.{}", std::process::id()));
        let dest = dir.join("state.json");
        let mut last_err = "no attempt made".to_string();
        for _ in 0..attempts.max(1) {
            match std::fs::write(&tmp, &body).and_then(|()| std::fs::rename(&tmp, &dest)) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = format!("write+rename {}: {e}", dest.display());
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        Err(last_err)
    }

    pub fn is_failed(&self, version: u64) -> bool {
        self.failed_versions.contains(&version)
    }

    pub fn mark_failed(&mut self, version: u64) {
        if version > 0 && !self.failed_versions.contains(&version) {
            self.failed_versions.push(version);
            if self.failed_versions.len() > 32 {
                let drop = self.failed_versions.len() - 32;
                self.failed_versions.drain(..drop);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct VerifiedPayload {
    pub manifest: Manifest,
    pub dll_path: PathBuf,
}

pub fn payload_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("ark-payload")
}

pub fn payload_dll_path(dir: &Path, version: u64) -> PathBuf {
    dir.join(format!("payload-v{version}.dll"))
}

pub fn payload_manifest_path(dir: &Path, version: u64) -> PathBuf {
    dir.join(format!("payload-v{version}.manifest.json"))
}

/// Removes stale `run-*.dll` runtime copies left behind by exited processes.
pub fn cleanup_stale_runtime_copies(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("run-") && name.ends_with(".dll") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Verifies a locally cached `payload-v<version>.dll` against its signed manifest and the
/// baked-in Ed25519 public key before loading.
pub fn load_local_verified(
    dir: &Path,
    version: u64,
    pubkey: &[u8; 32],
    loader_version: u32,
    loader_abi: u32,
) -> Result<VerifiedPayload, String> {
    if version == 0 {
        return Err("no local payload version".into());
    }
    let mpath = payload_manifest_path(dir, version);
    let dpath = payload_dll_path(dir, version);
    let raw = std::fs::read_to_string(&mpath).map_err(|e| format!("read {}: {e}", mpath.display()))?;
    let m = parse_manifest_json(&raw)?;
    if m.version != version {
        return Err(format!("local manifest version {} != expected {version}", m.version));
    }
    // Local rollback/cache allows any version >= MIN_PAYLOAD_VERSION as long as it carries
    // Jon's valid Ed25519 signature; anti-downgrade is enforced on remote updates.
    verify::verify_manifest(&m, pubkey, MIN_PAYLOAD_VERSION, loader_version, loader_abi)?;
    let bytes = std::fs::read(&dpath).map_err(|e| format!("read {}: {e}", dpath.display()))?;
    verify::verify_payload_bytes(&m, &bytes)?;
    Ok(VerifiedPayload { manifest: m, dll_path: dpath })
}

const RELEASE_HOST: &str = "github.com";
const RELEASE_MANIFEST: &str = "/Noisemaker111/OpenARK/releases/latest/download/ark-payload.manifest.json";
const RELEASE_DLL: &str = "/Noisemaker111/OpenARK/releases/latest/download/ark-payload.dll";

pub fn updates_enabled() -> bool {
    crate::has_switch("-arkupdates") && !crate::has_switch("-arkoffline")
}

#[derive(Debug)]
pub enum FetchOutcome {
    /// Verified payload ready to load (either freshly downloaded or already cached locally).
    Ready(VerifiedPayload),
    /// Server is reachable and current version is already up to date.
    UpToDate(u64),
    /// Network offline / server unreachable / HTTP error (non-security failure; fall back).
    Offline(String),
    /// Security or compatibility refusal (bad signature, tampered bytes, downgrade).
    Refused(String),
}

/// Check the stable release's signed payload. Never follow a URL supplied by a game server.
/// signed payload, verifies Ed25519 signature + anti-downgrade + SHA-256, and stores it
/// atomically in `dir`.
pub fn fetch_remote_payload(
    dir: &Path,
    state: &LoaderState,
    wanted_version: u64,
    active_version: u64,
    pubkey: &[u8; 32],
    loader_version: u32,
    loader_abi: u32,
    connect_timeout_ms: i32,
    recv_timeout_ms: i32,
) -> FetchOutcome {
    if !updates_enabled() { return FetchOutcome::Offline("Updates disabled".into()); }
    let manifest_bytes = match https_get(RELEASE_HOST, 443, RELEASE_MANIFEST, connect_timeout_ms, recv_timeout_ms, MAX_MANIFEST_BYTES) {
        Ok(b) => b,
        Err(e) => return FetchOutcome::Offline(e),
    };
    let manifest_str = match std::str::from_utf8(&manifest_bytes) {
        Ok(s) => s,
        Err(_) => return FetchOutcome::Refused("manifest is not valid UTF-8".into()),
    };
    let manifest = match parse_manifest_json(manifest_str) {
        Ok(m) => m,
        Err(e) => return FetchOutcome::Refused(format!("invalid manifest JSON: {e}")),
    };

    // Enforce monotonic anti-downgrade floor against highest verified version seen so far.
    let floor = state.highest_version.max(active_version).max(MIN_PAYLOAD_VERSION);
    if let Err(why) = verify::verify_manifest(&manifest, pubkey, floor, loader_version, loader_abi) {
        return FetchOutcome::Refused(why);
    }
    if wanted_version > 0 && manifest.version != wanted_version {
        return FetchOutcome::Refused(format!(
            "server requested payload v{wanted_version} but manifest was v{}",
            manifest.version
        ));
    }
    if state.is_failed(manifest.version) {
        return FetchOutcome::Refused(format!(
            "payload v{} previously failed/rolled back on this PC; skipping",
            manifest.version
        ));
    }
    if manifest.version == active_version && active_version > 0 {
        return FetchOutcome::UpToDate(active_version);
    }

    // Already cached locally with valid Ed25519 signature + SHA-256?
    if let Ok(local) = load_local_verified(dir, manifest.version, pubkey, loader_version, loader_abi) {
        if local.manifest.sha256 == manifest.sha256 {
            return FetchOutcome::Ready(local);
        }
    }

    // The manifest URL field is unsigned. Ignore it even in signed releases.
    let dl_path = RELEASE_DLL;
    let dll_bytes = match https_get(RELEASE_HOST, 443, dl_path, connect_timeout_ms, recv_timeout_ms.max(8_000), MAX_PAYLOAD_BYTES) {
        Ok(b) => b,
        Err(e) => return FetchOutcome::Offline(format!("download {dl_path}: {e}")),
    };
    if let Err(why) = verify::verify_payload_bytes(&manifest, &dll_bytes) {
        return FetchOutcome::Refused(why);
    }

    let _ = std::fs::create_dir_all(dir);
    let pid = std::process::id();
    let dpath = payload_dll_path(dir, manifest.version);
    let mpath = payload_manifest_path(dir, manifest.version);
    let dtmp = dir.join(format!("payload-v{}.dll.tmp.{pid}", manifest.version));
    let mtmp = dir.join(format!("payload-v{}.manifest.json.tmp.{pid}", manifest.version));
    if let Err(e) = std::fs::write(&dtmp, &dll_bytes) {
        return FetchOutcome::Offline(format!("write payload tmp: {e}"));
    }
    if let Err(e) = std::fs::rename(&dtmp, &dpath) {
        let _ = std::fs::remove_file(&dtmp);
        return FetchOutcome::Offline(format!("commit payload dll: {e}"));
    }
    if let Err(e) = std::fs::write(&mtmp, serialize_manifest_json(&manifest)) {
        return FetchOutcome::Offline(format!("write manifest tmp: {e}"));
    }
    if let Err(e) = std::fs::rename(&mtmp, &mpath) {
        let _ = std::fs::remove_file(&mtmp);
        return FetchOutcome::Offline(format!("commit manifest: {e}"));
    }

    FetchOutcome::Ready(VerifiedPayload { manifest, dll_path: dpath })
}

/// Best-effort HTTPS POST to `https://gameservers.noisemakerjon.com/api/client/status`
/// so the website immediately shows which player/PC runs which payload version and any rollbacks.
pub fn report_status_async(
    exe_dir: PathBuf,
    player: String,
    loader_version: u32,
    payload_version: u64,
    payload_sha256: String,
    event: &'static str,
    detail: String,
) {
    let Some(cfg) = read_telemetry_config(&exe_dir).filter(|c| !c.token.is_empty()) else {
        return;
    };
    let machine = sanitize_machine_name(cfg.label.as_deref());
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let body = format!(
        "{{\"machine\":\"{}\",\"player\":\"{}\",\"loader_version\":{},\"payload_version\":{},\"payload_sha256\":\"{}\",\"event\":\"{}\",\"detail\":\"{}\",\"at\":{}}}",
        json_escape(&machine),
        json_escape(&player),
        loader_version,
        payload_version,
        json_escape(&payload_sha256),
        json_escape(event),
        json_escape(&detail),
        at,
    );
    let token = cfg.token;
    let _ = std::thread::Builder::new().name("ark-loader-status".into()).spawn(move || {
        let headers = format!("Content-Type: application/json\r\nX-Ark-Report-Token: {token}\r\n");
        let _ = https_request(PANEL_HOST, PANEL_PORT, "POST", "/api/client/status", &headers, Some(body.as_bytes()), 3_000, 5_000, 0);
    });
}

// ---------------------------------------------------------------------------
// Strict HTTPS-only WinHTTP client (dynamically loaded outside DllMain)
// ---------------------------------------------------------------------------

type HInternet = *mut c_void;
type OpenFn = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
type TimeoutFn = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
type ConnectFn = unsafe extern "system" fn(HInternet, *const u16, u16, u32) -> HInternet;
type OpenReqFn = unsafe extern "system" fn(HInternet, *const u16, *const u16, *const u16, *const u16, *const *const u16, u32) -> HInternet;
type SetOptionFn = unsafe extern "system" fn(HInternet, u32, *const c_void, u32) -> i32;
type SendReqFn = unsafe extern "system" fn(HInternet, *const u16, u32, *const c_void, u32, u32, usize) -> i32;
type RecvRespFn = unsafe extern "system" fn(HInternet, *mut c_void) -> i32;
type QueryHeadersFn = unsafe extern "system" fn(HInternet, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32;
type QueryDataAvailFn = unsafe extern "system" fn(HInternet, *mut u32) -> i32;
type ReadDataFn = unsafe extern "system" fn(HInternet, *mut c_void, u32, *mut u32) -> i32;
type CloseFn = unsafe extern "system" fn(HInternet) -> i32;

struct WinHttp {
    open: OpenFn,
    set_timeouts: TimeoutFn,
    connect: ConnectFn,
    open_req: OpenReqFn,
    set_option: SetOptionFn,
    send_req: SendReqFn,
    recv_resp: RecvRespFn,
    query_headers: QueryHeadersFn,
    query_avail: QueryDataAvailFn,
    read_data: ReadDataFn,
    close: CloseFn,
}

fn load_winhttp() -> Result<WinHttp, String> {
    let dll_name = wide("winhttp.dll");
    let hmod = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if hmod.is_null() {
        return Err("LoadLibraryW(winhttp.dll) failed".into());
    }
    macro_rules! sym {
        ($name:literal, $ty:ty) => {{
            let p = unsafe { GetProcAddress(hmod, concat!($name, "\0").as_ptr()) }
                .ok_or_else(|| format!("missing winhttp symbol {}", $name))?;
            unsafe { std::mem::transmute::<_, $ty>(p) }
        }};
    }
    Ok(WinHttp {
        open: sym!("WinHttpOpen", OpenFn),
        set_timeouts: sym!("WinHttpSetTimeouts", TimeoutFn),
        connect: sym!("WinHttpConnect", ConnectFn),
        open_req: sym!("WinHttpOpenRequest", OpenReqFn),
        set_option: sym!("WinHttpSetOption", SetOptionFn),
        send_req: sym!("WinHttpSendRequest", SendReqFn),
        recv_resp: sym!("WinHttpReceiveResponse", RecvRespFn),
        query_headers: sym!("WinHttpQueryHeaders", QueryHeadersFn),
        query_avail: sym!("WinHttpQueryDataAvailable", QueryDataAvailFn),
        read_data: sym!("WinHttpReadData", ReadDataFn),
        close: sym!("WinHttpCloseHandle", CloseFn),
    })
}

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_OPTION_DISABLE_FEATURE: u32 = 63;
const WINHTTP_DISABLE_REDIRECTS: u32 = 0x0000_0002;
const WINHTTP_OPTION_DECOMPRESSION: u32 = 118;
const WINHTTP_DECOMPRESSION_FLAG_GZIP: u32 = 0x0000_0001;
const WINHTTP_DECOMPRESSION_FLAG_DEFLATE: u32 = 0x0000_0002;
const WINHTTP_DECOMPRESSION_ALL: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

fn https_get(
    host: &str,
    port: u16,
    path: &str,
    connect_timeout_ms: i32,
    recv_timeout_ms: i32,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    https_request(host, port, "GET", path, "Cache-Control: no-cache\r\n", None, connect_timeout_ms, recv_timeout_ms, max_bytes)
}

fn https_request(
    host: &str,
    port: u16,
    verb: &str,
    path: &str,
    headers: &str,
    body: Option<&[u8]>,
    connect_timeout_ms: i32,
    recv_timeout_ms: i32,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let w = load_winhttp()?;
    let ua = wide("ark-loader/1");
    let session = unsafe { (w.open)(ua.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, std::ptr::null(), std::ptr::null(), 0) };
    if session.is_null() {
        return Err("WinHttpOpen failed".into());
    }
    unsafe { (w.set_timeouts)(session, connect_timeout_ms, connect_timeout_ms, recv_timeout_ms, recv_timeout_ms) };

    let host_w = wide(host);
    let conn = unsafe { (w.connect)(session, host_w.as_ptr(), port, 0) };
    if conn.is_null() {
        unsafe { (w.close)(session) };
        return Err(format!("WinHttpConnect({host}:{port}) failed"));
    }

    let method = wide(verb);
    let path_w = wide(path);
    let req = unsafe {
        (w.open_req)(
            conn,
            method.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req.is_null() {
        unsafe {
            (w.close)(conn);
            (w.close)(session);
        }
        return Err("WinHttpOpenRequest failed".into());
    }

    // GitHub redirects releases to its HTTPS asset storage. WinHTTP's default
    // policy rejects HTTPS-to-HTTP downgrades. Keep redirects off for status POSTs.
    if host != RELEASE_HOST || verb != "GET" {
        let no_redir = WINHTTP_DISABLE_REDIRECTS;
        unsafe { (w.set_option)(req, WINHTTP_OPTION_DISABLE_FEATURE, (&no_redir as *const u32).cast(), 4) };
    }

    // Request transparent gzip/deflate decompression from WinHTTP (automatically sends
    // `Accept-Encoding: gzip, deflate` and decompresses responses before SHA-256 + Ed25519 checks).
    // Uncompressed servers and older WinHTTP builds fall back seamlessly.
    let decomp = WINHTTP_DECOMPRESSION_ALL;
    unsafe { (w.set_option)(req, WINHTTP_OPTION_DECOMPRESSION, (&decomp as *const u32).cast(), 4) };

    let res = (|| -> Result<Vec<u8>, String> {
        let headers_w = wide(headers);
        let (ptr, len) = body.map_or((std::ptr::null(), 0u32), |b| (b.as_ptr().cast(), b.len() as u32));
        if unsafe { (w.send_req)(req, headers_w.as_ptr(), u32::MAX, ptr, len, len, 0) } == 0 {
            return Err(format!("HTTPS {verb} https://{host}{path} failed"));
        }
        if unsafe { (w.recv_resp)(req, std::ptr::null_mut()) } == 0 {
            return Err(format!("HTTPS response from https://{host}{path} failed"));
        }
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        let mut status = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if unsafe {
            (w.query_headers)(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_len,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err("WinHttpQueryHeaders failed".into());
        }
        if status != 200 {
            return Err(format!("HTTP {status} from https://{host}{path}"));
        }
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            if unsafe { (w.query_avail)(req, &mut avail) } == 0 {
                return Err("WinHttpQueryDataAvailable failed".into());
            }
            if avail == 0 {
                break;
            }
            if out.len().saturating_add(avail as usize) > max_bytes {
                return Err(format!("response exceeds {max_bytes} B limit"));
            }
            let start = out.len();
            out.resize(start + avail as usize, 0);
            let mut read = 0u32;
            if unsafe { (w.read_data)(req, out[start..].as_mut_ptr().cast(), avail, &mut read) } == 0 {
                return Err("WinHttpReadData failed".into());
            }
            out.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok(out)
    })();

    unsafe {
        (w.close)(req);
        (w.close)(conn);
        (w.close)(session);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn state_roundtrip_and_local_verification() {
        let dir = std::env::temp_dir().join(format!("ark-loader-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut st = LoaderState {
            highest_version: 5,
            active_version: 5,
            prev_version: 4,
            pending_probe: 5,
            failed_versions: vec![2, 3],
            probe_crash: 5,
            probe_strikes: 1,
        };
        st.mark_failed(6);
        st.save(&dir);
        let loaded = LoaderState::load(&dir);
        assert_eq!(loaded, st);

        let sk = SigningKey::from_bytes(&[42u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let dll = b"fake-signed-payload-bytes";
        let mut m = Manifest {
            version: 5,
            sha256: verify::sha256_hex(dll),
            size: dll.len() as u64,
            abi: 1,
            min_loader: 1,
            built_at: 1796670000,
            note: "v5".into(),
            sig: String::new(),
            url: "/api/client/payload/v/5/dll".into(),
        };
        let msg = verify::canonical_message(&m).unwrap();
        m.sig = sk.sign(msg.as_bytes()).to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(payload_dll_path(&dir, 5), dll).unwrap();
        std::fs::write(payload_manifest_path(&dir, 5), serialize_manifest_json(&m)).unwrap();

        assert!(load_local_verified(&dir, 5, &pk, 1, 1).is_ok());
        // Tamper 1 byte on disk -> refused even locally.
        let mut bad = dll.to_vec();
        bad[0] ^= 0xff;
        std::fs::write(payload_dll_path(&dir, 5), &bad).unwrap();
        assert!(load_local_verified(&dir, 5, &pk, 1, 1).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_save_retries_once_and_reports_failure_instead_of_swallowing_it() {
        let dir = std::env::temp_dir().join(format!("ark-loader-state-retry-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = LoaderState { highest_version: 9, active_version: 9, ..Default::default() };
        assert!(st.save_with_retry(&dir, 2).is_ok());
        assert_eq!(LoaderState::load(&dir).highest_version, 9);

        // `state.json` as a directory: rename fails on every attempt and must surface.
        std::fs::remove_file(dir.join("state.json")).unwrap();
        std::fs::create_dir(dir.join("state.json")).unwrap();
        assert!(st.save_with_retry(&dir, 2).is_err(), "both attempts fail and the error is returned, not swallowed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn payload_sources_are_release_assets() {
        assert_eq!(RELEASE_HOST, "github.com");
        for path in [RELEASE_DLL, RELEASE_MANIFEST] {
            assert!(path.starts_with("/Noisemaker111/OpenARK/releases/latest/download/"));
        }
    }

    #[test]
    fn winhttp_decompression_constants_match_sdk() {
        assert_eq!(WINHTTP_OPTION_DECOMPRESSION, 118);
        assert_eq!(WINHTTP_DECOMPRESSION_FLAG_GZIP, 0x0000_0001);
        assert_eq!(WINHTTP_DECOMPRESSION_FLAG_DEFLATE, 0x0000_0002);
        assert_eq!(WINHTTP_DECOMPRESSION_ALL, 0x0000_0003);
    }
}
