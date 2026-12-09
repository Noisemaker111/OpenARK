//! Live UE 5.8.3 IoStore HTTP/1.1 Block-Streaming Server & Keep-Alive Client.
//! Serves raw `.ucas` blocks via HTTP/1.1 keep-alive (single block, HTTP Range, and multi-block batch)
//! matching UE 5.8.3 `FOnDemandHttpIoDispatcher` semantics, with optional Zstd wire compression
//! and optional calibrated WAN RTT simulation for real-network latency benchmarks.

use crate::utoc::IoStoreContainer;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
}

pub struct LiveIoStoreServer {
    pub addr: SocketAddr,
    pub counters: Arc<ServerCounters>,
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
                        thread::spawn(move || {
                            let _ = handle_connection(stream, c, nm, cnt, st, wire_compression, simulated_rtt_ms);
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
    }
}

impl Drop for LiveIoStoreServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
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

        // GET /block/<container_idx>/<block_idx>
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
                            let f = open_files
                                .entry(ci)
                                .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
                            let raw = container.read_raw_block(f, bi)?;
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

        // GET /ucas/<container_idx> with Range: bytes=start-end (matches UE5 FOnDemandHttpIoDispatcher!)
        if method == "GET" && path.starts_with("/ucas/") {
            let c_str = &path["/ucas/".len()..];
            let c_idx = c_str
                .parse::<usize>()
                .ok()
                .or_else(|| name_map.get(c_str).copied());
            if let (Some(ci), Some((start, end))) = (c_idx, range_header) {
                if let Some(container) = containers.get(ci) {
                    if end >= start && end < container.ucas_size {
                        let len = (end - start + 1) as usize;
                        let f = open_files
                            .entry(ci)
                            .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
                        f.seek(SeekFrom::Start(start))?;
                        let mut raw = vec![0u8; len];
                        f.read_exact(&mut raw)?;
                        counters.blocks_served.fetch_add(1, Ordering::Relaxed);
                        counters.raw_bytes_read.fetch_add(len as u64, Ordering::Relaxed);
                        counters.wire_bytes_sent.fetch_add(len as u64, Ordering::Relaxed);
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                            start, end, container.ucas_size, len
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
                        let f = open_files
                            .entry(ci)
                            .or_insert_with(|| File::open(&container.ucas_path).expect("open ucas"));
                        let raw = container.read_raw_block(f, bi)?;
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
