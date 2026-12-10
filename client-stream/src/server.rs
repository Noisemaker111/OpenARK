//! Live UE 5.8.3 IoStore HTTP/1.1 Block-Streaming Server & Keep-Alive Client.
//! Serves raw `.ucas` blocks via HTTP/1.1 keep-alive (single block, HTTP Range, and multi-block batch)
//! matching UE 5.8.3 `FOnDemandHttpIoDispatcher` semantics, with optional Zstd wire compression
//! and optional calibrated WAN RTT simulation for real-network latency benchmarks.

use crate::cache::{PersistentDiskLru, PersistentLruMetrics};
use crate::origin::{coalesce_block_ranges, HttpOriginClient};
use crate::utoc::IoStoreContainer;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct ProxyBackend {
    pub origin: HttpOriginClient,
    pub cache: Mutex<PersistentDiskLru>,
    pub force_origin: bool,
    pub max_merge_gap_bytes: u64,
    pub max_range_bytes: u64,
}

impl ProxyBackend {
    pub fn new(origin: HttpOriginClient, cache: PersistentDiskLru, force_origin: bool) -> Self {
        Self {
            origin,
            cache: Mutex::new(cache),
            force_origin,
            max_merge_gap_bytes: 256 * 1024,
            max_range_bytes: 8 * 1024 * 1024,
        }
    }

    pub fn flush_cache(&self) -> io::Result<()> {
        if let Ok(mut guard) = self.cache.lock() {
            guard.flush_index()?;
        }
        Ok(())
    }

    pub fn cache_metrics(&self) -> Option<PersistentLruMetrics> {
        self.cache.lock().ok().map(|g| g.metrics.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireCompression {
    /// Serve raw `.ucas` bytes verbatim (zero CPU; optimal for already-Oodle-compressed blocks).
    Passthrough,
    /// Compress every block on the wire with Zstd (level 3) to benchmark wire ratio & CPU cost.
    ForceZstd,
    /// Smart mode: Zstd-compress only uncompressed blocks (`method == 0`); passthrough Oodle (`method != 0`).
    AdaptiveZstd,
}

#[derive(Debug, Default)]
pub struct ServerCounters {
    pub requests: AtomicU64,
    pub blocks_served: AtomicU64,
    pub raw_bytes_read: AtomicU64,
    pub wire_bytes_sent: AtomicU64,
    pub cache_hits: AtomicU64,
    pub origin_fetches: AtomicU64,
    pub origin_bytes_fetched: AtomicU64,
    pub hot_ranges: Mutex<HashMap<(u64, u32), u32>>,
}

const MAX_TRACKED_HOT_RANGES: usize = 16_384;

impl ServerCounters {
    pub fn record_ucas_range(&self, start: u64, len: usize) {
        if let Ok(mut map) = self.hot_ranges.lock() {
            let key = (start, len.min(u32::MAX as usize) as u32);
            if let Some(c) = map.get_mut(&key) {
                *c = c.saturating_add(1);
            } else if map.len() < MAX_TRACKED_HOT_RANGES {
                map.insert(key, 1);
            }
        }
    }

    pub fn snapshot_top_hot_ranges(&self, max_top: usize) -> (usize, Vec<serde_json::Value>) {
        let Ok(map) = self.hot_ranges.lock() else {
            return (0, Vec::new());
        };
        let unique = map.len();
        let mut items: Vec<((u64, u32), u32)> = map.iter().map(|(&k, &v)| (k, v)).collect();
        drop(map);
        items.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.0.cmp(&b.0.0)));
        items.truncate(max_top);
        let json = items
            .into_iter()
            .map(|((off, len), n)| {
                serde_json::json!({
                    "off": format!("0x{:x}", off),
                    "len": len,
                    "n": n,
                })
            })
            .collect();
        (unique, json)
    }
}

pub struct LiveIoStoreServer {
    pub addr: SocketAddr,
    pub counters: Arc<ServerCounters>,
    pub proxy: Option<Arc<ProxyBackend>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LiveIoStoreServer {
    /// Start a live multi-threaded HTTP/1.1 keep-alive IoStore block server bound to `bind_addr`.
    pub fn start(
        containers: Arc<Vec<IoStoreContainer>>,
        bind_addr: &str,
        wire_compression: WireCompression,
        simulated_rtt_ms: u64,
    ) -> io::Result<Self> {
        Self::start_with_proxy(containers, bind_addr, wire_compression, simulated_rtt_ms, None)
    }

    /// Start a live IoStore server with an optional upstream HTTP origin + persistent bounded disk LRU cache.
    pub fn start_with_proxy(
        containers: Arc<Vec<IoStoreContainer>>,
        bind_addr: &str,
        wire_compression: WireCompression,
        simulated_rtt_ms: u64,
        proxy: Option<Arc<ProxyBackend>>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let mut name_map = HashMap::new();
        for (i, c) in containers.iter().enumerate() {
            name_map.insert(c.name.clone(), i);
        }
        let name_map = Arc::new(name_map);
        let counters = Arc::new(ServerCounters::default());
        let stop = Arc::new(AtomicBool::new(false));

        let stop_bg = stop.clone();
        let counters_bg = counters.clone();
        let proxy_bg = proxy.clone();
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_nonblocking(false);
                        let c = containers.clone();
                        let nm = name_map.clone();
                        let cnt = counters_bg.clone();
                        let st = stop_bg.clone();
                        let px = proxy_bg.clone();
                        thread::spawn(move || {
                            let _ = handle_connection(
                                stream,
                                c,
                                nm,
                                cnt,
                                st,
                                wire_compression,
                                simulated_rtt_ms,
                                px,
                            );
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
            counters,
            proxy,
            stop,
            handle: Some(handle),
        })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake up accept loop if needed
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(ref p) = self.proxy {
            let _ = p.flush_cache();
        }
    }
}

impl Drop for LiveIoStoreServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(ref p) = self.proxy {
            let _ = p.flush_cache();
        }
    }
}

fn parse_hex_bytes<const N: usize>(hex: &str) -> Option<[u8; N]> {
    if hex.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for i in 0..N {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn read_block_resolved(
    container: &IoStoreContainer,
    ci: usize,
    bi: usize,
    open_files: &mut HashMap<usize, File>,
    proxy: &Option<Arc<ProxyBackend>>,
    counters: &ServerCounters,
) -> io::Result<Vec<u8>> {
    let use_proxy = proxy
        .as_ref()
        .is_some_and(|p| p.force_origin || container.ucas_size == 0);
    if use_proxy {
        let px = proxy.as_ref().unwrap();
        let blk = container.compression_blocks[bi];
        let comp_len = blk.compressed_size as usize;
        if let Ok(mut guard) = px.cache.lock() {
            if let Some(bytes) = guard.get(&container.name, bi as u32) {
                counters.cache_hits.fetch_add(1, Ordering::Relaxed);
                return Ok(bytes[..comp_len.min(bytes.len())].to_vec());
            }
        }
        let slot_len = container.block_slot_len(bi) as u64;
        let raw_slot = px
            .origin
            .fetch_ucas_range(&container.name, blk.offset, blk.offset + slot_len - 1)?;
        counters.origin_fetches.fetch_add(1, Ordering::Relaxed);
        counters.origin_bytes_fetched.fetch_add(raw_slot.len() as u64, Ordering::Relaxed);
        if let Ok(mut guard) = px.cache.lock() {
            let _ = guard.insert(&container.name, bi as u32, &raw_slot);
        }
        return Ok(raw_slot[..comp_len.min(raw_slot.len())].to_vec());
    }

    let f = open_files
        .entry(ci)
        .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
    container.read_raw_block(f, bi)
}

fn read_ucas_range_resolved(
    container: &IoStoreContainer,
    ci: usize,
    start: u64,
    end: u64,
    open_files: &mut HashMap<usize, File>,
    proxy: &Option<Arc<ProxyBackend>>,
    counters: &ServerCounters,
) -> io::Result<Vec<u8>> {
    let len = (end - start + 1) as usize;
    let use_proxy = proxy
        .as_ref()
        .is_some_and(|p| p.force_origin || container.ucas_size == 0);

    if !use_proxy {
        let f = open_files
            .entry(ci)
            .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
        f.seek(SeekFrom::Start(start))?;
        let mut raw = vec![0u8; len];
        f.read_exact(&mut raw)?;
        return Ok(raw);
    }

    let px = proxy.as_ref().unwrap();
    let overlapping = container.blocks_overlapping_ucas_range(start, end);
    let mut out = vec![0u8; len]; // zero-filled for exact 16-byte alignment padding
    let mut missing: Vec<(usize, u64, u32)> = Vec::new();

    {
        let mut guard = px
            .cache
            .lock()
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "cache mutex poisoned"))?;
        for &bi in &overlapping {
            let blk = container.compression_blocks[bi];
            let slot_len = container.block_slot_len(bi);
            if let Some(cached) = guard.get(&container.name, bi as u32) {
                counters.cache_hits.fetch_add(1, Ordering::Relaxed);
                copy_block_overlap(&mut out, start, end, blk.offset, &cached);
            } else {
                missing.push((bi, blk.offset, slot_len));
            }
        }
    }

    if !missing.is_empty() {
        let groups = coalesce_block_ranges(&missing, px.max_merge_gap_bytes, px.max_range_bytes);
        for g in groups {
            let fetched = px.origin.fetch_ucas_range(&container.name, g.start, g.end)?;
            counters.origin_fetches.fetch_add(1, Ordering::Relaxed);
            counters
                .origin_bytes_fetched
                .fetch_add(fetched.len() as u64, Ordering::Relaxed);

            let mut guard = px
                .cache
                .lock()
                .map_err(|_| io::Error::new(io::ErrorKind::Other, "cache mutex poisoned"))?;
            for (bi, blk_off, blk_sz) in g.blocks {
                let rel = (blk_off - g.start) as usize;
                let slice = &fetched[rel..rel + blk_sz as usize];
                let _ = guard.insert(&container.name, bi as u32, slice);
                copy_block_overlap(&mut out, start, end, blk_off, slice);
            }
            if guard.has_unflushed_bin_entries() {
                let _ = guard.flush_bin_index();
            }
        }
    }

    Ok(out)
}

fn copy_block_overlap(out: &mut [u8], req_start: u64, req_end: u64, blk_off: u64, blk_bytes: &[u8]) {
    let blk_end_excl = blk_off + blk_bytes.len() as u64;
    let ov_start = req_start.max(blk_off);
    let ov_end = (req_end + 1).min(blk_end_excl);
    if ov_end > ov_start {
        let copy_len = (ov_end - ov_start) as usize;
        let dst_off = (ov_start - req_start) as usize;
        let src_off = (ov_start - blk_off) as usize;
        out[dst_off..dst_off + copy_len].copy_from_slice(&blk_bytes[src_off..src_off + copy_len]);
    }
}

fn handle_connection(
    stream: TcpStream,
    containers: Arc<Vec<IoStoreContainer>>,
    name_map: Arc<HashMap<String, usize>>,
    counters: Arc<ServerCounters>,
    stop: Arc<AtomicBool>,
    wire_compression: WireCompression,
    simulated_rtt_ms: u64,
    proxy: Option<Arc<ProxyBackend>>,
) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    // Keep open `.ucas` file handles per connection to eliminate OpenFile syscall overhead.
    let mut open_files: HashMap<usize, File> = HashMap::new();

    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let req_line = line.trim();
        if req_line.is_empty() {
            continue;
        }
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();

        let mut content_length: usize = 0;
        let mut range_header: Option<(u64, u64)> = None;
        loop {
            line.clear();
            let hn = reader.read_line(&mut line)?;
            if hn == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                if kl == "content-length" {
                    content_length = vt.parse().unwrap_or(0);
                } else if kl == "range" {
                    if let Some(spec) = vt.strip_prefix("bytes=") {
                        if let Some((s, e)) = spec.split_once('-') {
                            if let (Ok(start), Ok(end)) = (s.parse::<u64>(), e.parse::<u64>()) {
                                range_header = Some((start, end));
                            }
                        }
                    }
                }
            }
        }

        let mut req_body = Vec::new();
        if content_length > 0 {
            req_body.resize(content_length, 0);
            reader.read_exact(&mut req_body)?;
        }

        // Simulate calibrated one-way+return WAN RTT when benchmarking real-network latency profiles.
        if simulated_rtt_ms > 0 {
            thread::sleep(Duration::from_millis(simulated_rtt_ms));
        }

        counters.requests.fetch_add(1, Ordering::Relaxed);

        if method == "GET" && path == "/health" {
            write_response(&mut writer, "200 OK", "application/json", "identity", b"{\"ok\":true}")?;
            continue;
        }

        if method == "GET" && path == "/stats" {
            let (unique_ranges, top_hot_ranges) = counters.snapshot_top_hot_ranges(8);
            let body = serde_json::json!({
                "requests": counters.requests.load(Ordering::Relaxed),
                "blocks_served": counters.blocks_served.load(Ordering::Relaxed),
                "raw_bytes_read": counters.raw_bytes_read.load(Ordering::Relaxed),
                "wire_bytes_sent": counters.wire_bytes_sent.load(Ordering::Relaxed),
                "cache_hits": counters.cache_hits.load(Ordering::Relaxed),
                "origin_fetches": counters.origin_fetches.load(Ordering::Relaxed),
                "origin_bytes_fetched": counters.origin_bytes_fetched.load(Ordering::Relaxed),
                "unique_ranges": unique_ranges,
                "top_hot_ranges": top_hot_ranges,
                "cache": proxy.as_ref().and_then(|p| p.cache_metrics()),
            })
            .to_string();
            write_response(&mut writer, "200 OK", "application/json", "identity", body.as_bytes())?;
            continue;
        }

        // GET /block/<container_idx|name>/<block_idx>
        if method == "GET" && path.starts_with("/block/") {
            let rest = &path["/block/".len()..];
            if let Some((c_str, b_str)) = rest.split_once('/') {
                let c_idx = c_str
                    .parse::<usize>()
                    .ok()
                    .or_else(|| name_map.get(c_str).copied());
                let b_idx = b_str.parse::<usize>().ok();
                if let (Some(ci), Some(bi)) = (c_idx, b_idx) {
                    if let Some(container) = containers.get(ci) {
                        if let Some(blk) = container.compression_blocks.get(bi) {
                            let raw = read_block_resolved(
                                container,
                                ci,
                                bi,
                                &mut open_files,
                                &proxy,
                                &counters,
                            )?;
                            counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                            counters.raw_bytes_read.fetch_add(raw.len() as u64, Ordering::Relaxed);

                            let (encoding, payload) = maybe_compress(&raw, blk.compression_method_index, wire_compression)?;
                            counters.wire_bytes_sent.fetch_add(payload.len() as u64, Ordering::Relaxed);
                            write_response(&mut writer, "200 OK", "application/octet-stream", encoding, &payload)?;
                            continue;
                        }
                    }
                }
            }
            write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"not found")?;
            continue;
        }

        // GET /ucas/<container_idx|name> with Range: bytes=start-end (matches UE5 FOnDemandHttpIoDispatcher!)
        if method == "GET" && path.starts_with("/ucas/") {
            let c_str = &path["/ucas/".len()..];
            let c_idx = c_str
                .parse::<usize>()
                .ok()
                .or_else(|| name_map.get(c_str).copied());
            if let (Some(ci), Some((start, end))) = (c_idx, range_header) {
                if let Some(container) = containers.get(ci) {
                    let eff_size = container.effective_ucas_size();
                    if end >= start && end < eff_size {
                        let len = (end - start + 1) as usize;
                        let raw = read_ucas_range_resolved(
                            container,
                            ci,
                            start,
                            end,
                            &mut open_files,
                            &proxy,
                            &counters,
                        )?;
                        counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                        counters.raw_bytes_read.fetch_add(len as u64, Ordering::Relaxed);
                        counters.wire_bytes_sent.fetch_add(len as u64, Ordering::Relaxed);
                        counters.record_ucas_range(start, len);
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                            start, end, eff_size, len
                        );
                        writer.write_all(hdr.as_bytes())?;
                        writer.write_all(&raw)?;
                        writer.flush()?;
                        continue;
                    }
                }
            }
            write_response(&mut writer, "416 Range Not Satisfiable", "text/plain", "identity", b"bad range")?;
            continue;
        }

        // GET /chunk/<container>/<chunk_id_hex> or GET /ias/<container>/<io_hash_hex>.iochunk
        if method == "GET" && (path.starts_with("/chunk/") || path.starts_with("/ias/")) {
            let is_ias = path.starts_with("/ias/");
            let rest = &path[if is_ias { "/ias/".len() } else { "/chunk/".len() }..];
            if let Some((c_str, raw_key)) = rest.split_once('/') {
                let c_idx = c_str
                    .parse::<usize>()
                    .ok()
                    .or_else(|| name_map.get(c_str).copied());
                let key = raw_key.strip_suffix(".iochunk").unwrap_or(raw_key);
                if let Some(ci) = c_idx {
                    if let Some(container) = containers.get(ci) {
                        let entry_idx = if is_ias {
                            parse_hex_bytes::<20>(key).and_then(|h| container.find_entry_by_io_hash(h))
                        } else {
                            parse_hex_bytes::<12>(key).and_then(|id| container.find_entry_by_chunk_id(id))
                        };
                        if let Some(ei) = entry_idx {
                            if let Some(blk_range) = container.blocks_for_entry(ei) {
                                if blk_range.start < blk_range.end {
                                    let first = container.compression_blocks[blk_range.start];
                                    let last = container.compression_blocks[blk_range.end - 1];
                                    let base = first.offset;
                                    let span = last.offset + last.compressed_size as u64 - base;
                                    let (sub_s, sub_e) = range_header
                                        .map(|(s, e)| (s, e.min(span - 1)))
                                        .unwrap_or((0, span - 1));
                                    if sub_s <= sub_e && sub_e < span {
                                        let raw = read_ucas_range_resolved(
                                            container,
                                            ci,
                                            base + sub_s,
                                            base + sub_e,
                                            &mut open_files,
                                            &proxy,
                                            &counters,
                                        )?;
                                        counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                                        counters.raw_bytes_read.fetch_add(raw.len() as u64, Ordering::Relaxed);
                                        counters.wire_bytes_sent.fetch_add(raw.len() as u64, Ordering::Relaxed);
                                        if range_header.is_some() {
                                            let hdr = format!(
                                                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                                sub_s, sub_e, span, raw.len()
                                            );
                                            writer.write_all(hdr.as_bytes())?;
                                            writer.write_all(&raw)?;
                                            writer.flush()?;
                                        } else {
                                            write_response(&mut writer, "200 OK", "application/octet-stream", "identity", &raw)?;
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"chunk not found")?;
            continue;
        }

        // POST /batch — body is N * 6 bytes: [u16 LE container_idx, u32 LE block_idx]
        // Response is N * (u32 LE len + raw/compressed block bytes) — coalesces RTTs into 1 round trip!
        if method == "POST" && path == "/batch" && req_body.len() % 6 == 0 {
            let count = req_body.len() / 6;
            let mut out = Vec::with_capacity(count * 32 * 1024);
            let mut raw_total = 0u64;
            for chunk in req_body.chunks_exact(6) {
                let ci = u16::from_le_bytes([chunk[0], chunk[1]]) as usize;
                let bi = u32::from_le_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]) as usize;
                if let Some(container) = containers.get(ci) {
                    if bi < container.compression_blocks.len() {
                        let raw = read_block_resolved(
                            container,
                            ci,
                            bi,
                            &mut open_files,
                            &proxy,
                            &counters,
                        )?;
                        raw_total += raw.len() as u64;
                        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                        out.extend_from_slice(&raw);
                        continue;
                    }
                }
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            counters.blocks_served.fetch_add(count as u64, Ordering::Relaxed);
            counters.raw_bytes_read.fetch_add(raw_total, Ordering::Relaxed);
            let (encoding, payload) = match wire_compression {
                WireCompression::ForceZstd => ("zstd", zenzstd::compress(&out, zenzstd::CompressionLevel::Default)),
                _ => ("identity", out),
            };
            counters.wire_bytes_sent.fetch_add(payload.len() as u64, Ordering::Relaxed);
            write_response(&mut writer, "200 OK", "application/octet-stream", encoding, &payload)?;
            continue;
        }

        write_response(&mut writer, "404 Not Found", "text/plain", "identity", b"unknown route")?;
    }
    Ok(())
}

fn maybe_compress(
    raw: &[u8],
    method_idx: u8,
    mode: WireCompression,
) -> io::Result<(&'static str, Vec<u8>)> {
    match mode {
        WireCompression::Passthrough => Ok(("identity", raw.to_vec())),
        WireCompression::ForceZstd => Ok(("zstd", zenzstd::compress(raw, zenzstd::CompressionLevel::Default))),
        WireCompression::AdaptiveZstd => {
            if method_idx == 0 {
                Ok(("zstd", zenzstd::compress(raw, zenzstd::CompressionLevel::Default)))
            } else {
                Ok(("identity", raw.to_vec()))
            }
        }
    }
}

fn write_response(
    w: &mut TcpStream,
    status: &str,
    content_type: &str,
    content_encoding: &str,
    body: &[u8],
) -> io::Result<()> {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Encoding: {content_encoding}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
        body.len()
    );
    w.write_all(hdr.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// Persistent HTTP/1.1 keep-alive client for fetching blocks and batches with zero TCP handshake churn.
pub struct StreamHttpClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

#[derive(Debug, Clone, Copy)]
pub struct FetchStat {
    pub latency_us: u64,
    pub wire_bytes: usize,
    pub raw_bytes: usize,
}

impl StreamHttpClient {
    pub fn connect(addr: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true)?;
        let writer = stream.try_clone()?;
        let reader = BufReader::with_capacity(256 * 1024, stream);
        Ok(Self { writer, reader })
    }

    pub fn fetch_block(&mut self, container_idx: usize, block_idx: usize) -> io::Result<(Vec<u8>, FetchStat)> {
        let t0 = Instant::now();
        let req = format!(
            "GET /block/{container_idx}/{block_idx} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
        );
        self.writer.write_all(req.as_bytes())?;
        self.writer.flush()?;

        let (encoding, body) = self.read_response()?;
        let wire_bytes = body.len();
        let data = if encoding == "zstd" {
            zenzstd::decompress(&body, 64 * 1024 * 1024)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
        } else {
            body
        };
        let latency_us = t0.elapsed().as_micros() as u64;
        let raw_bytes = data.len();
        Ok((
            data,
            FetchStat {
                latency_us,
                wire_bytes,
                raw_bytes,
            },
        ))
    }

    pub fn fetch_ucas_range(
        &mut self,
        container_idx: usize,
        start: u64,
        end: u64,
    ) -> io::Result<(Vec<u8>, FetchStat)> {
        let t0 = Instant::now();
        let req = format!(
            "GET /ucas/{container_idx} HTTP/1.1\r\nHost: localhost\r\nRange: bytes={start}-{end}\r\nConnection: keep-alive\r\n\r\n"
        );
        self.writer.write_all(req.as_bytes())?;
        self.writer.flush()?;

        let (_enc, body) = self.read_response()?;
        let latency_us = t0.elapsed().as_micros() as u64;
        let len = body.len();
        Ok((
            body,
            FetchStat {
                latency_us,
                wire_bytes: len,
                raw_bytes: len,
            },
        ))
    }

    pub fn fetch_batch(&mut self, keys: &[(u16, u32)]) -> io::Result<(Vec<Vec<u8>>, FetchStat)> {
        let t0 = Instant::now();
        let mut req_body = Vec::with_capacity(keys.len() * 6);
        for &(ci, bi) in keys {
            req_body.extend_from_slice(&ci.to_le_bytes());
            req_body.extend_from_slice(&bi.to_le_bytes());
        }
        let hdr = format!(
            "POST /batch HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            req_body.len()
        );
        self.writer.write_all(hdr.as_bytes())?;
        self.writer.write_all(&req_body)?;
        self.writer.flush()?;

        let (encoding, wire) = self.read_response()?;
        let wire_bytes = wire.len();
        let raw_buf = if encoding == "zstd" {
            zenzstd::decompress(&wire, 64 * 1024 * 1024)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
        } else {
            wire
        };

        let mut blocks = Vec::with_capacity(keys.len());
        let mut pos = 0usize;
        let mut raw_bytes = 0usize;
        for _ in 0..keys.len() {
            let len = u32::from_le_bytes(raw_buf[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            let slice = raw_buf[pos..pos + len].to_vec();
            pos += len;
            raw_bytes += len;
            blocks.push(slice);
        }
        let latency_us = t0.elapsed().as_micros() as u64;
        Ok((
            blocks,
            FetchStat {
                latency_us,
                wire_bytes,
                raw_bytes,
            },
        ))
    }

    fn read_response(&mut self) -> io::Result<(String, Vec<u8>)> {
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        if line.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty http status"));
        }
        let mut content_len = 0usize;
        let mut encoding = String::from("identity");
        loop {
            line.clear();
            self.reader.read_line(&mut line)?;
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                if kl == "content-length" {
                    content_len = v.trim().parse().unwrap_or(0);
                } else if kl == "content-encoding" {
                    encoding = v.trim().to_ascii_lowercase();
                }
            }
        }
        let mut body = vec![0u8; content_len];
        self.reader.read_exact(&mut body)?;
        Ok((encoding, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_counters_track_and_rank_top_hot_ucas_ranges() {
        let counters = ServerCounters::default();
        for _ in 0..4 {
            counters.record_ucas_range(0x5135c0000, 262_144);
        }
        for _ in 0..2 {
            counters.record_ucas_range(0x4c680000, 262_144);
        }
        counters.record_ucas_range(0x59040000, 262_144);

        let (unique, top) = counters.snapshot_top_hot_ranges(2);
        assert_eq!(unique, 3);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0]["off"], "0x5135c0000");
        assert_eq!(top[0]["len"], 262_144);
        assert_eq!(top[0]["n"], 4);
        assert_eq!(top[1]["off"], "0x4c680000");
        assert_eq!(top[1]["n"], 2);
    }
}
