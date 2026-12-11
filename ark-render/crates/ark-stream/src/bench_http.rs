//! `ark-stream bench-http`: loopback parity + load benchmark for the production HTTP origin.
//!
//! 1. Generates a deterministic ARK-shaped synthetic corpus in a temp dir (TheIsland 8x8 grid
//!    `.umap` tiles with `.ubulk` companions, Ragnarok tiles, PrimalEarth `.uasset`/`.ubulk` pairs,
//!    engine assets, one large SeekFree container) with mixed structured/low-entropy/random pages.
//! 2. Starts `ark-stream serve --http-bind 127.0.0.1:0` as a child process (or in-process for tests).
//! 3. Parity: `206` bytes vs disk, suffix/open ranges, `416`, `HEAD`, `304`, `If-Range`, Zstd
//!    `Content-Encoding`, `/v1/blocks` envelopes, `409` stale fingerprint, `404`, `405`, prefetch plan.
//! 4. Load: keep-alive workers run a mixed request profile, 1 MiB Range reads, and a cold then warm
//!    `/v1/blocks` pass; client-side p50/p95/p99, requests/s and MB/s per phase.
//! 5. Reads the server's RSS/HWM/threads from `/proc/<pid>/status` and its `/metrics`, and checks
//!    the server process is still alive (crash count).

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::chunker::zstd_decompress_bytes;
use crate::http_origin::read_chunked_body;
use crate::http_serve::{HttpServeConfig, HttpServeHandle};
use crate::origin::{decode_file_table, OriginFileMeta, OriginIndex, ORIGIN_BLOCK_SIZE};
use crate::pack::{pack_origin, PackConfig};
use crate::texwire_codec::TexWirePackMode;
use crate::texwire_meta::{decompress_block_with, ChunkEnvelope};

pub const BENCH_JSON_MARKER: &str = "___ARK_STREAM_BENCH_JSON___";

#[derive(Clone, Debug)]
pub struct BenchConfig {
    pub corpus_mib: usize,
    pub workers: usize,
    pub requests_per_worker: usize,
    /// Spawn this exe as `serve` (real separate process); `None` = in-process server.
    pub server_exe: Option<PathBuf>,
    pub cache_mb: usize,
    /// `/v1/blocks` codec handed to the server (`--http-codec`).
    pub block_codec: crate::texwire_meta::WireCodec,
    /// Pre-compress the corpus offline with `pack_origin` and serve via `--pack-dir`.
    pub prepack: bool,
    pub keep_corpus: bool,
    pub seed: u64,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            corpus_mib: 512,
            workers: 16,
            requests_per_worker: 250,
            server_exe: None,
            cache_mb: 256,
            block_codec: HttpServeConfig::default().block_codec,
            prepack: false,
            keep_corpus: false,
            seed: 0x5eed_a5e0_0000_0001,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CorpusInfo {
    pub root: String,
    pub files: usize,
    pub bytes: u64,
    pub gen_ms: f64,
    pub grid_tiles: usize,
    pub asset_pairs: usize,
    pub big_file_mib: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ParityReport {
    pub checks: u64,
    pub passed: u64,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhaseReport {
    pub name: String,
    pub workers: usize,
    pub requests: u64,
    pub errors: u64,
    pub wall_ms: f64,
    pub rps: f64,
    pub body_mib: f64,
    pub mb_s: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub server_cpu_s: Option<f64>,
    pub server_cpu_us_per_req: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ServerFootprint {
    pub mode: String,
    pub pid: u32,
    pub prepacked: bool,
    pub pack_ms: Option<f64>,
    pub rss_mib: Option<f64>,
    pub hwm_mib: Option<f64>,
    pub threads: Option<u64>,
    pub cpu_s: Option<f64>,
    pub cpu_us_per_req: Option<f64>,
    pub alive_at_end: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct BenchReport {
    pub ok: bool,
    pub corpus: CorpusInfo,
    pub startup_ms: f64,
    pub parity: ParityReport,
    pub phases: Vec<PhaseReport>,
    pub blocks_wire_ratio: f64,
    pub warm_block_hit_rate_pct: f64,
    pub server: ServerFootprint,
    pub crashes: u32,
    pub healthz: serde_json::Value,
    pub metrics: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Deterministic synthetic corpus
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

const ALPHABET: &[u8; 16] = b"\x00\x01\x02\x04\x08\x10\x20\x40\x80\xffASETKN";

/// Fills `buf` with 4 KiB pages: 40% structured records, 35% 16-symbol low-entropy, 25% random.
fn fill_pages(buf: &mut [u8], rng: &mut Rng) {
    for page in buf.chunks_mut(4096) {
        let kind = rng.below(100);
        if kind < 40 {
            let tag = rng.next();
            for (j, b) in page.iter_mut().enumerate() {
                let rec = (j / 64) as u64;
                *b = match j % 64 {
                    0..=7 => (rec >> ((j % 8) * 8)) as u8,
                    8..=15 => (tag >> ((j % 8) * 8)) as u8,
                    k => (k as u8).wrapping_mul(7),
                };
            }
        } else if kind < 75 {
            let mut bits = 0u64;
            for (j, b) in page.iter_mut().enumerate() {
                if j % 16 == 0 {
                    bits = rng.next();
                }
                *b = ALPHABET[((bits >> ((j % 16) * 4)) & 15) as usize];
            }
        } else {
            for chunk in page.chunks_mut(8) {
                let v = rng.next().to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
        }
    }
}

fn write_asset(root: &Path, rel: &str, size: u64, rng: &mut Rng) -> io::Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let mut buf = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = (left as usize).min(buf.len());
        fill_pages(&mut buf[..n], rng);
        w.write_all(&buf[..n])?;
        left -= n as u64;
    }
    w.flush()
}

/// Writes the corpus; returns `(info, [(rel_path, size)])`.
pub fn generate_corpus(root: &Path, target_mib: usize, seed: u64) -> io::Result<(CorpusInfo, Vec<(String, u64)>)> {
    let t0 = Instant::now();
    let _ = fs::remove_dir_all(root);
    fs::create_dir_all(root)?;
    let target = (target_mib.max(4) as u64) << 20;
    let mut rng = Rng(seed | 1);
    let mut files: Vec<(String, u64)> = Vec::new();

    let big = target / 4;
    files.push(("ShooterGame/SeekFreeContent/PrimalEarth/BASE_ExtraResourcesContainer.uasset".into(), big));

    let tile_avg = (target * 40 / 100) / 64;
    let mut grid_tiles = 0usize;
    for col in b'A'..=b'H' {
        for row in 1..=8u32 {
            let size = tile_avg / 2 + rng.below(tile_avg.max(2));
            let stem = format!("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/{}{row}_Near", col as char);
            files.push((format!("{stem}.umap"), size.max(4096)));
            grid_tiles += 1;
            if row % 4 == 1 {
                files.push((format!("{stem}.ubulk"), (size / 4).max(4096)));
            }
        }
    }
    for col in b'A'..=b'D' {
        files.push((format!("ShooterGame/Content/Mods/Ragnarok/Ragnarok_{}5_Near.umap", col as char), (tile_avg / 2).max(4096)));
        grid_tiles += 1;
    }

    let pair_budget = target * 30 / 100;
    let n_pairs = ((pair_budget / (600 * 1024)) as usize).max(16);
    for i in 0..n_pairs {
        let dir = format!("ShooterGame/Content/PrimalEarth/Dinos/D{i:04}");
        files.push((format!("{dir}/T_D{i}.uasset"), 4096 + rng.below(60 * 1024)));
        files.push((format!("{dir}/T_D{i}.ubulk"), 128 * 1024 + rng.below(896 * 1024)));
    }
    for i in 0..32 {
        files.push((format!("Engine/Content/EngineMaterials/M_Engine{i}.uasset"), 2048 + rng.below(30 * 1024)));
    }

    let mut bytes = 0u64;
    for (rel, size) in &files {
        write_asset(root, rel, *size, &mut rng)?;
        bytes += size;
    }
    Ok((
        CorpusInfo {
            root: root.display().to_string(),
            files: files.len(),
            bytes,
            gen_ms: t0.elapsed().as_secs_f64() * 1000.0,
            grid_tiles,
            asset_pairs: n_pairs,
            big_file_mib: big as f64 / 1_048_576.0,
        },
        files,
    ))
}

// ---------------------------------------------------------------------------
// Minimal keep-alive HTTP/1.1 client
// ---------------------------------------------------------------------------

pub struct RawResp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RawResp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub struct RawConn {
    addr: SocketAddr,
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl RawConn {
    pub fn connect(addr: SocketAddr) -> io::Result<Self> {
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        Ok(Self { addr, r: BufReader::with_capacity(256 * 1024, s.try_clone()?), w: s })
    }

    pub fn reconnect(&mut self) -> io::Result<()> {
        *self = Self::connect(self.addr)?;
        Ok(())
    }

    pub fn request(&mut self, method: &str, path: &str, extra: &str) -> io::Result<RawResp> {
        let req = format!("{method} {path} HTTP/1.1\r\nHost: bench\r\n{extra}\r\n");
        self.w.write_all(req.as_bytes())?;
        let mut line = String::new();
        if self.r.read_line(&mut line)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "server closed"));
        }
        let status = line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad status line {line:?}")))?;
        let mut headers = Vec::new();
        loop {
            line.clear();
            if self.r.read_line(&mut line)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF in headers"));
            }
            let t = line.trim_end();
            if t.is_empty() {
                break;
            }
            if let Some((k, v)) = t.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        let mut resp = RawResp { status, headers, body: Vec::new() };
        if method == "HEAD" || status == 304 || status == 204 {
            return Ok(resp);
        }
        if resp.header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
            resp.body = read_chunked_body(&mut self.r)?;
        } else if let Some(n) = resp.header("content-length").and_then(|v| v.parse::<usize>().ok()) {
            resp.body = vec![0u8; n];
            self.r.read_exact(&mut resp.body)?;
        } else {
            self.r.read_to_end(&mut resp.body)?;
        }
        if resp.header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close")) {
            self.reconnect()?;
        }
        Ok(resp)
    }
}

fn url_path(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len() + 1);
    out.push('/');
    for b in rel.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn read_disk(root: &Path, rel: &str, off: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut f = File::open(root.join(rel))?;
    f.seek(SeekFrom::Start(off))?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Server under test
// ---------------------------------------------------------------------------

enum Server {
    Child(Child),
    InProcess(HttpServeHandle),
}

/// Parses `HTTP_READY http://<addr> key=value...` printed by `ark-stream serve --http-bind`.
pub fn parse_http_ready(line: &str) -> Option<SocketAddr> {
    let url = line.trim().strip_prefix("HTTP_READY ")?.split_whitespace().next()?;
    url.trim_start_matches("http://").parse().ok()
}

fn start_server(cfg: &BenchConfig, root: &Path, pack_dir: Option<&Path>) -> io::Result<(Server, SocketAddr, u32)> {
    match &cfg.server_exe {
        Some(exe) => {
            let mut cmd = Command::new(exe);
            cmd.args(["serve", "--root"])
                .arg(root)
                .args(["--bind", "none", "--http-bind", "127.0.0.1:0", "--server-cache-mb", &cfg.cache_mb.to_string()])
                .args(["--http-codec", cfg.block_codec.as_str()]);
            if let Some(pd) = pack_dir {
                cmd.arg("--pack-dir").arg(pd);
            }
            let mut child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()?;
            let pid = child.id();
            let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no child stdout"))?;
            let mut lines = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                if lines.read_line(&mut line)? == 0 {
                    let _ = child.kill();
                    return Err(io::Error::other("ark-stream serve exited before HTTP_READY"));
                }
                if line.starts_with("HTTP_READY ") {
                    let addr = parse_http_ready(&line)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad HTTP_READY line {:?}", line.trim())))?;
                    // Keep draining the child's periodic STATS lines so its pipe never fills.
                    std::thread::spawn(move || {
                        let mut sink = String::new();
                        while lines.read_line(&mut sink).unwrap_or(0) > 0 {
                            sink.clear();
                        }
                    });
                    return Ok((Server::Child(child), addr, pid));
                }
            }
        }
        None => {
            let idx = Arc::new(OriginIndex::scan(root, true)?);
            let hcfg = HttpServeConfig {
                block_cache_bytes: cfg.cache_mb << 20,
                block_codec: cfg.block_codec,
                pack_dir: pack_dir.map(Path::to_path_buf),
                ..HttpServeConfig::default()
            };
            let h = HttpServeHandle::start(idx, "127.0.0.1:0", hcfg)?;
            let addr = h.addr;
            Ok((Server::InProcess(h), addr, std::process::id()))
        }
    }
}

fn proc_cpu_seconds(pid: u32) -> Option<f64> {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = s.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After ')': field 0 is state (field 3 in proc(5)), so utime (14) = idx 11, stime (15) = idx 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    // Standard Linux USER_HZ is 100 ticks/sec.
    Some((utime + stime) as f64 / 100.0)
}

fn proc_footprint(pid: u32) -> (Option<f64>, Option<f64>, Option<u64>) {
    let Ok(s) = fs::read_to_string(format!("/proc/{pid}/status")) else { return (None, None, None) };
    let kb = |key: &str| {
        s.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
    };
    (
        kb("VmRSS:").map(|k| (k / 1024.0 * 10.0).round() / 10.0),
        kb("VmHWM:").map(|k| (k / 1024.0 * 10.0).round() / 10.0),
        kb("Threads:").map(|t| t as u64),
    )
}

// ---------------------------------------------------------------------------
// Parity
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    root: &'a Path,
    catalog: Vec<OriginFileMeta>,
    fp: u64,
}

fn check(p: &mut ParityReport, ok: bool, what: impl FnOnce() -> String) {
    p.checks += 1;
    if ok {
        p.passed += 1;
    } else if p.failures.len() < 32 {
        p.failures.push(what());
    }
}

fn decode_blocks(body: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let (env, used) = ChunkEnvelope::decode_prefix(&body[pos..])?;
        out.extend(decompress_block_with(&env.wire_bytes, env.raw_len as usize, env.codec)?);
        pos += used;
    }
    Ok(out)
}

fn run_parity(conn: &mut RawConn, ctx: &Ctx, rng: &mut Rng) -> io::Result<ParityReport> {
    let mut p = ParityReport::default();
    let files = &ctx.catalog;

    let health = conn.request("GET", "/healthz", "")?;
    let hv: serde_json::Value = serde_json::from_slice(&health.body).unwrap_or_default();
    check(&mut p, health.status == 200 && hv["ok"] == true && hv["files"] == files.len(), || format!("healthz {}", health.status));
    let cat = conn.request("GET", "/catalog.bin.zst", "")?;
    let sha = crate::hex_hash(&Sha256::digest(&cat.body).into());
    check(&mut p, cat.header("x-ark-catalog-sha256") == Some(sha.as_str()), || "catalog sha header".into());
    let etag = format!("\"{sha}\"");
    let cat304 = conn.request("GET", "/catalog.bin.zst", &format!("If-None-Match: {etag}\r\n"))?;
    check(&mut p, cat304.status == 304 && cat304.body.is_empty(), || format!("catalog 304 got {}", cat304.status));

    let sample: Vec<&OriginFileMeta> = (0..24).map(|_| &files[rng.below(files.len() as u64) as usize]).collect();
    for m in sample {
        let path = url_path(&m.rel_path);
        let size = m.size;
        let a = rng.below(size);
        let b = (a + rng.below(256 * 1024)).min(size - 1);
        let r = conn.request("GET", &path, &format!("Range: bytes={a}-{b}\r\n"))?;
        let want = read_disk(ctx.root, &m.rel_path, a, b - a + 1)?;
        check(
            &mut p,
            r.status == 206 && r.body == want && r.header("content-range") == Some(format!("bytes {a}-{b}/{size}").as_str()),
            || format!("206 {} {a}-{b} -> {}", m.rel_path, r.status),
        );
        let n = 777.min(size);
        let r = conn.request("GET", &path, "Range: bytes=-777\r\n")?;
        check(&mut p, r.status == 206 && r.body == read_disk(ctx.root, &m.rel_path, size - n, n)?, || format!("suffix {}", m.rel_path));
        let half = size / 2;
        if size <= 4 << 20 {
            let r = conn.request("GET", &path, &format!("Range: bytes={half}-\r\n"))?;
            check(&mut p, r.status == 206 && r.body == read_disk(ctx.root, &m.rel_path, half, size - half)?, || format!("open {}", m.rel_path));
        }
        let r = conn.request("GET", &path, &format!("Range: bytes={size}-\r\n"))?;
        check(&mut p, r.status == 416 && r.header("content-range") == Some(format!("bytes */{size}").as_str()), || format!("416 {}", m.rel_path));
        let h = conn.request("HEAD", &path, "")?;
        let file_etag = h.header("etag").unwrap_or("").to_string();
        check(
            &mut p,
            h.status == 200 && h.header("content-length") == Some(size.to_string().as_str()) && h.header("accept-ranges") == Some("bytes"),
            || format!("HEAD {}", m.rel_path),
        );
        let r = conn.request("GET", &path, &format!("If-None-Match: {file_etag}\r\n"))?;
        check(&mut p, r.status == 304, || format!("304 {} got {}", m.rel_path, r.status));

        let total_blocks = size.div_ceil(ORIGIN_BLOCK_SIZE as u64);
        let last = (total_blocks - 1).min(3);
        let r = conn.request("GET", &format!("/v1/blocks/{:016x}/{}/0-{last}", ctx.fp, m.file_id), "")?;
        let want_len = ((last + 1) * ORIGIN_BLOCK_SIZE as u64).min(size);
        let ok = r.status == 200 && decode_blocks(&r.body).ok() == Some(read_disk(ctx.root, &m.rel_path, 0, want_len)?);
        check(&mut p, ok, || format!("/v1/blocks {} -> {}", m.rel_path, r.status));

        if size <= 1 << 20 {
            let r = conn.request("GET", &path, "Range: bytes=0-9\r\nIf-Range: \"stale\"\r\n")?;
            check(&mut p, r.status == 200 && r.body.len() as u64 == size, || format!("If-Range {}", m.rel_path));
            let r = conn.request("GET", &path, "Accept-Encoding: zstd\r\n")?;
            let body = if r.header("content-encoding") == Some("zstd") { zstd_decompress_bytes(&r.body)? } else { r.body.clone() };
            check(&mut p, r.status == 200 && body == read_disk(ctx.root, &m.rel_path, 0, size)?, || format!("zstd GET {}", m.rel_path));
        }
    }

    let tile = files.iter().find(|f| f.world_xy.is_some() && f.lower_path.contains("theisland")).map(|f| f.rel_path.clone());
    if let Some(tile) = tile {
        let r = conn.request("GET", &format!("/v1/prefetch-plan?path={}&vx=50000&budget_mb=16", url_path(&tile)), "")?;
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
        let items = v["items"].as_array().cloned().unwrap_or_default();
        let spatial = items.iter().any(|i| i["reason"] == "spatial");
        let n = items.len();
        check(&mut p, r.status == 200 && spatial, || format!("prefetch-plan {n} items, spatial={spatial}"));
    }
    let r = conn.request("GET", &format!("/v1/blocks/{:016x}/0/0-0", ctx.fp ^ 1), "")?;
    check(&mut p, r.status == 409, || format!("stale fp got {}", r.status));
    let r = conn.request("GET", "/ShooterGame/Content/Nope.uasset", "")?;
    check(&mut p, r.status == 404, || format!("404 got {}", r.status));
    let r = conn.request("POST", "/healthz", "Content-Length: 0\r\n")?;
    check(&mut p, r.status == 405, || format!("405 got {}", r.status));
    Ok(p)
}

// ---------------------------------------------------------------------------
// Load phases
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Mix {
    Mixed,
    Range1M,
}

enum Job {
    Range(usize, u64, u64),
    Blocks(usize, u32, u32),
    Full(usize),
    Plan(usize, i32, i32),
}

fn pct(sorted: &[u64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[idx] as f64 / 1000.0
}

fn run_jobs(name: &str, addr: SocketAddr, server_pid: u32, ctx: &Ctx, jobs: Vec<Vec<Job>>) -> PhaseReport {
    let cpu0 = proc_cpu_seconds(server_pid);
    let t0 = Instant::now();
    let results: Vec<(Vec<u64>, u64, u64)> = std::thread::scope(|s| {
        let handles: Vec<_> = jobs
            .into_iter()
            .map(|list| {
                s.spawn(move || {
                    let mut lat = Vec::with_capacity(list.len());
                    let (mut bytes, mut errors) = (0u64, 0u64);
                    let Ok(mut conn) = RawConn::connect(addr) else { return (lat, 0, list.len() as u64) };
                    for job in list {
                        let (path, extra) = match job {
                            Job::Range(i, a, b) => (url_path(&ctx.catalog[i].rel_path), format!("Range: bytes={a}-{b}\r\n")),
                            Job::Blocks(i, a, b) => (format!("/v1/blocks/{:016x}/{}/{a}-{b}", ctx.fp, ctx.catalog[i].file_id), String::new()),
                            Job::Full(i) => (url_path(&ctx.catalog[i].rel_path), String::new()),
                            Job::Plan(i, vx, vy) => (
                                format!("/v1/prefetch-plan?path={}&vx={vx}&vy={vy}", url_path(&ctx.catalog[i].rel_path)),
                                String::new(),
                            ),
                        };
                        let t = Instant::now();
                        match conn.request("GET", &path, &extra) {
                            Ok(r) if (200..300).contains(&r.status) => bytes += r.body.len() as u64,
                            Ok(_) => errors += 1,
                            Err(_) => {
                                errors += 1;
                                let _ = conn.reconnect();
                            }
                        }
                        lat.push(t.elapsed().as_micros() as u64);
                    }
                    (lat, bytes, errors)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let wall = t0.elapsed().as_secs_f64();
    let server_cpu_s = cpu0
        .and_then(|c0| proc_cpu_seconds(server_pid).map(|c1| ((c1 - c0).max(0.0) * 1000.0).round() / 1000.0));
    let workers = results.len();
    let mut lat: Vec<u64> = results.iter().flat_map(|r| r.0.iter().copied()).collect();
    lat.sort_unstable();
    let bytes: u64 = results.iter().map(|r| r.1).sum();
    let errors: u64 = results.iter().map(|r| r.2).sum();
    let req_n = lat.len() as u64;
    let server_cpu_us_per_req = server_cpu_s
        .and_then(|c| (req_n > 0).then(|| (c * 1e6 / req_n as f64 * 10.0).round() / 10.0));
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    PhaseReport {
        name: name.to_string(),
        workers,
        requests: req_n,
        errors,
        wall_ms: r2(wall * 1000.0),
        rps: r2(lat.len() as f64 / wall.max(1e-9)),
        body_mib: r2(bytes as f64 / 1_048_576.0),
        mb_s: r2(bytes as f64 / 1e6 / wall.max(1e-9)),
        p50_ms: r2(pct(&lat, 0.50)),
        p95_ms: r2(pct(&lat, 0.95)),
        p99_ms: r2(pct(&lat, 0.99)),
        max_ms: r2(lat.last().copied().unwrap_or(0) as f64 / 1000.0),
        server_cpu_s,
        server_cpu_us_per_req,
    }
}

fn plan_jobs(ctx: &Ctx, mix: Mix, workers: usize, per_worker: usize, rng: &mut Rng) -> Vec<Vec<Job>> {
    let files = &ctx.catalog;
    let small: Vec<usize> = (0..files.len()).filter(|&i| files[i].size <= 256 * 1024).collect();
    let tiles: Vec<usize> = (0..files.len()).filter(|&i| files[i].world_xy.is_some()).collect();
    let big = (0..files.len()).max_by_key(|&i| files[i].size).unwrap_or(0);
    (0..workers)
        .map(|_| {
            (0..per_worker)
                .map(|_| match mix {
                    Mix::Range1M => {
                        let size = files[big].size;
                        let blocks = size / ORIGIN_BLOCK_SIZE as u64;
                        let a = rng.below(blocks.saturating_sub(16).max(1)) * ORIGIN_BLOCK_SIZE as u64;
                        Job::Range(big, a, (a + (1 << 20) - 1).min(size - 1))
                    }
                    Mix::Mixed => {
                        let r = rng.below(100);
                        let i = rng.below(files.len() as u64) as usize;
                        let size = files[i].size;
                        if r < 55 {
                            let len = 4096u64 << rng.below(9);
                            let a = rng.below(size);
                            Job::Range(i, a, (a + len - 1).min(size - 1))
                        } else if r < 80 {
                            let total = size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
                            let a = rng.below(total as u64) as u32;
                            Job::Blocks(i, a, (a + rng.below(16) as u32).min(total - 1))
                        } else if r < 95 && !small.is_empty() {
                            Job::Full(small[rng.below(small.len() as u64) as usize])
                        } else if !tiles.is_empty() {
                            let t = tiles[rng.below(tiles.len() as u64) as usize];
                            Job::Plan(t, rng.below(60_000) as i32 - 30_000, rng.below(60_000) as i32 - 30_000)
                        } else {
                            Job::Full(i)
                        }
                    }
                })
                .collect()
        })
        .collect()
}

/// Same `/v1/blocks` run list for the cold and warm passes, sized to fit in half the block cache.
fn block_pass_jobs(ctx: &Ctx, workers: usize, cache_bytes: u64, rng: &mut Rng) -> Vec<Vec<(usize, u32, u32)>> {
    let files = &ctx.catalog;
    let runs_total = ((cache_bytes / 2) / (8 * ORIGIN_BLOCK_SIZE as u64)).clamp(workers as u64, workers as u64 * 64) as usize;
    let per = runs_total / workers;
    (0..workers)
        .map(|_| {
            (0..per)
                .map(|_| {
                    let i = rng.below(files.len() as u64) as usize;
                    let total = files[i].size.div_ceil(ORIGIN_BLOCK_SIZE as u64) as u32;
                    let a = rng.below(total as u64) as u32;
                    (i, a, (a + 7).min(total - 1))
                })
                .collect()
        })
        .collect()
}

fn to_jobs(runs: &[Vec<(usize, u32, u32)>]) -> Vec<Vec<Job>> {
    runs.iter().map(|l| l.iter().map(|&(i, a, b)| Job::Blocks(i, a, b)).collect()).collect()
}

static BENCH_RUN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Runs the whole benchmark; never panics on server misbehavior (it becomes `ok: false`).
pub fn run(cfg: &BenchConfig) -> io::Result<BenchReport> {
    let seq = BENCH_RUN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("ark-stream-bench-http-{}-{seq}", std::process::id()));
    let pack_dir = std::env::temp_dir().join(format!("ark-stream-bench-pack-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&pack_dir);
    let (corpus, _) = generate_corpus(&root, cfg.corpus_mib, cfg.seed)?;
    let pack_ms = if cfg.prepack {
        let rep = pack_origin(&PackConfig {
            ark_root: root.clone(),
            out_dir: pack_dir.clone(),
            codec: cfg.block_codec,
            texwire_mode: TexWirePackMode::Off,
            skip_sm4: true,
            ..PackConfig::default()
        })?;
        Some(rep.elapsed_ms)
    } else {
        None
    };
    let t_start = Instant::now();
    let (mut server, addr, pid) = start_server(cfg, &root, cfg.prepack.then_some(pack_dir.as_path()))?;
    let startup_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    let cpu_start = proc_cpu_seconds(pid);

    let result = (|| -> io::Result<BenchReport> {
        let mut conn = RawConn::connect(addr)?;
        let cat = conn.request("GET", "/catalog.bin.zst", "")?;
        let catalog = decode_file_table(&zstd_decompress_bytes(&cat.body)?)?;
        let fp = crate::origin::catalog_fingerprint(&catalog);
        let ctx = Ctx { root: &root, catalog, fp };
        let mut rng = Rng(cfg.seed ^ 0x9e37_79b9_7f4a_7c15);

        let parity = run_parity(&mut conn, &ctx, &mut rng)?;
        let mut phases = Vec::new();
        phases.push(run_jobs("mixed", addr, pid, &ctx, plan_jobs(&ctx, Mix::Mixed, cfg.workers, cfg.requests_per_worker, &mut rng)));
        phases.push(run_jobs(
            "range_1mib",
            addr,
            pid,
            &ctx,
            plan_jobs(&ctx, Mix::Range1M, cfg.workers, (cfg.requests_per_worker / 4).max(4), &mut rng),
        ));
        let runs = block_pass_jobs(&ctx, cfg.workers, (cfg.cache_mb as u64) << 20, &mut rng);
        // Fresh run list over the whole corpus: mostly cold misses (compress on demand).
        phases.push(run_jobs("blocks_cold", addr, pid, &ctx, to_jobs(&runs)));
        let m_mid: serde_json::Value = serde_json::from_slice(&conn.request("GET", "/metrics", "")?.body).unwrap_or_default();
        phases.push(run_jobs("blocks_warm", addr, pid, &ctx, to_jobs(&runs)));
        let healthz: serde_json::Value = serde_json::from_slice(&conn.request("GET", "/healthz", "")?.body).unwrap_or_default();
        let metrics: serde_json::Value = serde_json::from_slice(&conn.request("GET", "/metrics", "")?.body).unwrap_or_default();

        let n = |v: &serde_json::Value, a: &str, b: &str| v[a][b].as_u64().unwrap_or(0);
        let warm_hits = n(&metrics, "block_cache", "hits") - n(&m_mid, "block_cache", "hits");
        let warm_miss = n(&metrics, "block_cache", "misses") - n(&m_mid, "block_cache", "misses");
        let warm_hit_rate = if warm_hits + warm_miss == 0 { 0.0 } else { (warm_hits as f64 * 1000.0 / (warm_hits + warm_miss) as f64).round() / 10.0 };
        let blocks_wire_ratio = metrics["blocks"]["ratio"].as_f64().unwrap_or(0.0);

        let (rss, hwm, threads) = proc_footprint(pid);
        let cpu_s = cpu_start
            .and_then(|c0| proc_cpu_seconds(pid).map(|c1| ((c1 - c0).max(0.0) * 1000.0).round() / 1000.0));
        let total_reqs = metrics["requests"]["total"].as_u64().unwrap_or(0);
        let cpu_us_per_req = cpu_s.and_then(|c| {
            (total_reqs > 0).then(|| (c * 1e6 / total_reqs as f64 * 10.0).round() / 10.0)
        });
        let (mode, alive) = match &mut server {
            Server::Child(c) => ("child-process", matches!(c.try_wait(), Ok(None))),
            Server::InProcess(_) => ("in-process", true),
        };
        let crashes = u32::from(!alive);
        let errors: u64 = phases.iter().map(|p| p.errors).sum();
        Ok(BenchReport {
            ok: parity.failures.is_empty() && parity.passed == parity.checks && errors == 0 && crashes == 0,
            corpus: corpus.clone(),
            startup_ms: (startup_ms * 10.0).round() / 10.0,
            parity,
            phases,
            blocks_wire_ratio,
            warm_block_hit_rate_pct: warm_hit_rate,
            server: ServerFootprint {
                mode: mode.into(),
                pid,
                prepacked: cfg.prepack,
                pack_ms,
                rss_mib: rss,
                hwm_mib: hwm,
                threads,
                cpu_s,
                cpu_us_per_req,
                alive_at_end: alive,
            },
            crashes,
            healthz,
            metrics,
        })
    })();

    match &mut server {
        Server::Child(c) => {
            let _ = c.kill();
            let _ = c.wait();
        }
        Server::InProcess(h) => h.stop(),
    }
    if !cfg.keep_corpus {
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&pack_dir);
    }
    result
}

/// One-screen human summary of a report.
pub fn format_summary(r: &BenchReport) -> String {
    let mut s = format!(
        "ark-stream bench-http: {} | corpus {} files {:.1} MiB (gen {:.0} ms) | startup {:.0} ms | parity {}/{}\n",
        if r.ok { "PASS" } else { "FAIL" },
        r.corpus.files,
        r.corpus.bytes as f64 / 1_048_576.0,
        r.corpus.gen_ms,
        r.startup_ms,
        r.parity.passed,
        r.parity.checks,
    );
    for p in &r.phases {
        s.push_str(&format!(
            "  {:<12} {:>3}w {:>6} req {:>8.0} req/s {:>8.1} MB/s  p50 {:>6.2} ms  p95 {:>6.2} ms  p99 {:>6.2} ms  errors {}\n",
            p.name, p.workers, p.requests, p.rps, p.mb_s, p.p50_ms, p.p95_ms, p.p99_ms, p.errors
        ));
    }
    s.push_str(&format!(
        "  blocks wire ratio {:.2}x | warm block-cache hit {:.1}% | server {} prepacked={} rss {:?} MiB hwm {:?} MiB cpu {:?} s ({:?} us/req) threads {:?} | crashes {}",
        r.blocks_wire_ratio, r.warm_block_hit_rate_pct, r.server.mode, r.server.prepacked, r.server.rss_mib, r.server.hwm_mib, r.server.cpu_s, r.server.cpu_us_per_req, r.server.threads, r.crashes
    ));
    for f in &r.parity.failures {
        s.push_str(&format!("\n  PARITY FAIL: {f}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_is_deterministic_ark_shaped_and_compressible() {
        let root = std::env::temp_dir().join(format!("ark-bench-corpus-{}", std::process::id()));
        let (info, files) = generate_corpus(&root, 8, 42).unwrap();
        assert_eq!(info.grid_tiles, 68);
        assert!(files.iter().any(|(p, _)| p.ends_with("A1_Near.ubulk")));
        let idx = OriginIndex::scan(&root, true).unwrap();
        assert_eq!(idx.files.len(), info.files);
        assert_eq!(idx.total_raw_bytes, info.bytes);
        let first = fs::read(root.join(&files[0].0)).unwrap();
        let (_, again) = generate_corpus(&root, 8, 42).unwrap();
        assert_eq!(files, again);
        assert_eq!(fs::read(root.join(&files[0].0)).unwrap(), first, "same seed -> same bytes");
        let wire = crate::chunker::zstd_compress_bytes(&first[..first.len().min(1 << 20)], 3).unwrap();
        let ratio = first.len().min(1 << 20) as f64 / wire.len() as f64;
        assert!(ratio > 1.3 && ratio < 6.0, "synthetic zstd ratio {ratio:.2}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_ready_line_parses_the_address_and_ignores_trailing_fields() {
        let line = "HTTP_READY http://127.0.0.1:33367 catalog_sha256=08c8 fingerprint=4c6a envelopes=0\n";
        assert_eq!(parse_http_ready(line), Some("127.0.0.1:33367".parse().unwrap()));
        assert_eq!(parse_http_ready("HTTP_READY http://[::1]:8792"), Some("[::1]:8792".parse().unwrap()));
        assert_eq!(parse_http_ready("READY tcp=off http=http://127.0.0.1:1"), None);
        assert_eq!(parse_http_ready("HTTP_READY nonsense"), None);
    }

    #[test]
    fn in_process_bench_smoke_passes_parity_with_zero_errors() {
        let r = run(&BenchConfig { corpus_mib: 6, workers: 3, requests_per_worker: 24, cache_mb: 16, ..Default::default() }).unwrap();
        assert!(r.ok, "{}", format_summary(&r));
        assert!(r.parity.checks >= 100, "{}", r.parity.checks);
        assert_eq!(r.phases.len(), 4);
        assert!(r.phases.iter().all(|p| p.errors == 0 && p.requests > 0));
        assert!(r.blocks_wire_ratio > 1.0);
        assert!(r.warm_block_hit_rate_pct > 90.0, "warm hit {}", r.warm_block_hit_rate_pct);
        assert_eq!(r.crashes, 0);
        assert!(r.metrics["per_map"].as_array().is_some_and(|a| a.iter().any(|b| b["bucket"] == "theisland")));
    }

    #[test]
    fn prepacked_bench_smoke_serves_zero_miss_from_pack() {
        let r = run(&BenchConfig {
            corpus_mib: 6,
            workers: 3,
            requests_per_worker: 24,
            cache_mb: 16,
            prepack: true,
            ..Default::default()
        })
        .unwrap();
        assert!(r.ok, "{}", format_summary(&r));
        assert_eq!(r.healthz["prepacked"], true);
        assert_eq!(r.metrics["pack"]["enabled"], true);
        assert!(r.metrics["pack"]["hits"].as_u64().unwrap_or(0) > 0);
        assert_eq!(r.metrics["block_cache"]["misses"].as_u64().unwrap_or(999), 0, "prepacked serve should never compress on miss");
        assert!(r.blocks_wire_ratio > 1.0);
    }

    #[test]
    fn end_to_end_pack_origin_texwire_serve_and_client_mid_file_seek() {
        use crate::origin::{OriginClient, OriginClientConfig};
        use crate::texwire_codec::tests::make_synthetic_uasset_dxt1;

        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("ark-e2e-pack-texwire-{ns}"));
        let root = base.join("root");
        let pack_dir = base.join("pack");
        let dir = root.join("ShooterGame/Content/PrimalEarth");
        fs::create_dir_all(&dir).unwrap();

        // Multi-block DXT1 texture (~128 KiB -> 3 blocks) + non-texture binary uasset
        let tex_uasset = make_synthetic_uasset_dxt1(512, 512);
        assert!(tex_uasset.len() > ORIGIN_BLOCK_SIZE * 2);
        let tex_rel = "ShooterGame/Content/PrimalEarth/T_Cliff_D.uasset";
        fs::write(root.join(tex_rel), &tex_uasset).unwrap();

        let mesh_raw: Vec<u8> = (0..(150 * 1024)).map(|i| ((i * 29 + 7) % 31) as u8).collect();
        let mesh_rel = "ShooterGame/Content/PrimalEarth/SM_Rock.uasset";
        fs::write(root.join(mesh_rel), &mesh_raw).unwrap();

        let rep = pack_origin(&PackConfig {
            ark_root: root.clone(),
            out_dir: pack_dir.clone(),
            codec: crate::texwire_meta::WireCodec::Zstd,
            texwire_mode: TexWirePackMode::Rdo,
            skip_sm4: true,
            threads: 2,
            ..PackConfig::default()
        })
        .unwrap();
        assert_eq!(rep.texwire_envelopes, 1);

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = HttpServeHandle::start(
            idx,
            "127.0.0.1:0",
            HttpServeConfig { pack_dir: Some(pack_dir.clone()), ..HttpServeConfig::default() },
        )
        .unwrap();
        assert_eq!(srv.envelope_count, 1);

        // Connect with default BuiltinTexWireDecoder (no custom decoder needed!)
        let client = OriginClient::connect(OriginClientConfig {
            server_addr: srv.url.clone(),
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        // 1) Non-texture file served bit-exact from pre-compressed Zstd pack
        let mut fh = client.open_read(mesh_rel).unwrap();
        let mut got_mesh = vec![0u8; mesh_raw.len()];
        assert!(fh.read(&mut got_mesh));
        assert_eq!(got_mesh, mesh_raw);
        assert!(srv.stats.pack_hits.load(std::sync::atomic::Ordering::Relaxed) >= 3);
        assert_eq!(srv.stats.block_cache_misses.load(std::sync::atomic::Ordering::Relaxed), 0);

        // 2) Seek straight into block 2 (>128 KiB) of the multi-block ARKT texwire .uasset!
        let mut th = client.open_read(tex_rel).unwrap();
        assert!(th.seek((ORIGIN_BLOCK_SIZE * 2) as i64));
        let mut tail = vec![0u8; tex_uasset.len() - ORIGIN_BLOCK_SIZE * 2];
        assert!(th.read(&mut tail));
        assert_eq!(tail.len(), tex_uasset.len() - ORIGIN_BLOCK_SIZE * 2);
        // Header magic at offset 0 must ALSO be intact (proves whole-file envelope landed at block 0, not block 2!)
        assert!(th.seek(0));
        let mut hdr = [0u8; 4];
        assert!(th.read(&mut hdr));
        assert_eq!(hdr, 0x9E2A_83C1u32.to_le_bytes());

        let cm = client.metrics();
        assert_eq!(cm.texwire_decoded_blocks, 1);
        assert!(cm.wire_bytes_fetched > 0);
        assert_eq!(srv.stats.envelope_responses.load(std::sync::atomic::Ordering::Relaxed), 1);

        client.shutdown();
        srv.stop();
        let _ = fs::remove_dir_all(&base);
    }
}
