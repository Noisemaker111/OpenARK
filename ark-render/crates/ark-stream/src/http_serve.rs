//! Production read-only HTTP/1.1 origin behind `ark-stream serve --http-bind` (port `8792` on the
//! bare-metal box) and the static R2-parity mirror used by tests (`HttpServeConfig::static_mirror`).
//!
//! Routes (GET + HEAD, keep-alive, bounded memory):
//! - `/<rel-path>`: `Accept-Ranges: bytes`, single `Range` (`a-b`, `a-`, `-n`) -> `206`, `416` when
//!   unsatisfiable, strong `ETag` (`size-mtime`), `If-None-Match` -> `304`, `If-Range`; whole-object
//!   `Accept-Encoding: zstd` -> `Content-Encoding: zstd` for objects up to `zstd_whole_max_bytes`.
//!   Bodies stream through a fixed 128 KiB buffer, never a whole-file allocation.
//! - `/catalog.bin.zst`: Zstd file table, `ETag` = its SHA-256 (also on every response as
//!   `X-Ark-Catalog-Sha256`).
//! - `/v1/blocks/<fp:016x>/<file_id>/<first>-<last>`: chunked stream of `ChunkEnvelope`s, one per
//!   64 KiB block, Zstd-compressed once and kept in a bounded server block cache; `409` when the
//!   catalog fingerprint changed so clients fall back to plain `Range`.
//! - `/v1/prefetch-plan?path=&map=&x=&y=&vx=&vy=&horizon_ms=&max=&budget_mb=`: JSON lookahead plan
//!   (`prefetch.rs`).
//! - `/healthz`, `/metrics`: JSON (active conns, cache hits, bytes, p50/p95/p99 service latency,
//!   per-map request/byte breakdown, texwire envelope ratio).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::chunker::{zstd_compress_bytes, DEFAULT_ZSTD_LEVEL};
use crate::maps::{classify_virtual_path, VirtualAssetBucket, ALL_13_MAPS};
use crate::origin::{
    block_key, catalog_fingerprint, encode_file_table, OriginIndex, ServerBlockCache, ServerCachedBlock,
    ORIGIN_BLOCK_SIZE,
};
use crate::pack::OriginPack;
use crate::prefetch::{parse_prefetch_query, PrefetchIndex};
use crate::texwire_meta::{
    compress_block_with, ChunkEnvelope, TexWireMeta, WireCodec, CHUNK_ENVELOPE_MAGIC, CHUNK_ENVELOPE_VERSION,
};

pub const SERVER_NAME: &str = concat!("ark-stream/", env!("CARGO_PKG_VERSION"));
/// Default production port (`ark-stream-origin.service`), clear of the 6 ASE maps, ASA `:7877`/`:8790`
/// and `ark-panel` `:8080`.
pub const DEFAULT_HTTP_PORT: u16 = 8792;
const MAX_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_TIMEOUT: Duration = Duration::from_millis(250);
const STREAM_BUF_BYTES: usize = 128 * 1024;
const WORKER_STACK_BYTES: usize = 256 * 1024;

/// Per-map/bucket accounting: 13 official maps then 5 catch-all buckets.
pub const N_BUCKETS: usize = ALL_13_MAPS.len() + 5;
const B_PRIMAL: u8 = ALL_13_MAPS.len() as u8;
const B_MODS: u8 = B_PRIMAL + 1;
const B_SHARED: u8 = B_PRIMAL + 2;
const B_ENGINE: u8 = B_PRIMAL + 3;
const B_UNMAPPED: u8 = B_PRIMAL + 4;

pub fn bucket_name(b: usize) -> &'static str {
    if b < ALL_13_MAPS.len() {
        return ALL_13_MAPS[b].key;
    }
    match b as u8 {
        B_PRIMAL => "primalearth",
        B_MODS => "workshop_mods",
        B_SHARED => "shared",
        B_ENGINE => "engine",
        _ => "unmapped",
    }
}

fn bucket_of_path(lower: &str) -> u8 {
    match classify_virtual_path(lower) {
        VirtualAssetBucket::Map(k) => ALL_13_MAPS.iter().position(|m| m.key == k).map_or(B_UNMAPPED, |i| i as u8),
        VirtualAssetBucket::PrimalEarth => B_PRIMAL,
        VirtualAssetBucket::WorkshopMod(_) => B_MODS,
        VirtualAssetBucket::SharedContent => B_SHARED,
        VirtualAssetBucket::EngineAssets => B_ENGINE,
        VirtualAssetBucket::Unmapped => B_UNMAPPED,
    }
}

// ---------------------------------------------------------------------------
// Fixed-memory latency histogram (log-linear, 8 sub-buckets per power of two, <=12.5% error)
// ---------------------------------------------------------------------------

const LAT_BUCKETS: usize = 16 + 8 * 40;

pub struct LatencyHistogram {
    counts: Box<[AtomicU64]>,
    total: AtomicU64,
    sum_us: AtomicU64,
    max_us: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            counts: (0..LAT_BUCKETS).map(|_| AtomicU64::new(0)).collect(),
            total: AtomicU64::new(0),
            sum_us: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
        }
    }
}

fn lat_bucket(us: u64) -> usize {
    if us < 16 {
        return us as usize;
    }
    let e = 63 - us.leading_zeros() as usize;
    let m = ((us >> (e - 3)) & 7) as usize;
    (16 + (e - 4) * 8 + m).min(LAT_BUCKETS - 1)
}

fn lat_bucket_upper(i: usize) -> u64 {
    if i < 16 {
        return i as u64;
    }
    let e = (i - 16) / 8 + 4;
    let m = ((i - 16) % 8) as u64;
    ((9 + m) << (e - 3)) - 1
}

impl LatencyHistogram {
    pub fn record(&self, us: u64) {
        self.counts[lat_bucket(us)].fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(us, Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
    }

    /// Upper bound of the bucket holding the `p`-quantile (`0.0..=1.0`), clamped to the true max.
    pub fn percentile_us(&self, p: f64) -> u64 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0;
        }
        let target = ((total as f64) * p).ceil().max(1.0) as u64;
        let mut acc = 0u64;
        for (i, c) in self.counts.iter().enumerate() {
            acc += c.load(Ordering::Relaxed);
            if acc >= target {
                return lat_bucket_upper(i).min(self.max_us.load(Ordering::Relaxed));
            }
        }
        self.max_us.load(Ordering::Relaxed)
    }

    pub fn count(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn mean_us(&self) -> f64 {
        let n = self.count();
        if n == 0 { 0.0 } else { self.sum_us.load(Ordering::Relaxed) as f64 / n as f64 }
    }

    pub fn max_us(&self) -> u64 {
        self.max_us.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------------------
// Config, stats, shared state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct HttpServeConfig {
    /// Hard cap on concurrent connections (each costs <= ~200 KiB incl. its 256 KiB-stack thread budget).
    pub max_conns: usize,
    pub idle_timeout: Duration,
    /// Bytes of compressed blocks kept hot for `/v1/blocks` (`0` = compress every request).
    pub block_cache_bytes: usize,
    /// Serve `/v1/blocks` and advertise `"blocks":"v1"` in `/healthz` (off = pure static R2 mirror).
    pub advertise_blocks: bool,
    pub block_codec: WireCodec,
    pub max_blocks_per_request: u32,
    /// Whole-object `Content-Encoding: zstd` cap (`0` disables on-the-fly Zstd for plain GETs).
    pub zstd_whole_max_bytes: u64,
    /// Directory of pre-encoded `ark-texwire` objects: `<dir>/<rel_path>.arkc` overrides `<rel_path>`.
    pub envelope_dir: Option<PathBuf>,
    /// Pre-compressed origin pack built by `ark-stream pack-origin` (zero-CPU `/v1/blocks` serving).
    pub pack_dir: Option<PathBuf>,
}

impl Default for HttpServeConfig {
    fn default() -> Self {
        Self {
            max_conns: 512,
            idle_timeout: Duration::from_secs(30),
            block_cache_bytes: 256 * 1024 * 1024,
            advertise_blocks: true,
            block_codec: WireCodec::Zstd,
            max_blocks_per_request: 64,
            zstd_whole_max_bytes: 8 * 1024 * 1024,
            envelope_dir: None,
            pack_dir: None,
        }
    }
}

impl HttpServeConfig {
    /// Behaves like a static object store (Cloudflare R2): files, Range, catalog, health only.
    pub fn static_mirror() -> Self {
        Self {
            block_cache_bytes: 0,
            advertise_blocks: false,
            zstd_whole_max_bytes: 0,
            ..Self::default()
        }
    }
}

#[derive(Default)]
pub struct HttpServeStats {
    pub conns_total: AtomicU64,
    pub conns_active: AtomicUsize,
    pub conns_peak: AtomicUsize,
    pub conns_rejected: AtomicU64,
    pub requests: AtomicU64,
    pub head_requests: AtomicU64,
    pub catalog_requests: AtomicU64,
    pub range_206_requests: AtomicU64,
    pub full_200_requests: AtomicU64,
    pub not_modified_304: AtomicU64,
    pub range_416: AtomicU64,
    pub client_errors_4xx: AtomicU64,
    pub server_errors_5xx: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub blocks_requests: AtomicU64,
    pub blocks_served: AtomicU64,
    pub block_cache_hits: AtomicU64,
    pub block_cache_misses: AtomicU64,
    pub pack_hits: AtomicU64,
    pub pack_bytes: AtomicU64,
    pub blocks_raw_bytes: AtomicU64,
    pub blocks_wire_bytes: AtomicU64,
    pub zstd_responses: AtomicU64,
    pub zstd_raw_bytes: AtomicU64,
    pub zstd_wire_bytes: AtomicU64,
    pub envelope_responses: AtomicU64,
    pub envelope_raw_bytes: AtomicU64,
    pub envelope_wire_bytes: AtomicU64,
    pub prefetch_plans: AtomicU64,
    pub prefetch_items: AtomicU64,
    pub bucket_requests: [AtomicU64; N_BUCKETS],
    pub bucket_bytes: [AtomicU64; N_BUCKETS],
    pub latency: LatencyHistogram,
}

impl HttpServeStats {
    fn add_bucket(&self, b: u8, bytes: u64) {
        let i = (b as usize).min(N_BUCKETS - 1);
        self.bucket_requests[i].fetch_add(1, Ordering::Relaxed);
        self.bucket_bytes[i].fetch_add(bytes, Ordering::Relaxed);
    }
}

#[derive(Clone)]
enum EnvelopeSrc {
    Mem { encoded: Arc<Vec<u8>>, codec: WireCodec, texwire: Option<TexWireMeta>, raw_len: u32 },
    Disk { path: PathBuf, codec: WireCodec, texwire: Option<TexWireMeta>, raw_len: u32, len: u64 },
}

impl EnvelopeSrc {
    fn codec(&self) -> WireCodec {
        match self {
            Self::Mem { codec, .. } | Self::Disk { codec, .. } => *codec,
        }
    }
    fn texwire(&self) -> Option<&TexWireMeta> {
        match self {
            Self::Mem { texwire, .. } | Self::Disk { texwire, .. } => texwire.as_ref(),
        }
    }
    fn raw_len(&self) -> u32 {
        match self {
            Self::Mem { raw_len, .. } | Self::Disk { raw_len, .. } => *raw_len,
        }
    }
}

struct Shared {
    index: Arc<OriginIndex>,
    cfg: HttpServeConfig,
    by_lower: HashMap<String, u32>,
    bucket_of: Vec<u8>,
    envelopes: HashMap<u32, EnvelopeSrc>,
    pack: Option<Arc<OriginPack>>,
    prefetch: PrefetchIndex,
    catalog_zstd: Vec<u8>,
    catalog_raw_len: usize,
    catalog_sha256: String,
    catalog_fp: u64,
    block_cache: Mutex<ServerBlockCache>,
    stats: Arc<HttpServeStats>,
    shutdown: AtomicBool,
    started: Instant,
    drained: (Mutex<()>, Condvar),
}

fn hex32(h: &[u8]) -> String {
    let mut s = String::with_capacity(h.len() * 2);
    for b in h {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Walks `dir` for `<rel_path>.arkc` envelope objects matching catalog entries (headers only).
fn scan_envelope_dir(dir: &Path, by_lower: &HashMap<String, u32>) -> io::Result<HashMap<u32, EnvelopeSrc>> {
    let mut out = HashMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d)?.flatten() {
            let p = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
                continue;
            }
            let Ok(rel) = p.strip_prefix(dir) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            let Some(target) = rel.strip_suffix(".arkc") else { continue };
            let Some(&fid) = by_lower.get(target) else { continue };
            let mut head = [0u8; ChunkEnvelope::FIXED_HEADER_LEN + TexWireMeta::COMPACT_LEN];
            let mut f = File::open(&p)?;
            let n = f.read(&mut head)?;
            let Ok((codec, raw_len, texwire, hdr_len, wire_len)) = ChunkEnvelope::decode_header(&head[..n]) else {
                continue;
            };
            let len = entry.metadata()?.len();
            if len < (hdr_len + wire_len) as u64 {
                continue;
            }
            out.insert(fid, EnvelopeSrc::Disk { path: p, codec, texwire, raw_len, len: (hdr_len + wire_len) as u64 });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Handle
// ---------------------------------------------------------------------------

pub struct HttpServeHandle {
    pub addr: SocketAddr,
    pub url: String,
    pub stats: Arc<HttpServeStats>,
    pub file_count: usize,
    pub envelope_count: usize,
    pub catalog_sha256: String,
    pub catalog_fingerprint: u64,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl HttpServeHandle {
    pub fn start(index: Arc<OriginIndex>, bind_addr: &str, cfg: HttpServeConfig) -> io::Result<Self> {
        Self::start_with_envelopes(index, bind_addr, cfg, HashMap::new())
    }

    /// Starts the server; `envelopes` are in-memory `ChunkEnvelope` overrides keyed by lowercase
    /// `rel_path` (merged over `cfg.envelope_dir`).
    pub fn start_with_envelopes(
        index: Arc<OriginIndex>,
        bind_addr: &str,
        cfg: HttpServeConfig,
        envelopes: HashMap<String, ChunkEnvelope>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;

        let table_raw = encode_file_table(&index.files)?;
        let catalog_zstd = zstd_compress_bytes(&table_raw, DEFAULT_ZSTD_LEVEL)?;
        let catalog_sha256 = hex32(&Sha256::digest(&catalog_zstd));
        let catalog_fp = catalog_fingerprint(&index.files);

        let mut by_lower = HashMap::with_capacity(index.files.len());
        let mut bucket_of = Vec::with_capacity(index.files.len());
        for f in &index.files {
            by_lower.insert(f.lower_path.clone(), f.file_id);
            bucket_of.push(bucket_of_path(&f.lower_path));
        }
        let pack = match &cfg.pack_dir {
            Some(d) => Some(Arc::new(OriginPack::open(d, catalog_fp)?)),
            None => None,
        };
        let effective_env_dir = cfg
            .envelope_dir
            .clone()
            .or_else(|| pack.as_ref().and_then(|p| p.envelopes_dir.clone()));
        let mut env_map = match &effective_env_dir {
            Some(d) => scan_envelope_dir(d, &by_lower)?,
            None => HashMap::new(),
        };
        for (k, e) in envelopes {
            if let Some(&fid) = by_lower.get(&k.to_ascii_lowercase()) {
                env_map.insert(
                    fid,
                    EnvelopeSrc::Mem { encoded: Arc::new(e.encode()), codec: e.codec, texwire: e.texwire, raw_len: e.raw_len },
                );
            }
        }
        let envelope_count = env_map.len();
        let prefetch = PrefetchIndex::build(&index.files);
        let stats = Arc::new(HttpServeStats::default());
        let shared = Arc::new(Shared {
            block_cache: Mutex::new(ServerBlockCache::new(cfg.block_cache_bytes)),
            index: Arc::clone(&index),
            cfg,
            by_lower,
            bucket_of,
            envelopes: env_map,
            pack,
            prefetch,
            catalog_raw_len: table_raw.len(),
            catalog_zstd,
            catalog_sha256: catalog_sha256.clone(),
            catalog_fp,
            stats: Arc::clone(&stats),
            shutdown: AtomicBool::new(false),
            started: Instant::now(),
            drained: (Mutex::new(()), Condvar::new()),
        });

        let sh = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("ark-http-accept".into())
            .spawn(move || accept_loop(listener, sh))?;

        Ok(Self {
            addr,
            url: format!("http://{addr}"),
            stats,
            file_count: index.files.len(),
            envelope_count,
            catalog_sha256,
            catalog_fingerprint: catalog_fp,
            shared,
            join: Some(join),
        })
    }

    pub fn metrics_json(&self) -> serde_json::Value {
        metrics_value(&self.shared)
    }

    pub fn stop(&mut self) {
        if self.join.is_none() {
            return;
        }
        self.shared.shutdown.store(true, Ordering::Release);
        let mut wake = self.addr;
        if wake.ip().is_unspecified() {
            wake.set_ip(if wake.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        // Workers notice shutdown within one POLL_TIMEOUT; wait for them on the drain condvar.
        let (lock, cv) = &self.shared.drained;
        let mut g = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.shared.stats.conns_active.load(Ordering::Acquire) > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            g = cv.wait_timeout(g, deadline - now).unwrap().0;
        }
    }
}

impl Drop for HttpServeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ConnGuard(Arc<Shared>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.stats.conns_active.fetch_sub(1, Ordering::AcqRel);
        let _g = self.0.drained.0.lock();
        self.0.drained.1.notify_all();
    }
}

fn accept_loop(listener: TcpListener, sh: Arc<Shared>) {
    for conn in listener.incoming() {
        if sh.shutdown.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = conn else { continue };
        let _ = stream.set_nodelay(true);
        let active = sh.stats.conns_active.fetch_add(1, Ordering::AcqRel) + 1;
        if active > sh.cfg.max_conns {
            sh.stats.conns_active.fetch_sub(1, Ordering::AcqRel);
            sh.stats.conns_rejected.fetch_add(1, Ordering::Relaxed);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        sh.stats.conns_total.fetch_add(1, Ordering::Relaxed);
        sh.stats.conns_peak.fetch_max(active, Ordering::Relaxed);
        let guard = ConnGuard(Arc::clone(&sh));
        let spawned = thread::Builder::new()
            .name("ark-http-conn".into())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                let g = guard;
                let _ = serve_conn(stream, &g.0);
            });
        if spawned.is_err() {
            sh.stats.server_errors_5xx.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// Request parsing
// ---------------------------------------------------------------------------

/// Reads one CRLF/LF-terminated line (without terminator) under a byte cap and deadline.
/// Returns `Ok(false)` on clean EOF, idle deadline, or shutdown before a full line.
fn read_line_bounded<R: BufRead>(
    r: &mut R,
    out: &mut Vec<u8>,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> io::Result<bool> {
    out.clear();
    loop {
        let (found, used) = {
            let buf = match r.fill_buf() {
                Ok(b) => b,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {
                    if shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Ok(false);
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            if buf.is_empty() {
                return Ok(false);
            }
            match buf.iter().position(|&b| b == b'\n') {
                Some(pos) => {
                    out.extend_from_slice(&buf[..pos]);
                    (true, pos + 1)
                }
                None => {
                    out.extend_from_slice(buf);
                    (false, buf.len())
                }
            }
        };
        r.consume(used);
        if out.len() > MAX_LINE_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP line too long"));
        }
        if found {
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(true);
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Request {
    pub method: String,
    pub target: String,
    pub http10: bool,
    pub range: Option<String>,
    pub if_none_match: Option<String>,
    pub if_range: Option<String>,
    pub accept_zstd: bool,
    pub close: bool,
}

/// Parses a request line + headers (pure; `lines` exclude terminators, stop at the blank line).
pub(crate) fn parse_request<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<Request> {
    let mut it = lines.into_iter();
    let req_line = it.next()?;
    let mut parts = req_line.split_ascii_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next().unwrap_or("HTTP/1.0");
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let http10 = version == "HTTP/1.0";
    let mut req = Request { method, target, http10, close: http10, ..Default::default() };
    for line in it {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        let k = k.trim();
        if k.eq_ignore_ascii_case("range") {
            req.range = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("if-none-match") {
            req.if_none_match = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("if-range") {
            req.if_range = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("accept-encoding") {
            req.accept_zstd = v.split(',').any(|e| {
                let mut p = e.split(';');
                let name = p.next().unwrap_or("").trim();
                let q0 = p.any(|q| q.trim().replace(' ', "") == "q=0");
                name.eq_ignore_ascii_case("zstd") && !q0
            });
        } else if k.eq_ignore_ascii_case("connection") {
            let lv = v.to_ascii_lowercase();
            if lv.contains("close") {
                req.close = true;
            } else if lv.contains("keep-alive") {
                req.close = false;
            }
        }
    }
    Some(req)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RangeSpec {
    /// Inclusive `(start, end)`.
    Satisfiable(u64, u64),
    Unsatisfiable,
    /// Malformed or multi-range: serve the full representation (RFC 9110 permits ignoring Range).
    Ignore,
}

/// RFC 9110 single byte-range parser: `bytes=a-b`, `bytes=a-`, `bytes=-n`.
pub(crate) fn parse_range(header: &str, total: u64) -> RangeSpec {
    let Some(spec) = header.trim().strip_prefix("bytes=") else { return RangeSpec::Ignore };
    if spec.contains(',') {
        return RangeSpec::Ignore;
    }
    let Some((a, b)) = spec.split_once('-') else { return RangeSpec::Ignore };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let Ok(n) = b.parse::<u64>() else { return RangeSpec::Ignore };
        if n == 0 || total == 0 {
            return RangeSpec::Unsatisfiable;
        }
        return RangeSpec::Satisfiable(total.saturating_sub(n), total - 1);
    }
    let Ok(start) = a.parse::<u64>() else { return RangeSpec::Ignore };
    let end = if b.is_empty() {
        u64::MAX
    } else {
        match b.parse::<u64>() {
            Ok(e) if e >= start => e,
            _ => return RangeSpec::Ignore,
        }
    };
    if start >= total {
        return RangeSpec::Unsatisfiable;
    }
    RangeSpec::Satisfiable(start, end.min(total - 1))
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn etag_matches(header: &str, etag: &str) -> bool {
    header.split(',').any(|t| {
        let t = t.trim();
        t == "*" || t == etag || t.strip_prefix("W/") == Some(etag)
    })
}

// ---------------------------------------------------------------------------
// Connection loop & routing
// ---------------------------------------------------------------------------

/// Writes one HTTP chunked frame `<hex>\r\n<envelope>\r\n` for a `/v1/blocks` block (texwire
/// always `None` on this path, so flags = 0) straight to `w`: the chunk-size line and the 16-byte
/// envelope header are built in a stack buffer and the payload is written in place, avoiding the
/// old staging `Vec` that copied every wire payload (up to one 64 KiB block) before the socket
/// copy. Returns the frame length (envelope header + payload), matching the previous accounting.
/// Byte-identical to `write!(w, "{:x}\r\n", frame.len())` + `encode_parts_into(.., None, wire)` +
/// `"\r\n"` (parity-pinned by `block_chunk_writes_byte_identical_envelope` in tests).
fn write_block_chunk<W: Write>(w: &mut W, codec: WireCodec, raw_len: u32, wire: &[u8]) -> io::Result<usize> {
    let frame_len = ChunkEnvelope::FIXED_HEADER_LEN + wire.len();
    // Stack buffer: lower-hex frame length (<= 16 digits) + CRLF + 16-byte envelope header.
    let mut hdr = [0u8; 16 + 2 + ChunkEnvelope::FIXED_HEADER_LEN];
    let mut pos = 0usize;
    let mut digits = [0u8; 16];
    let mut nd = 0usize;
    let mut v = frame_len;
    loop {
        digits[nd] = b"0123456789abcdef"[v & 0xf];
        nd += 1;
        v >>= 4;
        if v == 0 {
            break;
        }
    }
    while nd > 0 {
        nd -= 1;
        hdr[pos] = digits[nd];
        pos += 1;
    }
    hdr[pos] = b'\r';
    hdr[pos + 1] = b'\n';
    pos += 2;
    hdr[pos..pos + 4].copy_from_slice(&CHUNK_ENVELOPE_MAGIC);
    pos += 4;
    hdr[pos] = CHUNK_ENVELOPE_VERSION;
    hdr[pos + 1] = codec as u8;
    hdr[pos + 2] = 0; // flags: no texwire metadata on the blocks path
    hdr[pos + 3] = 0; // reserved
    pos += 4;
    hdr[pos..pos + 4].copy_from_slice(&raw_len.to_le_bytes());
    pos += 4;
    hdr[pos..pos + 4].copy_from_slice(&(wire.len() as u32).to_le_bytes());
    pos += 4;
    w.write_all(&hdr[..pos])?;
    w.write_all(wire)?;
    w.write_all(b"\r\n")?;
    Ok(frame_len)
}

struct Conn<'a> {
    sh: &'a Shared,
    w: BufWriter<TcpStream>,
    file: Option<(u32, File)>,
    buf: Vec<u8>,
}

fn serve_conn(stream: TcpStream, sh: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(POLL_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut r = BufReader::with_capacity(16 * 1024, stream.try_clone()?);
    let mut conn = Conn { sh, w: BufWriter::with_capacity(16 * 1024, stream), file: None, buf: Vec::new() };
    let mut line = Vec::with_capacity(256);
    let mut header_lines: Vec<String> = Vec::with_capacity(16);
    loop {
        if !read_line_bounded(&mut r, &mut line, Instant::now() + sh.cfg.idle_timeout, &sh.shutdown)? {
            return Ok(());
        }
        if line.is_empty() {
            continue; // tolerate stray CRLF between pipelined requests
        }
        header_lines.clear();
        header_lines.push(String::from_utf8_lossy(&line).into_owned());
        let hdr_deadline = Instant::now() + HEADER_TIMEOUT;
        loop {
            if !read_line_bounded(&mut r, &mut line, hdr_deadline, &sh.shutdown)? {
                return Ok(());
            }
            if line.is_empty() {
                break;
            }
            if header_lines.len() > MAX_HEADERS {
                conn.simple(431, "Request Header Fields Too Large", true)?;
                return Ok(());
            }
            header_lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        let t0 = Instant::now();
        sh.stats.requests.fetch_add(1, Ordering::Relaxed);
        let Some(req) = parse_request(header_lines.iter().map(String::as_str)) else {
            conn.simple(400, "Bad Request", true)?;
            return Ok(());
        };
        let keep = conn.route(&req)?;
        conn.w.flush()?;
        sh.stats.latency.record(t0.elapsed().as_micros() as u64);
        if !keep || req.close || sh.shutdown.load(Ordering::Acquire) {
            return Ok(());
        }
    }
}

impl Conn<'_> {
    fn head(&mut self, status: u16, reason: &str, len: Option<u64>, close: bool, extra: &str) -> io::Result<()> {
        if status >= 500 {
            self.sh.stats.server_errors_5xx.fetch_add(1, Ordering::Relaxed);
        } else if status >= 400 {
            self.sh.stats.client_errors_4xx.fetch_add(1, Ordering::Relaxed);
        }
        write!(
            self.w,
            "HTTP/1.1 {status} {reason}\r\nServer: {SERVER_NAME}\r\nX-Ark-Catalog-Sha256: {}\r\nConnection: {}\r\n{extra}",
            self.sh.catalog_sha256,
            if close { "close" } else { "keep-alive" },
        )?;
        if let Some(n) = len {
            write!(self.w, "Content-Length: {n}\r\n")?;
        }
        self.w.write_all(b"\r\n")
    }

    fn simple(&mut self, status: u16, reason: &str, close: bool) -> io::Result<()> {
        self.head(status, reason, Some(0), close, "")?;
        self.w.flush()
    }

    fn body(&mut self, is_head: bool, bytes: &[u8]) -> io::Result<()> {
        if !is_head {
            self.w.write_all(bytes)?;
            self.sh.stats.bytes_sent.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    fn json(&mut self, is_head: bool, close: bool, v: &serde_json::Value) -> io::Result<()> {
        let body = serde_json::to_vec(v).unwrap_or_default();
        self.head(200, "OK", Some(body.len() as u64), close, "Content-Type: application/json\r\nCache-Control: no-store\r\n")?;
        self.body(is_head, &body)
    }

    /// Returns `Ok(false)` when the connection must close after this response.
    fn route(&mut self, req: &Request) -> io::Result<bool> {
        let is_head = req.method == "HEAD";
        if is_head {
            self.sh.stats.head_requests.fetch_add(1, Ordering::Relaxed);
        } else if req.method != "GET" {
            self.head(405, "Method Not Allowed", Some(0), true, "Allow: GET, HEAD\r\n")?;
            return Ok(false);
        }
        let (path_raw, query) = req.target.split_once('?').unwrap_or((req.target.as_str(), ""));
        let decoded = percent_decode(path_raw);
        let rel = decoded.trim_start_matches('/');
        let lower = rel.to_ascii_lowercase();
        let close = req.close;
        match lower.as_str() {
            "healthz" => {
                let v = health_value(self.sh);
                self.json(is_head, close, &v)?;
            }
            "metrics" => {
                let v = metrics_value(self.sh);
                self.json(is_head, close, &v)?;
            }
            "catalog.bin.zst" => self.serve_catalog(req, is_head)?,
            "v1/prefetch-plan" => {
                let q = parse_prefetch_query(query);
                let plan = self.sh.prefetch.plan(&self.sh.index.files, &self.sh.by_lower, &q);
                self.sh.stats.prefetch_plans.fetch_add(1, Ordering::Relaxed);
                self.sh.stats.prefetch_items.fetch_add(plan.items.len() as u64, Ordering::Relaxed);
                let v = serde_json::to_value(&plan).unwrap_or_default();
                self.json(is_head, close, &v)?;
            }
            _ if lower.starts_with("v1/blocks/") => return self.serve_blocks(&lower["v1/blocks/".len()..], is_head, close),
            _ => match self.sh.by_lower.get(&lower).copied() {
                Some(fid) => return self.serve_file(fid, req, is_head),
                None => self.simple(404, "Not Found", close)?,
            },
        }
        Ok(true)
    }

    fn serve_catalog(&mut self, req: &Request, is_head: bool) -> io::Result<()> {
        self.sh.stats.catalog_requests.fetch_add(1, Ordering::Relaxed);
        let etag = format!("\"{}\"", self.sh.catalog_sha256);
        if req.if_none_match.as_deref().is_some_and(|h| etag_matches(h, &etag)) {
            self.sh.stats.not_modified_304.fetch_add(1, Ordering::Relaxed);
            return self.head(304, "Not Modified", None, req.close, &format!("ETag: {etag}\r\n"));
        }
        let extra = format!(
            "Content-Type: application/octet-stream\r\nETag: {etag}\r\nX-Ark-Catalog-Fingerprint: {:016x}\r\nX-Ark-Catalog-Raw-Len: {}\r\n",
            self.sh.catalog_fp, self.sh.catalog_raw_len
        );
        let len = self.sh.catalog_zstd.len();
        self.head(200, "OK", Some(len as u64), req.close, &extra)?;
        let sh = self.sh;
        self.body(is_head, &sh.catalog_zstd)
    }

    fn open(&mut self, fid: u32) -> io::Result<&mut File> {
        if self.file.as_ref().map(|(id, _)| *id) != Some(fid) {
            let path = self
                .sh
                .index
                .disk_path(fid)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "bad file id"))?;
            self.file = Some((fid, File::open(path)?));
        }
        Ok(&mut self.file.as_mut().unwrap().1)
    }

    /// Streams `len` bytes at `offset` of file `fid` through a fixed buffer.
    fn stream_file(&mut self, fid: u32, offset: u64, len: u64) -> io::Result<()> {
        self.w.flush()?;
        let mut buf = std::mem::take(&mut self.buf);
        buf.resize(STREAM_BUF_BYTES, 0);
        let res = (|| -> io::Result<()> {
            let f = self.open(fid)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut left = len;
            while left > 0 {
                let n = (left as usize).min(buf.len());
                let f = &mut self.file.as_mut().unwrap().1;
                f.read_exact(&mut buf[..n])?;
                self.w.get_mut().write_all(&buf[..n])?;
                left -= n as u64;
            }
            Ok(())
        })();
        self.buf = buf;
        if res.is_ok() {
            self.sh.stats.bytes_sent.fetch_add(len, Ordering::Relaxed);
        } else {
            self.file = None;
        }
        res
    }

    fn serve_file(&mut self, fid: u32, req: &Request, is_head: bool) -> io::Result<bool> {
        let sh = self.sh;
        let meta = &sh.index.files[fid as usize];
        let bucket = sh.bucket_of[fid as usize];
        let close = req.close;

        if let Some(env) = sh.envelopes.get(&fid).cloned() {
            return self.serve_envelope(&env, bucket, is_head, close).map(|_| true);
        }
        // Open before any header goes out so a vanished/unreadable file is a clean 404/500.
        if let Err(e) = self.open(fid) {
            let (code, reason) = if e.kind() == io::ErrorKind::NotFound { (404, "Not Found") } else { (500, "Internal Server Error") };
            self.simple(code, reason, close)?;
            return Ok(true);
        }

        let etag = format!("\"{:x}-{:x}\"", meta.size, meta.mtime_ticks);
        if req.if_none_match.as_deref().is_some_and(|h| etag_matches(h, &etag)) {
            sh.stats.not_modified_304.fetch_add(1, Ordering::Relaxed);
            sh.stats.add_bucket(bucket, 0);
            self.head(304, "Not Modified", None, close, &format!("ETag: {etag}\r\nAccept-Ranges: bytes\r\n"))?;
            return Ok(true);
        }
        let range_ok = req.if_range.as_deref().is_none_or(|ir| ir.trim() == etag);
        let spec = match (&req.range, range_ok) {
            (Some(h), true) => parse_range(h, meta.size),
            _ => RangeSpec::Ignore,
        };
        match spec {
            RangeSpec::Unsatisfiable => {
                sh.stats.range_416.fetch_add(1, Ordering::Relaxed);
                self.head(416, "Range Not Satisfiable", Some(0), close, &format!("Content-Range: bytes */{}\r\n", meta.size))?;
                Ok(true)
            }
            RangeSpec::Satisfiable(start, end) => {
                let len = end - start + 1;
                sh.stats.range_206_requests.fetch_add(1, Ordering::Relaxed);
                sh.stats.add_bucket(bucket, if is_head { 0 } else { len });
                let extra = format!(
                    "Accept-Ranges: bytes\r\nETag: {etag}\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {start}-{end}/{}\r\n",
                    meta.size
                );
                self.head(206, "Partial Content", Some(len), close, &extra)?;
                if !is_head {
                    self.stream_file(fid, start, len)?;
                }
                Ok(true)
            }
            RangeSpec::Ignore => {
                sh.stats.full_200_requests.fetch_add(1, Ordering::Relaxed);
                if req.accept_zstd && meta.size > 0 && meta.size <= sh.cfg.zstd_whole_max_bytes && !is_head {
                    let mut raw = vec![0u8; meta.size as usize];
                    {
                        let f = self.open(fid)?;
                        f.seek(SeekFrom::Start(0))?;
                        f.read_exact(&mut raw)?;
                    }
                    let wire = zstd_compress_bytes(&raw, DEFAULT_ZSTD_LEVEL)?;
                    if wire.len() + raw.len() / 50 < raw.len() {
                        sh.stats.zstd_responses.fetch_add(1, Ordering::Relaxed);
                        sh.stats.zstd_raw_bytes.fetch_add(raw.len() as u64, Ordering::Relaxed);
                        sh.stats.zstd_wire_bytes.fetch_add(wire.len() as u64, Ordering::Relaxed);
                        sh.stats.add_bucket(bucket, wire.len() as u64);
                        let extra = format!(
                            "Accept-Ranges: bytes\r\nETag: \"{:x}-{:x}-zstd\"\r\nContent-Encoding: zstd\r\nVary: Accept-Encoding\r\nContent-Type: application/octet-stream\r\n",
                            meta.size, meta.mtime_ticks
                        );
                        self.head(200, "OK", Some(wire.len() as u64), close, &extra)?;
                        self.body(false, &wire)?;
                    } else {
                        sh.stats.add_bucket(bucket, raw.len() as u64);
                        let extra = format!("Accept-Ranges: bytes\r\nETag: {etag}\r\nVary: Accept-Encoding\r\nContent-Type: application/octet-stream\r\n");
                        self.head(200, "OK", Some(raw.len() as u64), close, &extra)?;
                        self.body(false, &raw)?;
                    }
                    return Ok(true);
                }
                sh.stats.add_bucket(bucket, if is_head { 0 } else { meta.size });
                let extra = format!("Accept-Ranges: bytes\r\nETag: {etag}\r\nContent-Type: application/octet-stream\r\n");
                self.head(200, "OK", Some(meta.size), close, &extra)?;
                if !is_head {
                    self.stream_file(fid, 0, meta.size)?;
                }
                Ok(true)
            }
        }
    }

    fn serve_envelope(&mut self, env: &EnvelopeSrc, bucket: u8, is_head: bool, close: bool) -> io::Result<()> {
        let sh = self.sh;
        let mut extra = format!(
            "Content-Type: application/octet-stream\r\nX-Ark-Chunk-Envelope: 1\r\nX-Ark-Codec: {}\r\n",
            env.codec().as_str()
        );
        if let Some(tw) = env.texwire() {
            extra.push_str(&format!("X-Ark-Texwire: {}\r\n", tw.to_header_value()));
        }
        let len = match env {
            EnvelopeSrc::Mem { encoded, .. } => encoded.len() as u64,
            EnvelopeSrc::Disk { len, .. } => *len,
        };
        sh.stats.envelope_responses.fetch_add(1, Ordering::Relaxed);
        sh.stats.envelope_raw_bytes.fetch_add(env.raw_len() as u64, Ordering::Relaxed);
        sh.stats.envelope_wire_bytes.fetch_add(len, Ordering::Relaxed);
        sh.stats.add_bucket(bucket, if is_head { 0 } else { len });
        self.head(200, "OK", Some(len), close, &extra)?;
        if is_head {
            return Ok(());
        }
        match env {
            EnvelopeSrc::Mem { encoded, .. } => self.body(false, encoded),
            EnvelopeSrc::Disk { path, len, .. } => {
                self.w.flush()?;
                let mut f = File::open(path)?;
                let n = io::copy(&mut (&mut f).take(*len), self.w.get_mut())?;
                if n != *len {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "envelope object shrank"));
                }
                sh.stats.bytes_sent.fetch_add(n, Ordering::Relaxed);
                Ok(())
            }
        }
    }

    fn load_block(&mut self, fid: u32, bidx: u32, size: u64) -> io::Result<ServerCachedBlock> {
        let sh = self.sh;
        let key = block_key(fid, bidx);
        if let Some(hit) = sh.block_cache.lock().ok().and_then(|c| c.get(key)) {
            sh.stats.block_cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(hit);
        }
        sh.stats.block_cache_misses.fetch_add(1, Ordering::Relaxed);
        let off = bidx as u64 * ORIGIN_BLOCK_SIZE as u64;
        let want = (size - off).min(ORIGIN_BLOCK_SIZE as u64) as usize;
        let mut raw = vec![0u8; want];
        {
            let f = self.open(fid)?;
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut raw)?;
        }
        let (wire, codec) = compress_block_with(&raw, sh.cfg.block_codec)?;
        let blk = ServerCachedBlock { raw_len: want as u32, codec, wire_bytes: Arc::new(wire) };
        if let Ok(mut c) = sh.block_cache.lock() {
            c.insert(key, blk.clone());
        }
        Ok(blk)
    }

    /// `/v1/blocks/<fp>/<file_id>/<first>-<last>` -> chunked stream of one envelope per block.
    fn serve_blocks(&mut self, spec: &str, is_head: bool, close: bool) -> io::Result<bool> {
        let sh = self.sh;
        if !sh.cfg.advertise_blocks {
            self.simple(404, "Not Found", close)?;
            return Ok(true);
        }
        sh.stats.blocks_requests.fetch_add(1, Ordering::Relaxed);
        let Some(parsed) = parse_blocks_spec(spec) else {
            self.simple(400, "Bad Request", close)?;
            return Ok(true);
        };
        let (fp, fid, first, last) = parsed;
        if fp != sh.catalog_fp {
            self.head(409, "Conflict", Some(0), close, &format!("X-Ark-Catalog-Fingerprint: {:016x}\r\n", sh.catalog_fp))?;
            return Ok(true);
        }
        let Some(meta) = sh.index.files.get(fid as usize) else {
            self.simple(404, "Not Found", close)?;
            return Ok(true);
        };
        let bucket = sh.bucket_of[fid as usize];
        if let Some(env) = sh.envelopes.get(&fid).cloned() {
            self.serve_envelope(&env, bucket, is_head, close)?;
            return Ok(true);
        }
        let total_blocks = meta.size.div_ceil(ORIGIN_BLOCK_SIZE as u64);
        if (first as u64) >= total_blocks {
            sh.stats.range_416.fetch_add(1, Ordering::Relaxed);
            self.head(416, "Range Not Satisfiable", Some(0), close, &format!("X-Ark-Blocks-Total: {total_blocks}\r\n"))?;
            return Ok(true);
        }
        let last = (last as u64).min(total_blocks - 1) as u32;
        if last - first + 1 > sh.cfg.max_blocks_per_request {
            self.head(400, "Bad Request", Some(0), close, &format!("X-Ark-Max-Blocks: {}\r\n", sh.cfg.max_blocks_per_request))?;
            return Ok(true);
        }
        let extra = format!(
            "Content-Type: application/x-ark-blocks\r\nX-Ark-Blocks: {first}-{last}\r\nX-Ark-Block-Size: {ORIGIN_BLOCK_SIZE}\r\nTransfer-Encoding: chunked\r\n"
        );
        self.head(200, "OK", None, close, &extra)?;
        if is_head {
            return Ok(true);
        }
        let mut wire_total = 0u64;
        if let Some(ref pack) = sh.pack {
            let mut pack_scratch = std::mem::take(&mut self.buf);
            let spans_res = pack.read_run_into(fid, first, last, &mut pack_scratch);
            let spans = match spans_res {
                Ok(s) => s,
                Err(e) => {
                    self.buf = pack_scratch;
                    return Err(e);
                }
            };
            let n_blocks = spans.len() as u64;
            let mut pack_wire = 0u64;
            let write_res = (|| -> io::Result<()> {
                for (e, s, end) in spans {
                    let wire_slice = &pack_scratch[s..end];
                    wire_total += write_block_chunk(&mut self.w, e.codec, e.raw_len, wire_slice)? as u64;
                    pack_wire += wire_slice.len() as u64;
                    sh.stats.blocks_served.fetch_add(1, Ordering::Relaxed);
                    sh.stats.blocks_raw_bytes.fetch_add(e.raw_len as u64, Ordering::Relaxed);
                    sh.stats.blocks_wire_bytes.fetch_add(wire_slice.len() as u64, Ordering::Relaxed);
                }
                self.w.write_all(b"0\r\n\r\n")
            })();
            self.buf = pack_scratch;
            write_res?;
            sh.stats.pack_hits.fetch_add(n_blocks, Ordering::Relaxed);
            sh.stats.pack_bytes.fetch_add(pack_wire, Ordering::Relaxed);
            sh.stats.bytes_sent.fetch_add(wire_total, Ordering::Relaxed);
            sh.stats.add_bucket(bucket, wire_total);
            return Ok(true);
        }
        for b in first..=last {
            let blk = self.load_block(fid, b, meta.size)?;
            wire_total += write_block_chunk(&mut self.w, blk.codec, blk.raw_len, &blk.wire_bytes)? as u64;
            sh.stats.blocks_served.fetch_add(1, Ordering::Relaxed);
            sh.stats.blocks_raw_bytes.fetch_add(blk.raw_len as u64, Ordering::Relaxed);
            sh.stats.blocks_wire_bytes.fetch_add(blk.wire_bytes.len() as u64, Ordering::Relaxed);
        }
        self.w.write_all(b"0\r\n\r\n")?;
        sh.stats.bytes_sent.fetch_add(wire_total, Ordering::Relaxed);
        sh.stats.add_bucket(bucket, wire_total);
        Ok(true)
    }
}

/// Parses `<fp:hex>/<file_id>/<first>-<last>`.
pub(crate) fn parse_blocks_spec(spec: &str) -> Option<(u64, u32, u32, u32)> {
    let mut it = spec.split('/');
    let fp = u64::from_str_radix(it.next()?, 16).ok()?;
    let fid = it.next()?.parse::<u32>().ok()?;
    let (a, b) = it.next()?.split_once('-')?;
    if it.next().is_some() {
        return None;
    }
    let (first, last) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?);
    (first <= last).then_some((fp, fid, first, last))
}

// ---------------------------------------------------------------------------
// JSON endpoints
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct BucketRow {
    bucket: &'static str,
    requests: u64,
    bytes: u64,
}

fn ratio(raw: u64, wire: u64) -> f64 {
    if wire == 0 { 0.0 } else { (raw as f64 / wire as f64 * 1000.0).round() / 1000.0 }
}

fn health_value(sh: &Shared) -> serde_json::Value {
    let mut codecs: Vec<&str> = Vec::with_capacity(2);
    if !sh.envelopes.is_empty() {
        codecs.push("texwire");
    }
    codecs.push(
        sh.pack
            .as_ref()
            .map_or(sh.cfg.block_codec.as_str(), |p| p.default_codec.as_str()),
    );
    serde_json::json!({
        "ok": !sh.shutdown.load(Ordering::Acquire),
        "server": SERVER_NAME,
        "uptime_s": (sh.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "files": sh.index.files.len(),
        "raw_bytes": sh.index.total_raw_bytes,
        "scan_ms": sh.index.scan_ms,
        "catalog_sha256": sh.catalog_sha256,
        "catalog_fingerprint": format!("{:016x}", sh.catalog_fp),
        "catalog_wire_bytes": sh.catalog_zstd.len(),
        "blocks": if sh.cfg.advertise_blocks { Some("v1") } else { None },
        "prepacked": sh.pack.is_some(),
        "codecs": codecs,
        "block_size": ORIGIN_BLOCK_SIZE,
        "block_codec": sh.pack.as_ref().map_or(sh.cfg.block_codec.as_str(), |p| p.default_codec.as_str()),
        "max_blocks": sh.cfg.max_blocks_per_request,
        "prefetch_plan": true,
        "envelopes": sh.envelopes.len(),
        "active_conns": sh.stats.conns_active.load(Ordering::Relaxed),
        "max_conns": sh.cfg.max_conns,
    })
}

fn metrics_value(sh: &Shared) -> serde_json::Value {
    let s = &sh.stats;
    let ld = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let (cache_bytes, cache_blocks) = sh.block_cache.lock().map(|c| (c.bytes(), c.len())).unwrap_or((0, 0));
    let mut per_map: Vec<BucketRow> = (0..N_BUCKETS)
        .map(|i| BucketRow { bucket: bucket_name(i), requests: ld(&s.bucket_requests[i]), bytes: ld(&s.bucket_bytes[i]) })
        .filter(|r| r.requests > 0)
        .collect();
    per_map.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(b.requests.cmp(&a.requests)));
    let hits = ld(&s.block_cache_hits);
    let misses = ld(&s.block_cache_misses);
    serde_json::json!({
        "server": SERVER_NAME,
        "uptime_s": (sh.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "conns": {
            "active": s.conns_active.load(Ordering::Relaxed),
            "peak": s.conns_peak.load(Ordering::Relaxed),
            "total": ld(&s.conns_total),
            "rejected": ld(&s.conns_rejected),
            "max": sh.cfg.max_conns,
        },
        "requests": {
            "total": ld(&s.requests),
            "head": ld(&s.head_requests),
            "catalog": ld(&s.catalog_requests),
            "range_206": ld(&s.range_206_requests),
            "full_200": ld(&s.full_200_requests),
            "not_modified_304": ld(&s.not_modified_304),
            "range_416": ld(&s.range_416),
            "client_errors_4xx": ld(&s.client_errors_4xx),
            "server_errors_5xx": ld(&s.server_errors_5xx),
            "blocks": ld(&s.blocks_requests),
            "prefetch_plans": ld(&s.prefetch_plans),
        },
        "bytes_served": ld(&s.bytes_sent),
        "latency_us": {
            "count": s.latency.count(),
            "mean": (s.latency.mean_us() * 10.0).round() / 10.0,
            "p50": s.latency.percentile_us(0.50),
            "p95": s.latency.percentile_us(0.95),
            "p99": s.latency.percentile_us(0.99),
            "max": s.latency.max_us(),
        },
        "block_cache": {
            "hits": hits,
            "misses": misses,
            "hit_rate_pct": if hits + misses == 0 { 0.0 } else { (hits as f64 * 1000.0 / (hits + misses) as f64).round() / 10.0 },
            "bytes": cache_bytes,
            "blocks": cache_blocks,
            "cap_bytes": sh.cfg.block_cache_bytes,
        },
        "pack": {
            "enabled": sh.pack.is_some(),
            "hits": ld(&s.pack_hits),
            "wire_bytes": ld(&s.pack_bytes),
            "total_blocks": sh.pack.as_ref().map_or(0, |p| p.total_blocks),
            "stored_wire_bytes": sh.pack.as_ref().map_or(0, |p| p.wire_total_bytes),
        },
        "blocks": {
            "served": ld(&s.blocks_served),
            "raw_bytes": ld(&s.blocks_raw_bytes),
            "wire_bytes": ld(&s.blocks_wire_bytes),
            "ratio": ratio(ld(&s.blocks_raw_bytes), ld(&s.blocks_wire_bytes)),
            "codec": sh.cfg.block_codec.as_str(),
        },
        "zstd_whole": {
            "responses": ld(&s.zstd_responses),
            "raw_bytes": ld(&s.zstd_raw_bytes),
            "wire_bytes": ld(&s.zstd_wire_bytes),
            "ratio": ratio(ld(&s.zstd_raw_bytes), ld(&s.zstd_wire_bytes)),
        },
        "texwire": {
            "envelopes_indexed": sh.envelopes.len(),
            "responses": ld(&s.envelope_responses),
            "raw_bytes": ld(&s.envelope_raw_bytes),
            "wire_bytes": ld(&s.envelope_wire_bytes),
            "ratio": ratio(ld(&s.envelope_raw_bytes), ld(&s.envelope_wire_bytes)),
        },
        "prefetch": {
            "plans": ld(&s.prefetch_plans),
            "items": ld(&s.prefetch_items),
            "companion_groups": sh.prefetch.companion_group_count(),
            "grid_tiles": sh.prefetch.tile_count(),
            "tiled_maps": sh.prefetch.tiled_maps(),
        },
        "per_map": per_map,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parser_covers_rfc9110_single_range_forms() {
        assert_eq!(parse_range("bytes=0-99", 1000), RangeSpec::Satisfiable(0, 99));
        assert_eq!(parse_range("bytes=900-", 1000), RangeSpec::Satisfiable(900, 999));
        assert_eq!(parse_range("bytes=990-5000", 1000), RangeSpec::Satisfiable(990, 999));
        assert_eq!(parse_range("bytes=-100", 1000), RangeSpec::Satisfiable(900, 999));
        assert_eq!(parse_range("bytes=-5000", 1000), RangeSpec::Satisfiable(0, 999));
        assert_eq!(parse_range("bytes=1000-", 1000), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range("bytes=-0", 1000), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-", 0), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range("bytes=5-1", 1000), RangeSpec::Ignore);
        assert_eq!(parse_range("bytes=0-1,5-9", 1000), RangeSpec::Ignore);
        assert_eq!(parse_range("items=0-1", 1000), RangeSpec::Ignore);
        assert_eq!(parse_range("bytes=x-1", 1000), RangeSpec::Ignore);
    }

    #[test]
    fn request_parser_reads_conditional_encoding_and_connection_headers() {
        let r = parse_request([
            "GET /ShooterGame/a.uasset?x=1 HTTP/1.1",
            "Host: o",
            "Range: bytes=0-9",
            "If-None-Match: \"a-b\"",
            "If-Range: \"a-b\"",
            "Accept-Encoding: gzip, zstd;q=0.9",
        ])
        .unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.target, "/ShooterGame/a.uasset?x=1");
        assert_eq!(r.range.as_deref(), Some("bytes=0-9"));
        assert_eq!(r.if_none_match.as_deref(), Some("\"a-b\""));
        assert!(r.accept_zstd && !r.close && !r.http10);

        let r10 = parse_request(["HEAD / HTTP/1.0", "Accept-Encoding: zstd;q=0"]).unwrap();
        assert!(r10.http10 && r10.close && !r10.accept_zstd);
        let r10ka = parse_request(["GET / HTTP/1.0", "Connection: keep-alive"]).unwrap();
        assert!(!r10ka.close);
        assert!(parse_request(["GET / SPDY/3"]).is_none());
        assert!(parse_request(["GARBAGE"]).is_none());
    }

    #[test]
    fn bounded_line_reader_rejects_oversized_lines_and_splits_crlf() {
        let shutdown = AtomicBool::new(false);
        let far = Instant::now() + Duration::from_secs(5);
        let mut cur = io::Cursor::new(b"GET / HTTP/1.1\r\nHost: x\n\r\n".to_vec());
        let mut line = Vec::new();
        assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
        assert_eq!(line, b"GET / HTTP/1.1");
        assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
        assert_eq!(line, b"Host: x");
        assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
        assert!(line.is_empty());
        assert!(!read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap(), "EOF");

        let mut huge = io::BufReader::with_capacity(512, io::Cursor::new(vec![b'a'; MAX_LINE_BYTES + 4096]));
        let err = read_line_bounded(&mut huge, &mut line, far, &shutdown).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn latency_histogram_percentiles_stay_within_one_bucket() {
        for us in [0u64, 1, 15, 16, 17, 31, 32, 1000, 123_456, 9_999_999] {
            let i = lat_bucket(us);
            assert!(lat_bucket_upper(i) >= us, "{us} -> bucket {i} upper {}", lat_bucket_upper(i));
            if i > 0 {
                assert!(lat_bucket_upper(i - 1) < us, "{us} lower bound");
            }
        }
        let h = LatencyHistogram::default();
        for us in 1..=1000u64 {
            h.record(us);
        }
        let p50 = h.percentile_us(0.5);
        let p95 = h.percentile_us(0.95);
        assert!((500..=563).contains(&p50), "p50={p50}");
        assert!((950..=1000).contains(&p95), "p95={p95}");
        assert_eq!(h.percentile_us(1.0), 1000);
        assert_eq!(h.count(), 1000);
    }

    #[test]
    fn blocks_spec_and_percent_decoding() {
        assert_eq!(parse_blocks_spec("00000000000000ff/12/3-9"), Some((255, 12, 3, 9)));
        assert_eq!(parse_blocks_spec("ff/12/9-3"), None);
        assert_eq!(parse_blocks_spec("ff/12/3-9/x"), None);
        assert_eq!(parse_blocks_spec("zz/1/0-0"), None);
        assert_eq!(percent_decode("A%20B%2fC+D%"), "A B/C+D%");
        assert_eq!(percent_decode("%4"), "%4");
        assert!(etag_matches("W/\"1-2\", \"3-4\"", "\"1-2\""));
        assert!(etag_matches("*", "\"x\""));
        assert!(!etag_matches("\"1-3\"", "\"1-2\""));
    }

    #[test]
    fn every_bucket_has_a_distinct_name() {
        let names: std::collections::HashSet<_> = (0..N_BUCKETS).map(bucket_name).collect();
        assert_eq!(names.len(), N_BUCKETS);
        assert_eq!(bucket_name(bucket_of_path("shootergame/content/primalearth/x.uasset") as usize), "primalearth");
        assert_eq!(bucket_name(bucket_of_path("engine/content/x.uasset") as usize), "engine");
    }

    #[test]
    fn block_chunk_writes_byte_identical_envelope_without_staging_copy() {
        let cases: [(WireCodec, u32, Vec<u8>); 5] = [
            (WireCodec::Raw, 0, Vec::new()),
            (WireCodec::Zstd, 5, b"hello".to_vec()),
            (WireCodec::Lz4, 65_536, (0..65_536u32).map(|i| (i % 251) as u8).collect()),
            (WireCodec::TexWireBcnRdo, 70_000, (0..70_000u32).map(|i| (i * 31 % 253) as u8).collect()),
            (WireCodec::Raw, u32::MAX, vec![0xAB; 17]),
        ];
        for (codec, raw_len, wire) in &cases {
            // Old wire format: chunk-size line + encode_parts_into(None texwire) frame + CRLF.
            let mut frame = Vec::new();
            ChunkEnvelope::encode_parts_into(&mut frame, *codec, *raw_len, None, wire);
            let mut want = format!("{:x}\r\n", frame.len()).into_bytes();
            want.extend_from_slice(&frame);
            want.extend_from_slice(b"\r\n");

            let mut got = Vec::new();
            let n = write_block_chunk(&mut got, *codec, *raw_len, wire).unwrap();
            assert_eq!(n, frame.len(), "frame len for {codec:?}");
            assert_eq!(got, want, "bytes for {codec:?} raw_len={raw_len}");

            let (dec, used) = ChunkEnvelope::decode_prefix(&frame).unwrap();
            assert_eq!((dec.codec, dec.raw_len, dec.texwire.as_ref()), (*codec, *raw_len, None));
            assert_eq!(dec.wire_bytes, *wire);
            assert_eq!(used, frame.len());
        }
    }

    /// Measures the eliminated staging copy: old path memcpy'd each payload into a frame `Vec`
    /// before writing; new path writes the borrowed payload straight to the sink. Run explicitly:
    /// `cargo test -p ark-stream block_chunk_staging_copy_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn block_chunk_staging_copy_cost() {
        use std::hint::black_box;
        let wire: Vec<u8> = (0..65_536u32).map(|i| (i * 7 % 241) as u8).collect();
        let iters = 2_000u32;

        let t0 = Instant::now();
        let mut old_total = 0usize;
        for _ in 0..iters {
            let mut frame = Vec::with_capacity(ChunkEnvelope::FIXED_HEADER_LEN + wire.len());
            ChunkEnvelope::encode_parts_into(&mut frame, WireCodec::Zstd, 65_536, None, &wire);
            let mut sink = io::sink();
            write!(sink, "{:x}\r\n", frame.len()).unwrap();
            sink.write_all(&frame).unwrap();
            sink.write_all(b"\r\n").unwrap();
            old_total += frame.len();
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        let mut new_total = 0usize;
        for _ in 0..iters {
            let mut sink = io::sink();
            new_total += write_block_chunk(&mut sink, WireCodec::Zstd, 65_536, &wire).unwrap();
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1e3;

        let bytes = iters as f64 * 65_536.0;
        println!(
            "staging-copy: old_frame={old_ms:.2}ms ({:.0} MB/s) new_direct={new_ms:.2}ms ({:.0} MB/s) bytes={bytes:.0}",
            bytes / (old_ms / 1e3) / 1e6,
            bytes / (new_ms / 1e3) / 1e6,
        );
        assert_eq!(old_total, new_total);
        assert_eq!(old_total, iters as usize * (ChunkEnvelope::FIXED_HEADER_LEN + wire.len()));
        black_box((old_total, new_total));
    }
}
