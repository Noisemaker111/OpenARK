//! Cold-traversal readahead benchmark: replays a real `FIoDispatcher` demand trace through the full
//! client-stream proxy (HTTP -> ProxyBackend -> PersistentDiskLru) against a simulated SteamPipe origin
//! with a fixed round trip and the measured Steam CDN bandwidth, with readahead off vs on.
//!
//! Trace source: the persistent LRU index of a real ASA session (`stream-cache/lru_index.json`). Each
//! entry carries the generation of its last access, so sorting by generation recovers the order the game
//! touched blocks; consecutive blocks in the same 256 KiB `.ucas` window collapse into one demand read,
//! exactly the read shape `virtual_ucas.rs` issues.

use crate::cache::PersistentDiskLru;
use crate::origin::HttpOriginClient;
use crate::readahead::{ReadaheadConfig, ReadaheadMetrics};
use crate::server::{LiveIoStoreServer, ProxyBackend, StreamHttpClient, WireCompression};
use crate::utoc::IoStoreContainer;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const READ_WINDOW_BYTES: u64 = 256 * 1024;
/// Measured cold Steam CDN throughput per connection (`docs/ASA_LIVE_STREAMING_AND_JOIN.md`, 18.17 MB/s).
pub const STEAM_CDN_STREAM_BYTES_PER_S: f64 = 18.17e6;
/// Measured aggregate link to Jon's PC (`client-seed/SEED_REPORT.md`, 8-stream 70.4 MB/s).
pub const LINK_BYTES_PER_S: f64 = 70.4e6;

/// Deterministic content for virtual `.ucas` byte `off`, so every byte the proxy returns is checkable.
pub fn synth_byte(off: u64) -> u8 {
    let mut z = (off >> 3).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> ((off & 7) * 8)) as u8
}

fn synth_fill(start: u64, buf: &mut [u8]) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = synth_byte(start + i as u64);
    }
}

/// HTTP Range origin that answers `GET /ucas/<any>` after one round trip plus transfer time on a per-
/// connection pipe that shares one aggregate link (so prefetch bytes really compete with demand bytes).
pub struct SimOrigin {
    pub addr: SocketAddr,
    pub requests: Arc<AtomicU64>,
    pub bytes: Arc<AtomicU64>,
    /// Bytes served that overlap a range already served earlier (single-flight violations).
    pub duplicate_bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Served {
    ranges: Vec<(u64, u64)>,
}

impl Served {
    fn overlap_then_add(&mut self, s: u64, e: u64) -> u64 {
        let mut dup = 0u64;
        for &(a, b) in &self.ranges {
            let (lo, hi) = (a.max(s), b.min(e));
            if hi >= lo {
                dup += hi - lo + 1;
            }
        }
        self.ranges.push((s, e));
        dup
    }
}

impl SimOrigin {
    pub fn start(rtt: Duration, stream_bytes_per_s: f64, link_bytes_per_s: f64) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let duplicate_bytes = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let active_flows = Arc::new(AtomicU64::new(0));
        let served = Arc::new(Mutex::new(Served::default()));
        let (rq, by, dup, st) = (requests.clone(), bytes.clone(), duplicate_bytes.clone(), stop.clone());
        let handle = thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_nodelay(true);
                        let ctx = SimCtx {
                            rtt,
                            stream_bps: stream_bytes_per_s,
                            link_bps: link_bytes_per_s,
                            requests: rq.clone(),
                            bytes: by.clone(),
                            duplicate_bytes: dup.clone(),
                            stop: st.clone(),
                            active_flows: active_flows.clone(),
                            served: served.clone(),
                        };
                        thread::spawn(move || {
                            let _ = serve_sim(s, &ctx);
                        });
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr,
            requests,
            bytes,
            duplicate_bytes,
            stop,
            handle: Some(handle),
        })
    }
}

struct SimCtx {
    rtt: Duration,
    stream_bps: f64,
    link_bps: f64,
    requests: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    duplicate_bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    active_flows: Arc<AtomicU64>,
    served: Arc<Mutex<Served>>,
}

impl Drop for SimOrigin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_sim(stream: TcpStream, ctx: &SimCtx) -> io::Result<()> {
    let mut w = stream.try_clone()?;
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    while !ctx.stop.load(Ordering::Relaxed) {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let mut range: Option<(u64, u64)> = None;
        loop {
            line.clear();
            if r.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("range") {
                    if let Some((s, e)) = v.trim().trim_start_matches("bytes=").split_once('-') {
                        if let (Ok(s), Ok(e)) = (s.parse(), e.parse()) {
                            range = Some((s, e));
                        }
                    }
                }
            }
        }
        let t_arrive = Instant::now();
        let Some((s, e)) = range.filter(|(s, e)| e >= s) else {
            w.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n")?;
            continue;
        };
        let len = (e - s + 1) as usize;
        let mut body = vec![0u8; len];
        synth_fill(s, &mut body);
        ctx.requests.fetch_add(1, Ordering::Relaxed);
        ctx.bytes.fetch_add(len as u64, Ordering::Relaxed);
        let dup = ctx.served.lock().unwrap().overlap_then_add(s, e);
        ctx.duplicate_bytes.fetch_add(dup, Ordering::Relaxed);
        // Fair share of the link among transfers active at arrival (TCP-like processor sharing),
        // never faster than one CDN connection.
        let flows = ctx.active_flows.fetch_add(1, Ordering::Relaxed) + 1;
        let rate = ctx.stream_bps.min(ctx.link_bps / flows as f64);
        let deliver = t_arrive + Duration::from_secs_f64(len as f64 / rate) + ctx.rtt;
        let now = Instant::now();
        if deliver > now {
            thread::sleep(deliver - now);
        }
        ctx.active_flows.fetch_sub(1, Ordering::Relaxed);
        let hdr = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/*\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
        );
        w.write_all(hdr.as_bytes())?;
        w.write_all(&body)?;
        w.flush()?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct LruIndexFile {
    entries: Vec<LruIndexEntry>,
}

#[derive(serde::Deserialize)]
struct LruIndexEntry {
    container: String,
    block_idx: u32,
    last_used_gen: u64,
}

/// Recover the demand read sequence (256 KiB window indices) from a real `lru_index.json`.
pub fn load_lru_trace_windows(index_json: &Path, container: &IoStoreContainer) -> io::Result<Vec<u64>> {
    let raw = std::fs::read(index_json)?;
    let idx: LruIndexFile =
        serde_json::from_slice(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let mut es: Vec<LruIndexEntry> = idx
        .entries
        .into_iter()
        .filter(|e| e.container == container.name && (e.block_idx as usize) < container.compression_blocks.len())
        .collect();
    es.sort_by_key(|e| e.last_used_gen);
    let mut windows: Vec<u64> = Vec::new();
    for e in es {
        let w = container.compression_blocks[e.block_idx as usize].offset / READ_WINDOW_BYTES;
        if windows.last() != Some(&w) {
            windows.push(w);
        }
    }
    Ok(windows)
}

/// Inclusive block range `[s, e]` each 256 KiB window read touches.
pub fn windows_to_block_reads(container: &IoStoreContainer, windows: &[u64]) -> Vec<(u32, u32)> {
    let eff = container.effective_ucas_size();
    windows
        .iter()
        .filter_map(|&w| {
            let start = w * READ_WINDOW_BYTES;
            let end = (start + READ_WINDOW_BYTES).min(eff).checked_sub(1)?;
            let b = container.blocks_overlapping_ucas_range(start, end);
            Some((*b.first()? as u32, *b.last()? as u32))
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct TraceBenchConfig {
    pub rtt: Duration,
    pub stream_bytes_per_s: f64,
    pub link_bytes_per_s: f64,
    /// Game-side work per 256 KiB read (Oodle decode + serialize) before the next read is issued.
    pub consume: Duration,
    pub cache_cap_bytes: u64,
    pub readahead: Option<ReadaheadConfig>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TraceBenchReport {
    pub mode: String,
    pub reads: usize,
    pub rtt_ms: f64,
    pub stall_p50_ms: f64,
    pub stall_p95_ms: f64,
    pub stall_p99_ms: f64,
    pub stall_mean_ms: f64,
    pub stall_max_ms: f64,
    pub reads_stalled_over_5ms: usize,
    /// Reads that continue the previous read (`window + 1`) vs reads that jump: what prediction can reach.
    pub seq_reads: usize,
    pub seq_stall_p50_ms: f64,
    pub seq_stall_p95_ms: f64,
    pub jump_reads: usize,
    pub jump_stall_p50_ms: f64,
    /// `(position in run, reads, mean stall ms)`; position 1 = the read right after a jump.
    pub stall_by_run_pos: Vec<(usize, usize, f64)>,
    pub total_stall_ms: f64,
    pub wall_ms: f64,
    pub demand_bytes: u64,
    pub origin_requests: u64,
    pub origin_bytes: u64,
    pub origin_duplicate_bytes: u64,
    pub demand_origin_requests: u64,
    pub prefetch_origin_requests: u64,
    pub prefetch_origin_bytes: u64,
    pub demand_joined_prefetch: u64,
    /// Conservative: predictions still in flight at the end of the run count as wasted.
    pub usefulness_pct: f64,
    /// Over settled predictions only (consumed or wasted).
    pub settled_usefulness_pct: f64,
    pub readahead: Option<ReadaheadMetrics>,
    pub cache_cap_bytes: u64,
    pub cache_used_bytes: u64,
    pub cache_file_bytes: u64,
    pub cache_evictions: u64,
    pub parity_ok: bool,
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Replay `windows` (demand reads, in order) of `containers[0]` through a fresh proxy + empty LRU.
pub fn run_trace_bench(
    containers: Arc<Vec<IoStoreContainer>>,
    windows: &[u64],
    cfg: &TraceBenchConfig,
) -> io::Result<TraceBenchReport> {
    let origin = SimOrigin::start(cfg.rtt, cfg.stream_bytes_per_s, cfg.link_bytes_per_s)?;
    static RUN: AtomicU64 = AtomicU64::new(0);
    let cache_dir = std::env::temp_dir().join(format!(
        "asa_readahead_bench_{}_{}",
        std::process::id(),
        RUN.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&cache_dir);
    let ram = (cfg.cache_cap_bytes / 4).max(1);
    let lru = PersistentDiskLru::open(&cache_dir, cfg.cache_cap_bytes, ram)?;
    let oc = HttpOriginClient::new(&format!("http://{}", origin.addr))?;
    let proxy = match &cfg.readahead {
        Some(ra) => ProxyBackend::with_readahead(oc, lru, true, containers.clone(), ra.clone()),
        None => Arc::new(ProxyBackend::new(oc, lru, true)),
    };
    let srv = LiveIoStoreServer::start_with_proxy(
        containers.clone(),
        "127.0.0.1:0",
        WireCompression::Passthrough,
        0,
        Some(proxy.clone()),
    )?;
    let c = &containers[0];
    let eff = c.effective_ucas_size();
    let mut client = StreamHttpClient::connect(srv.addr)?;
    let mut stalls = Vec::with_capacity(windows.len());
    let mut parity_ok = true;
    let mut demand_bytes = 0u64;
    let t_all = Instant::now();
    for &w in windows {
        let start = w * READ_WINDOW_BYTES;
        let end = (start + READ_WINDOW_BYTES).min(eff) - 1;
        let t0 = Instant::now();
        let (got, _) = client.fetch_ucas_range(0, start, end)?;
        stalls.push(t0.elapsed().as_secs_f64() * 1000.0);
        demand_bytes += got.len() as u64;
        // Expected: synthetic origin bytes inside every block slot, zero padding elsewhere.
        let mut expected = vec![0u8; (end - start + 1) as usize];
        for bi in c.blocks_overlapping_ucas_range(start, end) {
            let off = c.compression_blocks[bi].offset;
            let slot_end = off + c.block_slot_len(bi) as u64;
            let (a, b) = (off.max(start), slot_end.min(end + 1));
            if b > a {
                synth_fill(a, &mut expected[(a - start) as usize..(b - start) as usize]);
            }
        }
        if got != expected {
            parity_ok = false;
        }
        if !cfg.consume.is_zero() {
            thread::sleep(cfg.consume);
        }
    }
    let wall_ms = t_all.elapsed().as_secs_f64() * 1000.0;

    let stats = proxy.readahead_stats();
    let ra = proxy.readahead.as_ref().map(|sh| sh.state.lock().unwrap().snapshot());
    let cm = proxy.cache_metrics().unwrap_or_default();
    srv.shutdown();
    drop(proxy);
    let _ = std::fs::remove_dir_all(&cache_dir);

    let mut sorted = stalls.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let total: f64 = stalls.iter().sum();
    let (mut seq, mut jump): (Vec<f64>, Vec<f64>) = (Vec::new(), Vec::new());
    for (i, &s) in stalls.iter().enumerate() {
        if i > 0 && windows[i] == windows[i - 1] + 1 {
            seq.push(s);
        } else {
            jump.push(s);
        }
    }
    seq.sort_by(|a, b| a.partial_cmp(b).unwrap());
    jump.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut by_pos = [(0usize, 0f64); 7];
    let mut pos = 0usize;
    for (i, &s) in stalls.iter().enumerate() {
        pos = if i > 0 && windows[i] == windows[i - 1] + 1 {
            pos + 1
        } else {
            1
        };
        let b = &mut by_pos[pos.min(6)];
        b.0 += 1;
        b.1 += s;
    }
    let stall_by_run_pos = (1..7)
        .map(|p| (p, by_pos[p].0, round2(by_pos[p].1 / by_pos[p].0.max(1) as f64)))
        .collect();
    let get = |k: &str| stats.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    Ok(TraceBenchReport {
        mode: if cfg.readahead.is_some() {
            "readahead".into()
        } else {
            "cold_demand_only".into()
        },
        reads: windows.len(),
        rtt_ms: cfg.rtt.as_secs_f64() * 1000.0,
        stall_p50_ms: round2(pct(&sorted, 0.50)),
        stall_p95_ms: round2(pct(&sorted, 0.95)),
        stall_p99_ms: round2(pct(&sorted, 0.99)),
        stall_mean_ms: round2(total / stalls.len().max(1) as f64),
        stall_max_ms: round2(sorted.last().copied().unwrap_or(0.0)),
        reads_stalled_over_5ms: stalls.iter().filter(|&&s| s > 5.0).count(),
        seq_reads: seq.len(),
        seq_stall_p50_ms: round2(pct(&seq, 0.50)),
        seq_stall_p95_ms: round2(pct(&seq, 0.95)),
        jump_reads: jump.len(),
        jump_stall_p50_ms: round2(pct(&jump, 0.50)),
        stall_by_run_pos,
        total_stall_ms: round2(total),
        wall_ms: round2(wall_ms),
        demand_bytes,
        origin_requests: origin.requests.load(Ordering::Relaxed),
        origin_bytes: origin.bytes.load(Ordering::Relaxed),
        origin_duplicate_bytes: origin.duplicate_bytes.load(Ordering::Relaxed),
        demand_origin_requests: get("demand_origin_requests"),
        prefetch_origin_requests: get("prefetch_origin_requests"),
        prefetch_origin_bytes: get("prefetch_origin_bytes"),
        demand_joined_prefetch: get("demand_joined_prefetch"),
        usefulness_pct: ra.as_ref().map(|m| round2(m.usefulness_pct())).unwrap_or(0.0),
        settled_usefulness_pct: ra.as_ref().map(|m| round2(m.settled_usefulness_pct())).unwrap_or(0.0),
        readahead: ra,
        cache_cap_bytes: cfg.cache_cap_bytes,
        cache_used_bytes: cm.used_bytes,
        cache_file_bytes: cm.cas_file_bytes,
        cache_evictions: cm.evictions,
        parity_ok,
    })
}
