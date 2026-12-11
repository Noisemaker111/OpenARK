// updater.rs — Fail-closed GitHub Releases self-updater for `OpenARK.exe` with SHA-256 verification,
// safe Windows in-place rename-aside replacement, relaunch, and post-update payload refresh.

use crate::manifest::sha256_bytes;
use crate::patcher::PATCHER_VERSION;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/Noisemaker111/OpenARK/releases/latest";
pub const RELEASE_EXE_ASSET_NAME: &str = "OpenARK.exe";
pub const RELEASE_SHA256_ASSET_NAME: &str = "OpenARK.exe.sha256";
pub const TEST_UPDATE_URL_ENV: &str = "OPENARK_TEST_UPDATE_URL";

const MAX_RELEASE_JSON_BYTES: usize = 512 * 1024;
const MAX_SHA256_FILE_BYTES: usize = 16 * 1024;
const MAX_UPDATE_EXE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateStatus {
    UpToDate,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateReport {
    pub status: UpdateStatus,
    pub previous_version: String,
    pub latest_version: String,
    pub sha256: Option<String>,
    pub bytes_downloaded: Option<u64>,
    pub relaunched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate {
        current_version: String,
        latest_version: String,
    },
    UpdateAvailable {
        latest_version: String,
        exe_url: String,
        sha256_url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDownload {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseJson {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

/// Parses a `vX.Y.Z` or `X.Y.Z` version string into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true strictly when `candidate` parses as a higher semver than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]" || host == "::1"
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("Unsupported URL scheme in '{url}'"));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(format!("Missing host in URL '{url}'"));
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open
            .find(']')
            .ok_or_else(|| format!("Invalid IPv6 host in URL '{url}'"))?;
        let h = after_open[..close].to_string();
        let rem = &after_open[close + 1..];
        let p = if let Some(pstr) = rem.strip_prefix(':') {
            pstr.parse::<u16>()
                .map_err(|_| format!("Invalid port in URL '{url}'"))?
        } else if https {
            443
        } else {
            80
        };
        (h, p)
    } else if let Some(colon) = authority.rfind(':') {
        let h = authority[..colon].to_string();
        let p = authority[colon + 1..]
            .parse::<u16>()
            .map_err(|_| format!("Invalid port in URL '{url}'"))?;
        (h, p)
    } else {
        (authority.to_string(), if https { 443 } else { 80 })
    };

    if host.is_empty() {
        return Err(format!("Empty host in URL '{url}'"));
    }
    Ok(ParsedUrl {
        https,
        host,
        port,
        path_and_query,
    })
}

/// Validates a URL against transport rules:
/// - Production (`allow_loopback_http == false`): MUST be `https://`.
/// - Test override (`allow_loopback_http == true`): MUST be loopback (`127.0.0.1` / `localhost` / `::1`).
pub fn validate_update_url(url: &str, allow_loopback_http: bool) -> Result<(), String> {
    let parsed = parse_url(url)?;
    if allow_loopback_http {
        if !is_loopback_host(&parsed.host) {
            return Err(format!(
                "Test update URL '{url}' is restricted to loopback hosts (127.0.0.1 / localhost)"
            ));
        }
        return Ok(());
    }
    if !parsed.https {
        return Err(format!(
            "Refusing insecure non-HTTPS update URL '{url}'"
        ));
    }
    Ok(())
}

/// Resolves the update check endpoint.
/// Production always uses GitHub REST `repos/Noisemaker111/OpenARK/releases/latest`.
/// `OPENARK_TEST_UPDATE_URL` overrides the endpoint ONLY for loopback test servers.
pub fn resolve_update_endpoint() -> Result<(String, bool), String> {
    if let Ok(raw) = std::env::var(TEST_UPDATE_URL_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            validate_update_url(trimmed, true)?;
            return Ok((trimmed.to_string(), true));
        }
    }
    Ok((GITHUB_LATEST_RELEASE_URL.to_string(), false))
}

/// Parses an `OpenARK.exe.sha256` file (`<64-hex>  OpenARK.exe` or bare `<64-hex>`).
pub fn parse_release_sha256(raw: &str, expected_filename: &str) -> Result<String, String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err("Release SHA-256 file contains invalid checksum format".into());
        }
        if let Some(rest) = parts.next() {
            let fname = rest.trim().trim_start_matches('*');
            let base = fname.rsplit(['/', '\\']).next().unwrap_or(fname);
            if !base.is_empty() && !base.eq_ignore_ascii_case(expected_filename) {
                continue;
            }
        }
        return Ok(hash);
    }
    Err(format!(
        "Release SHA-256 file did not contain a valid checksum for {expected_filename}"
    ))
}

#[cfg(windows)]
fn http_get_bytes(url: &str, accept: &str, max_bytes: usize, allow_loopback_http: bool) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    };

    validate_update_url(url, allow_loopback_http)?;
    let parsed = parse_url(url)?;

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let ua = wide(&format!("OpenARK/{PATCHER_VERSION}"));
    let host_w = wide(&parsed.host);
    let verb_w = wide("GET");
    let path_w = wide(&parsed.path_and_query);
    let headers_w = wide(&format!("Accept: {accept}\r\n"));

    struct HInternet(*mut c_void);
    impl Drop for HInternet {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    unsafe {
        let session = HInternet(WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let _ = WinHttpSetTimeouts(session.0, 5_000, 5_000, 10_000, 30_000);

        let conn = HInternet(WinHttpConnect(session.0, host_w.as_ptr(), parsed.port, 0));
        if conn.0.is_null() {
            return Err(format!("WinHttpConnect failed for {}", parsed.host));
        }

        let flags = if parsed.https { WINHTTP_FLAG_SECURE } else { 0 };
        let req = HInternet(WinHttpOpenRequest(
            conn.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            return Err(format!("WinHttpOpenRequest failed for {url}"));
        }

        let sent = WinHttpSendRequest(
            req.0,
            headers_w.as_ptr(),
            (headers_w.len() - 1) as u32,
            std::ptr::null(),
            0,
            0,
            0,
        );
        if sent == 0 {
            return Err(format!("WinHttpSendRequest failed for {url}"));
        }
        if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(format!("WinHttpReceiveResponse failed for {url}"));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast::<c_void>(),
            &mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(format!("Failed reading HTTP status for {url}"));
        }
        if status != 200 {
            return Err(format!("HTTP {status} from {url}"));
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 {
                return Err(format!("WinHttpQueryDataAvailable failed for {url}"));
            }
            if avail == 0 {
                break;
            }
            let chunk_len = avail as usize;
            if out.len().saturating_add(chunk_len) > max_bytes {
                return Err(format!(
                    "Download from {url} exceeded size limit ({max_bytes} B)"
                ));
            }
            let start = out.len();
            out.resize(start + chunk_len, 0);
            let mut read_n: u32 = 0;
            if WinHttpReadData(
                req.0,
                out[start..].as_mut_ptr().cast::<c_void>(),
                avail,
                &mut read_n,
            ) == 0
            {
                return Err(format!("WinHttpReadData failed for {url}"));
            }
            out.truncate(start + read_n as usize);
            if read_n == 0 {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
fn decode_chunked_body(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("Malformed chunked HTTP response".into());
        };
        let line = std::str::from_utf8(&raw[pos..pos + rel_end])
            .map_err(|_| "Invalid UTF-8 in chunk size".to_string())?;
        let hex_part = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("Invalid chunk size '{hex_part}'"))?;
        pos += rel_end + 2;
        if size == 0 {
            break;
        }
        if pos + size + 2 > raw.len() {
            return Err("Truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(size) > max_bytes {
            return Err(format!("Chunked response exceeded {max_bytes} B limit"));
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        pos += size + 2;
    }
    Ok(out)
}

#[cfg(not(windows))]
fn http_get_bytes(url: &str, accept: &str, max_bytes: usize, allow_loopback_http: bool) -> Result<Vec<u8>, String> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

    let mut current_url = url.to_string();
    for _redirect in 0..5 {
        validate_update_url(&current_url, allow_loopback_http)?;
        let parsed = parse_url(&current_url)?;
        if parsed.https {
            return Err("HTTPS update downloads require Windows WinHTTP".into());
        }

        let addr = (parsed.host.as_str(), parsed.port)
            .to_socket_addrs()
            .map_err(|e| format!("Failed resolving {}:{}: {e}", parsed.host, parsed.port))?
            .next()
            .ok_or_else(|| format!("No address for {}:{}", parsed.host, parsed.port))?;

        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| format!("Failed connecting to {current_url}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: OpenARK/{}\r\nAccept: {}\r\nConnection: close\r\n\r\n",
            parsed.path_and_query, parsed.host, parsed.port, PATCHER_VERSION, accept
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("Failed sending HTTP request to {current_url}: {e}"))?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        let cap = max_bytes.saturating_add(64 * 1024);
        loop {
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("Failed reading HTTP response from {current_url}: {e}"))?;
            if n == 0 {
                break;
            }
            if raw.len().saturating_add(n) > cap {
                return Err(format!("Response from {current_url} exceeded {max_bytes} B limit"));
            }
            raw.extend_from_slice(&buf[..n]);
        }

        let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err(format!("Malformed HTTP response from {current_url}"));
        };
        let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
        let mut lines = hdr_str.lines();
        let status_line = lines.next().unwrap_or("");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("Malformed HTTP status line '{status_line}'"))?;

        let mut location: Option<String> = None;
        let mut chunked = false;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("location") {
                    location = Some(v.trim().to_string());
                } else if k.trim().eq_ignore_ascii_case("transfer-encoding")
                    && v.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                }
            }
        }

        if matches!(status, 301 | 302 | 307 | 308) {
            let Some(loc) = location else {
                return Err(format!("HTTP {status} redirect without Location header"));
            };
            current_url = if loc.starts_with('/') {
                format!("http://{}:{}{loc}", parsed.host, parsed.port)
            } else {
                loc
            };
            continue;
        }
        if status != 200 {
            return Err(format!("HTTP {status} from {current_url}"));
        }

        let body_raw = &raw[hdr_end + 4..];
        let body = if chunked {
            decode_chunked_body(body_raw, max_bytes)?
        } else {
            if body_raw.len() > max_bytes {
                return Err(format!("Body from {current_url} exceeded {max_bytes} B limit"));
            }
            body_raw.to_vec()
        };
        return Ok(body);
    }
    Err(format!("Too many HTTP redirects fetching {url}"))
}

/// Queries the GitHub Releases latest endpoint and returns whether a newer `OpenARK.exe` release exists.
pub fn check_latest_release(
    endpoint_url: &str,
    current_version: &str,
    allow_loopback_http: bool,
) -> Result<UpdateCheckResult, String> {
    let raw = http_get_bytes(
        endpoint_url,
        "application/vnd.github+json",
        MAX_RELEASE_JSON_BYTES,
        allow_loopback_http,
    )?;
    let release: GithubReleaseJson = serde_json::from_slice(&raw)
        .map_err(|e| format!("Invalid release metadata JSON from {endpoint_url}: {e}"))?;

    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if parse_semver(&latest_version).is_none() {
        return Err(format!(
            "Release tag '{}' is not valid semver",
            release.tag_name
        ));
    }

    if !is_newer_version(current_version, &latest_version) {
        return Ok(UpdateCheckResult::UpToDate {
            current_version: current_version.to_string(),
            latest_version,
        });
    }

    let exe_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(RELEASE_EXE_ASSET_NAME))
        .ok_or_else(|| {
            format!("Release v{latest_version} is missing required asset {RELEASE_EXE_ASSET_NAME}")
        })?;
    let sha_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(RELEASE_SHA256_ASSET_NAME))
        .ok_or_else(|| {
            format!(
                "Release v{latest_version} is missing required checksum asset {RELEASE_SHA256_ASSET_NAME}"
            )
        })?;

    validate_update_url(&exe_asset.browser_download_url, allow_loopback_http)?;
    validate_update_url(&sha_asset.browser_download_url, allow_loopback_http)?;

    Ok(UpdateCheckResult::UpdateAvailable {
        latest_version,
        exe_url: exe_asset.browser_download_url.clone(),
        sha256_url: sha_asset.browser_download_url.clone(),
    })
}

/// Downloads `OpenARK.exe.sha256` and `OpenARK.exe`, verifies SHA-256 (and PE header when updating a Windows PE),
/// and writes the verified binary to `dest_tmp`. Fails closed without touching `dest_tmp` on any mismatch.
pub fn download_and_verify_update(
    exe_url: &str,
    sha256_url: &str,
    dest_tmp: &Path,
    require_pe_header: bool,
    allow_loopback_http: bool,
) -> Result<VerifiedDownload, String> {
    let sha_raw_bytes = http_get_bytes(
        sha256_url,
        "text/plain",
        MAX_SHA256_FILE_BYTES,
        allow_loopback_http,
    )?;
    let sha_raw = String::from_utf8(sha_raw_bytes)
        .map_err(|e| format!("Invalid UTF-8 in {RELEASE_SHA256_ASSET_NAME}: {e}"))?;
    let expected_sha = parse_release_sha256(&sha_raw, RELEASE_EXE_ASSET_NAME)?;

    let exe_bytes = http_get_bytes(
        exe_url,
        "application/octet-stream",
        MAX_UPDATE_EXE_BYTES,
        allow_loopback_http,
    )?;
    if exe_bytes.is_empty() {
        return Err("Downloaded update binary is empty".into());
    }

    let actual_sha = sha256_bytes(&exe_bytes);
    if actual_sha != expected_sha {
        let _ = fs::remove_file(dest_tmp);
        return Err(format!(
            "Self-update SHA-256 verification FAILED (expected {expected_sha}, got {actual_sha}); keeping current OpenARK.exe"
        ));
    }

    if require_pe_header && (exe_bytes.len() < 64 || &exe_bytes[0..2] != b"MZ") {
        let _ = fs::remove_file(dest_tmp);
        return Err("Downloaded OpenARK.exe is not a valid Windows PE executable".into());
    }

    if let Some(parent) = dest_tmp.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    fs::write(dest_tmp, &exe_bytes)
        .map_err(|e| format!("Failed writing verified update {}: {e}", dest_tmp.display()))?;

    Ok(VerifiedDownload {
        sha256: actual_sha,
        bytes: exe_bytes.len() as u64,
    })
}

fn old_exe_path(current_exe: &Path) -> PathBuf {
    PathBuf::from(format!("{}.old", current_exe.display()))
}

/// Removes any leftover `OpenARK.exe.old` from a previous self-update (best-effort, non-fatal).
pub fn cleanup_stale_old_exe(current_exe: &Path) {
    let old = old_exe_path(current_exe);
    if old.is_file() {
        let _ = fs::remove_file(&old);
    }
}

/// Replaces `current_exe` safely on Windows & Unix by renaming the running executable aside first,
/// moving the verified new executable into place, and rolling back if the second rename fails.
pub fn replace_exe_atomically(current_exe: &Path, verified_new_exe: &Path) -> Result<PathBuf, String> {
    if !verified_new_exe.is_file() {
        return Err(format!(
            "Verified update file missing at {}",
            verified_new_exe.display()
        ));
    }

    let mut backup = old_exe_path(current_exe);
    if backup.exists() && fs::remove_file(&backup).is_err() {
        backup = PathBuf::from(format!("{}.{}.old", current_exe.display(), std::process::id()));
        let _ = fs::remove_file(&backup);
    }

    fs::rename(current_exe, &backup).map_err(|e| {
        let _ = fs::remove_file(verified_new_exe);
        format!(
            "Failed renaming running {} aside to {}: {e}",
            current_exe.display(),
            backup.display()
        )
    })?;

    if let Err(e) = fs::rename(verified_new_exe, current_exe) {
        // Fail-closed rollback: restore the original executable so the user is never left broken.
        let _ = fs::rename(&backup, current_exe);
        let _ = fs::remove_file(verified_new_exe);
        return Err(format!(
            "Failed moving new OpenARK.exe into {} (restored previous binary): {e}",
            current_exe.display()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&backup) {
            let mode = meta.permissions().mode();
            let _ = fs::set_permissions(current_exe, fs::Permissions::from_mode(mode));
        }
    }

    Ok(backup)
}

fn file_starts_with_mz(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && &magic == b"MZ"
}

/// End-to-end self-update routine: checks endpoint, verifies SHA-256, replaces `current_exe`,
/// and optionally spawns the updated binary with `relaunch_args`.
pub fn check_and_apply_self_update(
    current_exe: &Path,
    current_version: &str,
    relaunch_args: &[String],
    spawn_relaunch: bool,
    wait_for_relaunch: bool,
) -> Result<SelfUpdateReport, String> {
    let (endpoint_url, allow_loopback_http) = resolve_update_endpoint()?;
    check_and_apply_self_update_from(
        current_exe,
        current_version,
        &endpoint_url,
        allow_loopback_http,
        relaunch_args,
        spawn_relaunch,
        wait_for_relaunch,
    )
}

pub fn check_and_apply_self_update_from(
    current_exe: &Path,
    current_version: &str,
    endpoint_url: &str,
    allow_loopback_http: bool,
    relaunch_args: &[String],
    spawn_relaunch: bool,
    wait_for_relaunch: bool,
) -> Result<SelfUpdateReport, String> {
    match check_latest_release(endpoint_url, current_version, allow_loopback_http)? {
        UpdateCheckResult::UpToDate { latest_version, .. } => Ok(SelfUpdateReport {
            status: UpdateStatus::UpToDate,
            previous_version: current_version.to_string(),
            latest_version,
            sha256: None,
            bytes_downloaded: None,
            relaunched: false,
        }),
        UpdateCheckResult::UpdateAvailable {
            latest_version,
            exe_url,
            sha256_url,
        } => {
            let tmp_path = PathBuf::from(format!(
                "{}.{}.update.tmp",
                current_exe.display(),
                std::process::id()
            ));
            let require_pe = cfg!(windows) || file_starts_with_mz(current_exe);
            let verified = download_and_verify_update(
                &exe_url,
                &sha256_url,
                &tmp_path,
                require_pe,
                allow_loopback_http,
            )?;

            let _backup = replace_exe_atomically(current_exe, &tmp_path)?;

            let mut relaunched = false;
            if spawn_relaunch {
                let mut cmd = Command::new(current_exe);
                cmd.args(relaunch_args);
                if wait_for_relaunch {
                    let status = cmd.status().map_err(|e| {
                        format!("Failed relaunching updated {}: {e}", current_exe.display())
                    })?;
                    if !status.success() {
                        return Err(format!(
                            "Relaunched updated OpenARK exited with status {status}"
                        ));
                    }
                    relaunched = true;
                } else {
                    cmd.spawn().map_err(|e| {
                        format!("Failed relaunching updated {}: {e}", current_exe.display())
                    })?;
                    relaunched = true;
                }
            }

            Ok(SelfUpdateReport {
                status: UpdateStatus::Updated,
                previous_version: current_version.to_string(),
                latest_version,
                sha256: Some(verified.sha256),
                bytes_downloaded: Some(verified.bytes),
                relaunched,
            })
        }
    }
}
