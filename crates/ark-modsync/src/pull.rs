// pull.rs — Server-side `pull-mod` command to fetch mods from HTTP/HTTPS/R2 URLs into `--mods-dir` and optionally trigger `POST /v1/rescan`.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ark_hotreload::sha256_file;
use serde::{Deserialize, Serialize};

use crate::http::{http_request_bytes, http_request_stream, join_url};
use crate::manifest::{validate_mod_id, validate_safe_rel_path};

#[derive(Debug, Clone)]
pub struct PullModOptions {
    pub url: String,
    pub mod_id: String,
    pub mods_dir: PathBuf,
    pub filename: Option<String>,
    pub expected_sha256: Option<String>,
    pub notify_server: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullModResult {
    pub mod_id: String,
    pub dest_path: String,
    pub bytes: u64,
    pub sha256: String,
    pub server_notified: bool,
}

/// Downloads a remote mod bundle from an `http://` or `https://` URL directly into
/// `<mods_dir>/<mod_id>/<filename>`, verifies optional SHA-256, and optionally notifies a running server.
pub fn pull_mod(opts: &PullModOptions) -> Result<PullModResult, String> {
    validate_mod_id(&opts.mod_id).map_err(|e| e.to_string())?;
    let filename = opts
        .filename
        .clone()
        .unwrap_or_else(|| infer_filename_from_url(&opts.url));
    let safe_rel = validate_safe_rel_path(&filename).map_err(|e| e.to_string())?;

    let mod_dir = opts.mods_dir.join(&opts.mod_id);
    fs::create_dir_all(&mod_dir).map_err(|e| format!("create mod dir: {e}"))?;
    let dest_path = mod_dir.join(&safe_rel);
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;
    }

    let tmp_path = mod_dir.join(format!(".pull.{}.tmp", std::process::id()));
    if tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }

    if opts.url.starts_with("http://") {
        download_http_to_file(&opts.url, &tmp_path)?;
    } else if opts.url.starts_with("https://") {
        download_https_via_curl(&opts.url, &tmp_path)?;
    } else {
        return Err(format!(
            "unsupported URL scheme (expected http:// or https://): {}",
            opts.url
        ));
    }

    let actual_sha = sha256_file(&tmp_path).map_err(|e| format!("hash downloaded mod: {e}"))?;
    if let Some(expected) = &opts.expected_sha256 {
        let norm = expected.trim().to_ascii_lowercase();
        if actual_sha != norm {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 mismatch pulling {}: expected {norm}, got {actual_sha}",
                opts.url
            ));
        }
    }

    let bytes = fs::metadata(&tmp_path)
        .map_err(|e| format!("stat downloaded mod: {e}"))?
        .len();

    if dest_path.exists() {
        let _ = fs::remove_file(&dest_path);
    }
    fs::rename(&tmp_path, &dest_path).map_err(|e| format!("commit pulled mod: {e}"))?;

    let mut server_notified = false;
    if let Some(server_url) = &opts.notify_server {
        let rescan_url = join_url(server_url, "/v1/rescan");
        let (head, _) = http_request_bytes("POST", &rescan_url, &[])
            .map_err(|e| format!("notify server POST {rescan_url}: {e}"))?;
        if head.status != 200 {
            return Err(format!(
                "notify server POST {rescan_url} returned HTTP {}",
                head.status
            ));
        }
        server_notified = true;
    }

    Ok(PullModResult {
        mod_id: opts.mod_id.clone(),
        dest_path: dest_path.display().to_string(),
        bytes,
        sha256: actual_sha,
        server_notified,
    })
}

fn infer_filename_from_url(url: &str) -> String {
    let without_query = url.split('?').next().unwrap_or(url);
    let last = without_query.rsplit('/').next().unwrap_or("");
    if last.is_empty() || last == "." || last == ".." {
        "mod.pak".to_string()
    } else {
        last.to_string()
    }
}

fn download_http_to_file(url: &str, tmp_path: &Path) -> Result<(), String> {
    let (head, mut reader) =
        http_request_stream("GET", url, &[], Some(Duration::from_secs(60)))
            .map_err(|e| format!("HTTP GET {url}: {e}"))?;
    if head.status != 200 {
        return Err(format!("HTTP GET {url} returned status {}", head.status));
    }
    let mut out = File::create(tmp_path).map_err(|e| format!("create temp file: {e}"))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("read HTTP body: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("write temp file: {e}"))?;
    }
    out.sync_all().map_err(|e| format!("sync temp file: {e}"))
}

fn download_https_via_curl(url: &str, tmp_path: &Path) -> Result<(), String> {
    let status = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(tmp_path)
        .arg(url)
        .status()
        .map_err(|e: io::Error| format!("failed spawning curl for HTTPS URL: {e}"))?;
    if !status.success() {
        return Err(format!("curl failed downloading {url} (exit {status})"));
    }
    Ok(())
}
