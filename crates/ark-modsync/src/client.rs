// client.rs — Content-addressed mod sync client with resumable Range downloads, SHA-256 fail-closed verification, SSE watch mode, JSONL progress events, and `--reload-trigger`.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ark_hotreload::sha256_file;
use serde::{Deserialize, Serialize};

use crate::http::{http_request_bytes, http_request_stream, join_url};
use crate::manifest::{validate_mod_id, validate_safe_rel_path, verify_manifest, ModManifest};

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub server_url: String,
    pub out_dir: PathBuf,
    pub watch: bool,
    pub reload_trigger: Option<PathBuf>,
    pub public_key: Option<[u8; 32]>,
    pub reconnect_backoff: Duration,
}

impl SyncConfig {
    pub fn new(server_url: impl Into<String>, out_dir: impl Into<PathBuf>) -> Self {
        Self {
            server_url: server_url.into(),
            out_dir: out_dir.into(),
            watch: false,
            reload_trigger: None,
            public_key: None,
            reconnect_backoff: Duration::from_millis(250),
        }
    }
}

/// Structured JSONL progress event emitted for launchers and in-game overlays.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SyncEvent {
    Downloading {
        mod_id: String,
        path: String,
        sha256: String,
        bytes_done: u64,
        bytes_total: u64,
        resumed_from: u64,
    },
    Verified {
        mod_id: String,
        path: String,
        sha256: String,
        bytes: u64,
        cas_hit: bool,
    },
    Mounted {
        mod_id: String,
        files: usize,
        bytes: u64,
        hot_reloadable: bool,
    },
    UpToDate {
        generation: u64,
        manifest_sha256: String,
        mods: usize,
        files_downloaded: usize,
        cas_hits: usize,
        bytes_downloaded: u64,
        reload_triggered: bool,
    },
    Error {
        stage: String,
        message: String,
    },
}

/// Summary returned by [`sync_once`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSummary {
    pub generation: u64,
    pub manifest_sha256: String,
    pub mods_total: usize,
    pub files_total: usize,
    pub files_downloaded: usize,
    pub cas_hits: usize,
    pub bytes_downloaded: u64,
    pub changed_files: Vec<String>,
    pub reload_triggered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    Http(String),
    Manifest(String),
    Io(String),
    BlobHashMismatch {
        mod_id: String,
        path: String,
        expected: String,
        actual: String,
    },
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Http(e) => write!(f, "HTTP error: {e}"),
            SyncError::Manifest(e) => write!(f, "manifest rejected: {e}"),
            SyncError::Io(e) => write!(f, "filesystem error: {e}"),
            SyncError::BlobHashMismatch {
                mod_id,
                path,
                expected,
                actual,
            } => write!(
                f,
                "tampered blob rejected for {mod_id}/{path}: expected sha256 {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for SyncError {}

fn emit_event<F: FnMut(SyncEvent)>(cb: &mut F, ev: SyncEvent) {
    cb(ev);
}

/// Runs a single deterministic manifest fetch -> diff -> resumable download -> SHA-256 verify -> atomic mount pass.
///
/// Guarantees fail-closed semantics: ALL required blobs are verified in `.cas/<sha256>` BEFORE
/// `<out_dir>/active/` is updated, so a tampered blob or mid-download failure NEVER corrupts active mods.
pub fn sync_once<F>(config: &SyncConfig, mut on_event: F) -> Result<SyncSummary, SyncError>
where
    F: FnMut(SyncEvent),
{
    let cas_dir = config.out_dir.join(".cas");
    let tmp_dir = config.out_dir.join(".tmp");
    let active_dir = config.out_dir.join("active");
    fs::create_dir_all(&cas_dir).map_err(|e| SyncError::Io(e.to_string()))?;
    fs::create_dir_all(&tmp_dir).map_err(|e| SyncError::Io(e.to_string()))?;
    fs::create_dir_all(&active_dir).map_err(|e| SyncError::Io(e.to_string()))?;

    // 1. Fetch & verify manifest.
    let manifest_url = join_url(&config.server_url, "/v1/manifest.json");
    let (head, body) = http_request_bytes("GET", &manifest_url, &[]).map_err(|e| {
        let msg = e.to_string();
        emit_event(
            &mut on_event,
            SyncEvent::Error {
                stage: "fetch_manifest".to_string(),
                message: msg.clone(),
            },
        );
        SyncError::Http(msg)
    })?;
    if head.status != 200 {
        let msg = format!("GET {manifest_url} returned HTTP {}", head.status);
        emit_event(
            &mut on_event,
            SyncEvent::Error {
                stage: "fetch_manifest".to_string(),
                message: msg.clone(),
            },
        );
        return Err(SyncError::Http(msg));
    }

    let manifest: ModManifest = serde_json::from_slice(&body).map_err(|e| {
        let msg = format!("invalid manifest JSON: {e}");
        emit_event(
            &mut on_event,
            SyncEvent::Error {
                stage: "parse_manifest".to_string(),
                message: msg.clone(),
            },
        );
        SyncError::Manifest(msg)
    })?;

    verify_manifest(&manifest, config.public_key.as_ref()).map_err(|e| {
        let msg = e.to_string();
        emit_event(
            &mut on_event,
            SyncEvent::Error {
                stage: "verify_manifest".to_string(),
                message: msg.clone(),
            },
        );
        SyncError::Manifest(msg)
    })?;

    // 2. Stage & verify every blob into `.cas/<sha256>` (resumable HTTP 206 Range).
    let mut files_total = 0usize;
    let mut files_downloaded = 0usize;
    let mut cas_hits = 0usize;
    let mut bytes_downloaded = 0u64;

    for m in &manifest.mods {
        validate_mod_id(&m.id).map_err(|e| SyncError::Manifest(e.to_string()))?;
        for f in &m.files {
            validate_safe_rel_path(&f.path).map_err(|e| SyncError::Manifest(e.to_string()))?;
            files_total += 1;

            let cas_path = cas_dir.join(&f.sha256);
            if cas_path.is_file() {
                if let Ok(actual) = sha256_file(&cas_path) {
                    if actual == f.sha256 {
                        cas_hits += 1;
                        emit_event(
                            &mut on_event,
                            SyncEvent::Verified {
                                mod_id: m.id.clone(),
                                path: f.path.clone(),
                                sha256: f.sha256.clone(),
                                bytes: f.size,
                                cas_hit: true,
                            },
                        );
                        continue;
                    }
                }
                // Corrupt local CAS blob — discard and re-download cleanly.
                let _ = fs::remove_file(&cas_path);
            }

            let downloaded = download_and_verify_blob(
                &config.server_url,
                &tmp_dir,
                &cas_path,
                &m.id,
                &f.path,
                &f.sha256,
                f.size,
                &mut on_event,
            )?;
            files_downloaded += 1;
            bytes_downloaded += downloaded;
        }
    }

    // 3. All blobs are 100% SHA-256 verified in CAS — now atomically materialize `<out>/active/`.
    let mut expected_active_paths: HashSet<PathBuf> = HashSet::new();
    let mut changed_files: Vec<String> = Vec::new();
    let mut hot_reloadable_changed = false;

    for m in &manifest.mods {
        let mod_active_dir = active_dir.join(&m.id);
        fs::create_dir_all(&mod_active_dir).map_err(|e| SyncError::Io(e.to_string()))?;
        let mut mod_has_hot = false;

        for f in &m.files {
            let rel = validate_safe_rel_path(&f.path).map_err(|e| SyncError::Manifest(e.to_string()))?;
            let dst = mod_active_dir.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| SyncError::Io(e.to_string()))?;
            }
            expected_active_paths.insert(dst.clone());
            if f.hot_reloadable {
                mod_has_hot = true;
            }

            let already_matches = dst.is_file()
                && dst.metadata().map(|md| md.len() == f.size).unwrap_or(false)
                && sha256_file(&dst).map(|h| h == f.sha256).unwrap_or(false);

            if !already_matches {
                let cas_path = cas_dir.join(&f.sha256);
                materialize_atomic(&cas_path, &dst).map_err(|e| SyncError::Io(e.to_string()))?;
                changed_files.push(format!("{}/{}", m.id, f.path));
                if f.hot_reloadable {
                    hot_reloadable_changed = true;
                }
            }
        }

        emit_event(
            &mut on_event,
            SyncEvent::Mounted {
                mod_id: m.id.clone(),
                files: m.files.len(),
                bytes: m.total_bytes,
                hot_reloadable: mod_has_hot,
            },
        );
    }

    // Prune files/mods removed from the server manifest.
    let pruned = prune_stale_active(&active_dir, &expected_active_paths)
        .map_err(|e| SyncError::Io(e.to_string()))?;
    for p in pruned {
        changed_files.push(format!("-{p}"));
    }

    // 4. Touch `--reload-trigger` whenever active files changed.
    let mut reload_triggered = false;
    if !changed_files.is_empty() {
        if let Some(trigger_path) = &config.reload_trigger {
            write_reload_trigger(
                trigger_path,
                &manifest,
                &changed_files,
                hot_reloadable_changed,
            )
            .map_err(|e| SyncError::Io(e.to_string()))?;
            reload_triggered = true;
        }
    }

    emit_event(
        &mut on_event,
        SyncEvent::UpToDate {
            generation: manifest.generation,
            manifest_sha256: manifest.manifest_sha256.clone(),
            mods: manifest.mods.len(),
            files_downloaded,
            cas_hits,
            bytes_downloaded,
            reload_triggered,
        },
    );

    Ok(SyncSummary {
        generation: manifest.generation,
        manifest_sha256: manifest.manifest_sha256,
        mods_total: manifest.mods.len(),
        files_total,
        files_downloaded,
        cas_hits,
        bytes_downloaded,
        changed_files,
        reload_triggered,
    })
}

#[allow(clippy::too_many_arguments)]
fn download_and_verify_blob<F>(
    server_url: &str,
    tmp_dir: &Path,
    cas_path: &Path,
    mod_id: &str,
    rel_path: &str,
    expected_sha: &str,
    expected_size: u64,
    on_event: &mut F,
) -> Result<u64, SyncError>
where
    F: FnMut(SyncEvent),
{
    let part_path = tmp_dir.join(format!("{expected_sha}.part"));
    let existing_len = part_path
        .metadata()
        .map(|m| m.len())
        .unwrap_or(0);
    let resume_from = if existing_len > 0 && existing_len < expected_size {
        existing_len
    } else {
        if existing_len >= expected_size && part_path.exists() {
            let _ = fs::remove_file(&part_path);
        }
        0
    };

    let blob_url = join_url(server_url, &format!("/v1/blob/{expected_sha}"));
    let range_val = format!("bytes={resume_from}-");
    let headers: Vec<(&str, &str)> = if resume_from > 0 {
        vec![("Range", range_val.as_str())]
    } else {
        Vec::new()
    };

    let (head, mut reader) =
        http_request_stream("GET", &blob_url, &headers, Some(Duration::from_secs(30))).map_err(
            |e| {
                let msg = e.to_string();
                emit_event(
                    on_event,
                    SyncEvent::Error {
                        stage: "download_blob".to_string(),
                        message: msg.clone(),
                    },
                );
                SyncError::Http(msg)
            },
        )?;

    let (mut file, actual_resume) = if head.status == 206 && resume_from > 0 {
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .map_err(|e| SyncError::Io(e.to_string()))?;
        (f, resume_from)
    } else if head.status == 200 {
        let f = File::create(&part_path).map_err(|e| SyncError::Io(e.to_string()))?;
        (f, 0)
    } else {
        let msg = format!("GET {blob_url} returned HTTP {}", head.status);
        emit_event(
            on_event,
            SyncEvent::Error {
                stage: "download_blob".to_string(),
                message: msg.clone(),
            },
        );
        return Err(SyncError::Http(msg));
    };

    let expected_wire_bytes = head
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<u64>().ok());

    let mut wire_written = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| SyncError::Http(e.to_string()))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| SyncError::Io(e.to_string()))?;
        wire_written += n as u64;
        emit_event(
            on_event,
            SyncEvent::Downloading {
                mod_id: mod_id.to_string(),
                path: rel_path.to_string(),
                sha256: expected_sha.to_string(),
                bytes_done: actual_resume + wire_written,
                bytes_total: expected_size,
                resumed_from: actual_resume,
            },
        );
        if let Some(want) = expected_wire_bytes {
            if wire_written >= want {
                break;
            }
        }
    }
    file.sync_all().map_err(|e| SyncError::Io(e.to_string()))?;
    drop(file);

    // Fail-closed SHA-256 verification BEFORE touching CAS or active mods!
    let actual_sha = sha256_file(&part_path).map_err(|e| SyncError::Io(e.to_string()))?;
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part_path);
        let err = SyncError::BlobHashMismatch {
            mod_id: mod_id.to_string(),
            path: rel_path.to_string(),
            expected: expected_sha.to_string(),
            actual: actual_sha,
        };
        emit_event(
            on_event,
            SyncEvent::Error {
                stage: "verify_blob".to_string(),
                message: err.to_string(),
            },
        );
        return Err(err);
    }

    if cas_path.exists() {
        let _ = fs::remove_file(cas_path);
    }
    fs::rename(&part_path, cas_path).map_err(|e| SyncError::Io(e.to_string()))?;

    emit_event(
        on_event,
        SyncEvent::Verified {
            mod_id: mod_id.to_string(),
            path: rel_path.to_string(),
            sha256: expected_sha.to_string(),
            bytes: expected_size,
            cas_hit: false,
        },
    );

    Ok(wire_written)
}

fn materialize_atomic(cas_path: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".{}.{}.stage",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("mod"),
        std::process::id()
    );
    let tmp = parent.join(tmp_name);
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    // Prefer zero-copy hardlink from CAS; fall back to file copy across volumes.
    if fs::hard_link(cas_path, &tmp).is_err() {
        fs::copy(cas_path, &tmp)?;
    }
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&tmp, dst)
}

fn prune_stale_active(active_dir: &Path, keep: &HashSet<PathBuf>) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    prune_walk(active_dir, active_dir, keep, &mut removed)?;
    Ok(removed)
}

fn prune_walk(
    root: &Path,
    dir: &Path,
    keep: &HashSet<PathBuf>,
    removed: &mut Vec<String>,
) -> io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            prune_walk(root, &path, keep, removed)?;
            if fs::read_dir(&path)?.next().is_none() {
                let _ = fs::remove_dir(&path);
            }
        } else if !keep.contains(&path) {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let _ = fs::remove_file(&path);
            removed.push(rel);
        }
    }
    Ok(())
}

fn write_reload_trigger(
    trigger_path: &Path,
    manifest: &ModManifest,
    changed_files: &[String],
    hot_reloadable_changed: bool,
) -> io::Result<()> {
    if let Some(parent) = trigger_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let payload = serde_json::json!({
        "generation": manifest.generation,
        "manifest_sha256": manifest.manifest_sha256,
        "updated_unix_ms": now_ms,
        "hot_reloadable_changed": hot_reloadable_changed,
        "changed_files": changed_files,
    });
    let mut tmp = trigger_path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(serde_json::to_string_pretty(&payload).unwrap().as_bytes())?;
        f.sync_all()?;
    }
    if trigger_path.exists() {
        let _ = fs::remove_file(trigger_path);
    }
    fs::rename(&tmp_path, trigger_path)
}

/// Runs an initial [`sync_once`] and then subscribes to `GET /v1/events` (SSE) with automatic reconnect,
/// re-syncing immediately whenever `manifest_updated` arrives until `stop` becomes `true`.
pub fn sync_watch<FEv, FSync>(
    config: &SyncConfig,
    stop: Arc<AtomicBool>,
    mut on_event: FEv,
    mut on_sync: FSync,
) -> Result<(), SyncError>
where
    FEv: FnMut(SyncEvent),
    FSync: FnMut(SyncSummary),
{
    let initial = sync_once(config, &mut on_event)?;
    on_sync(initial);

    let mut backoff = config.reconnect_backoff;
    let events_url = join_url(&config.server_url, "/v1/events");

    while !stop.load(Ordering::Relaxed) {
        match http_request_stream(
            "GET",
            &events_url,
            &[("Accept", "text/event-stream")],
            Some(Duration::from_millis(200)),
        ) {
            Ok((head, mut reader)) if head.status == 200 => {
                backoff = config.reconnect_backoff;
                let mut current_event = String::new();
                let mut line = String::new();

                while !stop.load(Ordering::Relaxed) {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break, // Server closed stream -> reconnect
                        Ok(_) => {
                            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                            if let Some(ev) = trimmed.strip_prefix("event:") {
                                current_event = ev.trim().to_string();
                            } else if trimmed.is_empty() {
                                if current_event == "manifest_updated" {
                                    match sync_once(config, &mut on_event) {
                                        Ok(summary) => on_sync(summary),
                                        Err(e) => {
                                            emit_event(
                                                &mut on_event,
                                                SyncEvent::Error {
                                                    stage: "sse_resync".to_string(),
                                                    message: e.to_string(),
                                                },
                                            );
                                        }
                                    }
                                }
                                current_event.clear();
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            // Normal read-timeout tick so we check `stop`.
                            continue;
                        }
                        Err(e) => {
                            emit_event(
                                &mut on_event,
                                SyncEvent::Error {
                                    stage: "sse_stream".to_string(),
                                    message: e.to_string(),
                                },
                            );
                            break;
                        }
                    }
                }
            }
            Ok((head, _)) => {
                emit_event(
                    &mut on_event,
                    SyncEvent::Error {
                        stage: "sse_connect".to_string(),
                        message: format!("GET {events_url} returned HTTP {}", head.status),
                    },
                );
            }
            Err(e) => {
                emit_event(
                    &mut on_event,
                    SyncEvent::Error {
                        stage: "sse_connect".to_string(),
                        message: e.to_string(),
                    },
                );
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }
        let step = Duration::from_millis(25);
        let mut waited = Duration::ZERO;
        while waited < backoff && !stop.load(Ordering::Relaxed) {
            thread::sleep(step);
            waited += step;
        }
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }

    Ok(())
}
