// server.rs — Standalone mod sync HTTP server (`GET /v1/manifest.json`, `206` Range `/v1/blob/<sha256>`, live SSE `/v1/events`, `POST /v1/rescan`, directory watcher).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::http::{parse_byte_range, read_http_request, write_simple_response};
use crate::manifest::{dir_metadata_fingerprint, scan_mods_dir, sign_manifest, ModManifest};
use ark_hotreload::{hex_encode, public_key_from_secret};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub mods_dir: PathBuf,
    pub bind: String,
    pub game: String,
    pub watch_interval: Duration,
    pub signing_key: Option<[u8; 32]>,
}

impl ServerConfig {
    pub fn new(mods_dir: impl Into<PathBuf>, bind: impl Into<String>) -> Self {
        Self {
            mods_dir: mods_dir.into(),
            bind: bind.into(),
            game: "asa".to_string(),
            watch_interval: Duration::from_millis(500),
            signing_key: None,
        }
    }
}

/// SSE notification payload pushed on `GET /v1/events` whenever the manifest changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestUpdatedEvent {
    pub generation: u64,
    pub manifest_sha256: String,
    pub updated_unix_ms: u64,
    pub mod_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescanResponse {
    pub changed: bool,
    pub generation: u64,
    pub manifest_sha256: String,
    pub mod_count: usize,
}

/// Dotfile in the mods dir (skipped by the scanner) holding the last published generation.
pub const SERVER_GENERATION_FILE: &str = ".ark-modsync-generation.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedGeneration {
    generation: u64,
    manifest_sha256: String,
}

fn load_persisted_generation(mods_dir: &Path) -> Option<PersistedGeneration> {
    let raw = std::fs::read(mods_dir.join(SERVER_GENERATION_FILE)).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Stamp the final generation, sign (if keyed), and persist the generation for the next restart.
fn finalize_manifest(
    m: &mut ModManifest,
    generation: u64,
    signing_key: Option<&[u8; 32]>,
    mods_dir: &Path,
) {
    m.generation = generation;
    if let Some(sk) = signing_key {
        sign_manifest(m, sk);
    }
    let rec = PersistedGeneration {
        generation,
        manifest_sha256: m.manifest_sha256.clone(),
    };
    let path = mods_dir.join(SERVER_GENERATION_FILE);
    let tmp = mods_dir.join(format!("{SERVER_GENERATION_FILE}.tmp"));
    if std::fs::write(&tmp, serde_json::to_vec(&rec).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

struct ServerState {
    config: ServerConfig,
    manifest: RwLock<ModManifest>,
    blobs: RwLock<HashMap<String, PathBuf>>,
    last_fingerprint: Mutex<String>,
    subscribers: Mutex<Vec<mpsc::Sender<ManifestUpdatedEvent>>>,
    stop: AtomicBool,
}

impl ServerState {
    fn rescan(&self, force_scan: bool) -> Result<RescanResponse, String> {
        let fp = dir_metadata_fingerprint(&self.config.mods_dir).map_err(|e| e.to_string())?;
        if !force_scan {
            let prev_fp = self.last_fingerprint.lock().unwrap().clone();
            if fp == prev_fp {
                let m = self.manifest.read().unwrap();
                return Ok(RescanResponse {
                    changed: false,
                    generation: m.generation,
                    manifest_sha256: m.manifest_sha256.clone(),
                    mod_count: m.mods.len(),
                });
            }
        }

        let current_gen = self.manifest.read().unwrap().generation;
        let current_sha = self.manifest.read().unwrap().manifest_sha256.clone();

        let (mut next_manifest, next_blobs) = scan_mods_dir(
            &self.config.mods_dir,
            &self.config.game,
            current_gen + 1,
            None,
        )
        .map_err(|e| e.to_string())?;

        *self.last_fingerprint.lock().unwrap() = fp;

        if next_manifest.manifest_sha256 == current_sha {
            // Content hashes did not actually change (e.g. mtime-only touch); keep generation steady
            // while refreshing blob path index in case a file moved.
            *self.blobs.write().unwrap() = next_blobs;
            let m = self.manifest.read().unwrap();
            return Ok(RescanResponse {
                changed: false,
                generation: m.generation,
                manifest_sha256: m.manifest_sha256.clone(),
                mod_count: m.mods.len(),
            });
        }

        finalize_manifest(
            &mut next_manifest,
            current_gen + 1,
            self.config.signing_key.as_ref(),
            &self.config.mods_dir,
        );
        let ev = ManifestUpdatedEvent {
            generation: next_manifest.generation,
            manifest_sha256: next_manifest.manifest_sha256.clone(),
            updated_unix_ms: next_manifest.updated_unix_ms,
            mod_count: next_manifest.mods.len(),
        };

        {
            *self.blobs.write().unwrap() = next_blobs;
            *self.manifest.write().unwrap() = next_manifest;
        }

        self.broadcast(ev.clone());

        Ok(RescanResponse {
            changed: true,
            generation: ev.generation,
            manifest_sha256: ev.manifest_sha256,
            mod_count: ev.mod_count,
        })
    }

    fn subscribe(&self) -> mpsc::Receiver<ManifestUpdatedEvent> {
        let (tx, rx) = mpsc::channel();
        self.subscribers.lock().unwrap().push(tx);
        rx
    }

    fn broadcast(&self, ev: ManifestUpdatedEvent) {
        let mut subs = self.subscribers.lock().unwrap();
        subs.retain(|tx| tx.send(ev.clone()).is_ok());
    }
}

/// Running handle for a live `ark-modsync` HTTP + SSE server.
pub struct RunningServer {
    addr: SocketAddr,
    state: Arc<ServerState>,
    accept_thread: Option<JoinHandle<()>>,
    watch_thread: Option<JoinHandle<()>>,
}

impl RunningServer {
    /// Starts the mod sync server on `config.bind` (supports `127.0.0.1:0` ephemeral port).
    pub fn start(config: ServerConfig) -> io::Result<Self> {
        let (mut initial_manifest, initial_blobs) =
            scan_mods_dir(&config.mods_dir, &config.game, 1, None)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        // Generations only ever go up, across restarts too (clients reject signed downgrades).
        let generation = match load_persisted_generation(&config.mods_dir) {
            Some(p) if p.manifest_sha256 == initial_manifest.manifest_sha256 => p.generation.max(1),
            Some(p) => p.generation + 1,
            None => 1,
        };
        finalize_manifest(
            &mut initial_manifest,
            generation,
            config.signing_key.as_ref(),
            &config.mods_dir,
        );

        let initial_fp = dir_metadata_fingerprint(&config.mods_dir)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

        let listener = TcpListener::bind(&config.bind)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let state = Arc::new(ServerState {
            config,
            manifest: RwLock::new(initial_manifest),
            blobs: RwLock::new(initial_blobs),
            last_fingerprint: Mutex::new(initial_fp),
            subscribers: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        });

        let accept_state = Arc::clone(&state);
        let accept_thread = thread::Builder::new()
            .name("ark-modsync-accept".to_string())
            .spawn(move || accept_loop(listener, accept_state))?;

        let watch_state = Arc::clone(&state);
        let watch_thread = thread::Builder::new()
            .name("ark-modsync-watch".to_string())
            .spawn(move || watch_loop(watch_state))?;

        Ok(Self {
            addr,
            state,
            accept_thread: Some(accept_thread),
            watch_thread: Some(watch_thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn current_manifest(&self) -> ModManifest {
        self.state.manifest.read().unwrap().clone()
    }

    pub fn rescan_now(&self) -> Result<RescanResponse, String> {
        self.state.rescan(true)
    }

    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        // Drop all SSE subscriber senders so SSE handler threads exit promptly.
        self.state.subscribers.lock().unwrap().clear();
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.watch_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn accept_loop(listener: TcpListener, state: Arc<ServerState>) {
    while !state.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let st = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("ark-modsync-conn".to_string())
                    .spawn(move || handle_connection(stream, st));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                if state.stop.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn watch_loop(state: Arc<ServerState>) {
    let interval = state.config.watch_interval;
    let step = interval.min(Duration::from_millis(25)).max(Duration::from_millis(5));
    let mut elapsed = Duration::ZERO;
    while !state.stop.load(Ordering::Relaxed) {
        thread::sleep(step);
        elapsed += step;
        if elapsed >= interval {
            elapsed = Duration::ZERO;
            let _ = state.rescan(false);
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: Arc<ServerState>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let Ok(Some(req)) = read_http_request(&mut stream) else {
        return;
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/health") => {
            let m = state.manifest.read().unwrap();
            let body = serde_json::json!({
                "ok": true,
                "game": m.game,
                "schema_version": m.schema_version,
                "generation": m.generation,
                "manifest_sha256": m.manifest_sha256,
                "updated_unix_ms": m.updated_unix_ms,
                "mods": m.mods.len(),
                "signed": m.signature.is_some(),
                "public_key": state.config.signing_key.as_ref().map(|sk| hex_encode(&public_key_from_secret(sk))),
            })
            .to_string();
            let _ = write_simple_response(
                &mut stream,
                200,
                "OK",
                "application/json",
                body.as_bytes(),
            );
        }
        ("GET", "/v1/manifest.json") => {
            let m = state.manifest.read().unwrap().clone();
            match serde_json::to_vec(&m) {
                Ok(body) => {
                    let _ = write_simple_response(
                        &mut stream,
                        200,
                        "OK",
                        "application/json",
                        &body,
                    );
                }
                Err(e) => {
                    let _ = write_simple_response(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        "text/plain",
                        e.to_string().as_bytes(),
                    );
                }
            }
        }
        ("POST", "/v1/rescan") => match state.rescan(true) {
            Ok(resp) => {
                let body = serde_json::to_vec(&resp).unwrap_or_default();
                let _ = write_simple_response(
                    &mut stream,
                    200,
                    "OK",
                    "application/json",
                    &body,
                );
            }
            Err(e) => {
                let _ = write_simple_response(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    "text/plain",
                    e.as_bytes(),
                );
            }
        },
        ("GET", "/v1/events") => {
            handle_sse_stream(&mut stream, &state);
        }
        ("GET", p) if p.starts_with("/v1/blob/") => {
            let sha = &p["/v1/blob/".len()..];
            handle_blob_request(&mut stream, &state, sha, req.headers.get("range").map(|s| s.as_str()));
        }
        _ => {
            let _ = write_simple_response(
                &mut stream,
                404,
                "Not Found",
                "text/plain",
                b"not found",
            );
        }
    }
}

fn handle_blob_request(
    stream: &mut TcpStream,
    state: &ServerState,
    sha: &str,
    range_header: Option<&str>,
) {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        let _ = write_simple_response(stream, 400, "Bad Request", "text/plain", b"invalid sha256");
        return;
    }
    let key = sha.to_ascii_lowercase();
    let Some(path) = state.blobs.read().unwrap().get(&key).cloned() else {
        let _ = write_simple_response(stream, 404, "Not Found", "text/plain", b"blob not found");
        return;
    };

    let Ok(mut file) = File::open(&path) else {
        let _ = write_simple_response(stream, 404, "Not Found", "text/plain", b"blob unreadable");
        return;
    };
    let Ok(meta) = file.metadata() else {
        let _ = write_simple_response(stream, 500, "Internal Server Error", "text/plain", b"stat failed");
        return;
    };
    let total_len = meta.len();

    let (status_line, start, length, content_range) = match range_header {
        Some(hdr) => match parse_byte_range(hdr, total_len) {
            Some(Ok(r)) => {
                let len = r.end_inclusive - r.start + 1;
                (
                    "HTTP/1.1 206 Partial Content",
                    r.start,
                    len,
                    Some(format!("bytes {}-{}/{total_len}", r.start, r.end_inclusive)),
                )
            }
            Some(Err(())) => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                return;
            }
            None => ("HTTP/1.1 200 OK", 0, total_len, None),
        },
        None => ("HTTP/1.1 200 OK", 0, total_len, None),
    };

    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        let _ = write_simple_response(stream, 500, "Internal Server Error", "text/plain", b"seek failed");
        return;
    }

    let mut head = format!(
        "{status_line}\r\n\
         Content-Type: application/octet-stream\r\n\
         Accept-Ranges: bytes\r\n\
         ETag: \"{key}\"\r\n\
         Content-Length: {length}\r\n"
    );
    if let Some(cr) = content_range {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");

    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }

    let mut remaining = length;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    return;
                }
                remaining -= n as u64;
            }
            Err(_) => return,
        }
    }
    let _ = stream.flush();
}

fn handle_sse_stream(stream: &mut TcpStream, state: &ServerState) {
    let rx = state.subscribe();
    let gen = state.manifest.read().unwrap().generation;

    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream\r\n\
         Cache-Control: no-cache\r\n\
         Connection: keep-alive\r\n\
         X-Accel-Buffering: no\r\n\r\n\
         : connected gen={gen}\n\n"
    );
    if stream.write_all(head.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let mut ticks_since_keepalive = 0u32;
    while !state.stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(ev) => {
                ticks_since_keepalive = 0;
                let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                let msg = format!("event: manifest_updated\ndata: {data}\n\n");
                if stream.write_all(msg.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                ticks_since_keepalive += 1;
                if ticks_since_keepalive >= 60 {
                    ticks_since_keepalive = 0;
                    if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                        break;
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
