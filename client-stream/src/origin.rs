//! HTTP/1.1 keep-alive origin client for proxying cold `.ucas` ranges and compression blocks
//! from `client-seed/on-demand-cdn.ts` (Valve `$0` Steam CDN) or any standard HTTP Range origin.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct OriginEndpoint {
    pub host_port: String,
    pub host_header: String,
}

impl OriginEndpoint {
    /// Parse `http://127.0.0.1:8089` or `127.0.0.1:8089`.
    pub fn parse(url: &str) -> io::Result<Self> {
        let trimmed = url.trim().trim_end_matches('/');
        let without_scheme = trimmed
            .strip_prefix("http://")
            .unwrap_or(trimmed);
        if without_scheme.starts_with("https://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "OriginEndpoint expects local HTTP origin (e.g. http://127.0.0.1:8089)",
            ));
        }
        let host_port = without_scheme
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        if host_port.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty origin URL"));
        }
        Ok(Self {
            host_header: host_port.clone(),
            host_port,
        })
    }
}

struct KeepAliveConn {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl KeepAliveConn {
    fn connect(host_port: &str) -> io::Result<Self> {
        let stream = TcpStream::connect(host_port)?;
        stream.set_nodelay(true)?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let writer = stream.try_clone()?;
        let reader = BufReader::with_capacity(256 * 1024, stream);
        Ok(Self { writer, reader })
    }

    fn head_content_length(&mut self, req_bytes: &[u8]) -> io::Result<(u16, Option<u64>)> {
        self.writer.write_all(req_bytes)?;
        self.writer.flush()?;

        let mut status_line = String::new();
        let n = self.reader.read_line(&mut status_line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "origin closed connection"));
        }
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad status: {status_line}")))?;

        let mut content_len: Option<u64> = None;
        let mut line = String::new();
        loop {
            line.clear();
            let hn = self.reader.read_line(&mut line)?;
            if hn == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse::<u64>().ok();
                }
            }
        }
        Ok((status_code, content_len))
    }

    fn request(&mut self, req_bytes: &[u8]) -> io::Result<(u16, Vec<u8>)> {
        self.writer.write_all(req_bytes)?;
        self.writer.flush()?;

        let mut status_line = String::new();
        let n = self.reader.read_line(&mut status_line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "origin closed connection"));
        }
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad status: {status_line}")))?;

        let mut content_len: Option<usize> = None;
        let mut is_chunked = false;
        let mut line = String::new();
        loop {
            line.clear();
            let hn = self.reader.read_line(&mut line)?;
            if hn == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                if kl == "content-length" {
                    content_len = vt.parse::<usize>().ok();
                } else if kl == "transfer-encoding" && vt.to_ascii_lowercase().contains("chunked") {
                    is_chunked = true;
                }
            }
        }

        let body = if is_chunked {
            let mut out = Vec::new();
            loop {
                line.clear();
                self.reader.read_line(&mut line)?;
                let sz = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                if sz == 0 {
                    // consume trailing CRLF
                    line.clear();
                    let _ = self.reader.read_line(&mut line);
                    break;
                }
                let start = out.len();
                out.resize(start + sz, 0);
                self.reader.read_exact(&mut out[start..])?;
                // consume chunk CRLF
                let mut crlf = [0u8; 2];
                self.reader.read_exact(&mut crlf)?;
            }
            out
        } else {
            let len = content_len.unwrap_or(0);
            let mut buf = vec![0u8; len];
            self.reader.read_exact(&mut buf)?;
            buf
        };

        Ok((status_code, body))
    }
}

/// Pooled HTTP/1.1 keep-alive client to upstream `on-demand-cdn.ts` (or any HTTP Range origin).
pub struct HttpOriginClient {
    origin_url: String,
    endpoint: OriginEndpoint,
    pool: Mutex<Vec<KeepAliveConn>>,
}

impl HttpOriginClient {
    pub fn new(origin_url: &str) -> io::Result<Self> {
        let endpoint = OriginEndpoint::parse(origin_url)?;
        let canonical = format!("http://{}", endpoint.host_port);
        Ok(Self {
            origin_url: canonical,
            endpoint,
            pool: Mutex::new(Vec::new()),
        })
    }

    pub fn origin_url(&self) -> &str {
        &self.origin_url
    }

    fn checkout(&self) -> io::Result<KeepAliveConn> {
        if let Ok(mut guard) = self.pool.lock() {
            if let Some(conn) = guard.pop() {
                return Ok(conn);
            }
        }
        KeepAliveConn::connect(&self.endpoint.host_port)
    }

    fn checkin(&self, conn: KeepAliveConn) {
        if let Ok(mut guard) = self.pool.lock() {
            if guard.len() < 16 {
                guard.push(conn);
            }
        }
    }

    fn exec_with_retry(&self, req: &str) -> io::Result<(u16, Vec<u8>)> {
        let mut last_err = None;
        for attempt in 0..2 {
            let mut conn = if attempt == 0 {
                self.checkout()?
            } else {
                KeepAliveConn::connect(&self.endpoint.host_port)?
            };
            match conn.request(req.as_bytes()) {
                Ok(res) => {
                    self.checkin(conn);
                    return Ok(res);
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "origin request failed")))
    }

    fn exec_head_with_retry(&self, req: &str) -> io::Result<(u16, Option<u64>)> {
        let mut last_err = None;
        for attempt in 0..2 {
            let mut conn = if attempt == 0 {
                self.checkout()?
            } else {
                KeepAliveConn::connect(&self.endpoint.host_port)?
            };
            match conn.head_content_length(req.as_bytes()) {
                Ok(res) => {
                    self.checkin(conn);
                    return Ok(res);
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "origin HEAD failed")))
    }

    /// Probe exact size of a raw Depot 2399831 file (e.g. `pakchunk0-Windows.pak`) via `HEAD /file/<name>`.
    pub fn head_file_size(&self, file_name: &str) -> io::Result<u64> {
        let req = format!(
            "HEAD /file/{file_name} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.host_header
        );
        let (status, len) = self.exec_head_with_retry(&req)?;
        if status != 200 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("origin HEAD /file/{file_name} returned HTTP {status}"),
            ));
        }
        len.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("origin HEAD /file/{file_name} missing Content-Length"),
            )
        })
    }

    /// Fetch an exact inclusive byte range `[start, end]` from `GET /file/<file_name>`.
    pub fn fetch_file_range(
        &self,
        file_name: &str,
        start: u64,
        end: u64,
    ) -> io::Result<Vec<u8>> {
        let req = format!(
            "GET /file/{file_name} HTTP/1.1\r\nHost: {}\r\nRange: bytes={start}-{end}\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.host_header
        );
        let (status, body) = self.exec_with_retry(&req)?;
        if status != 206 && status != 200 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "origin HTTP {status} for /file/{file_name} bytes={start}-{end}: {}",
                    String::from_utf8_lossy(&body)
                ),
            ));
        }
        let expected = (end - start + 1) as usize;
        if body.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("origin returned {} bytes, expected {expected}", body.len()),
            ));
        }
        Ok(body)
    }

    /// Fetch an exact inclusive byte range `[start, end]` from `GET /ucas/<container_name>`.
    pub fn fetch_ucas_range(
        &self,
        container_name: &str,
        start: u64,
        end: u64,
    ) -> io::Result<Vec<u8>> {
        let req = format!(
            "GET /ucas/{container_name} HTTP/1.1\r\nHost: {}\r\nRange: bytes={start}-{end}\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.host_header
        );
        let (status, body) = self.exec_with_retry(&req)?;
        if status != 206 && status != 200 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "origin HTTP {status} for /ucas/{container_name} bytes={start}-{end}: {}",
                    String::from_utf8_lossy(&body)
                ),
            ));
        }
        let expected = (end - start + 1) as usize;
        if body.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("origin returned {} bytes, expected {expected}", body.len()),
            ));
        }
        Ok(body)
    }

    /// Fetch a single raw `.ucas` compression block from `GET /block/<container_name>/<block_idx>`.
    pub fn fetch_block(&self, container_name: &str, block_idx: usize) -> io::Result<Vec<u8>> {
        let req = format!(
            "GET /block/{container_name}/{block_idx} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.host_header
        );
        let (status, body) = self.exec_with_retry(&req)?;
        if status != 200 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "origin HTTP {status} for /block/{container_name}/{block_idx}: {}",
                    String::from_utf8_lossy(&body)
                ),
            ));
        }
        Ok(body)
    }
}

/// Coalesce sorted missing `(block_idx, offset, compressed_size)` spans into minimal contiguous HTTP Range fetches,
/// merging gaps <= `max_merge_gap_bytes` (mirrors UE 5.8 `iax.HttpIoDispatcherMaxMergeGapKiB`)
/// and capping each merged range at `max_range_bytes` (`iax.HttpIoDispatcherMaxRangeKiB`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedOriginRange {
    pub start: u64,
    pub end: u64,
    pub blocks: Vec<(usize, u64, u32)>,
}

pub fn coalesce_block_ranges(
    blocks: &[(usize, u64, u32)],
    max_merge_gap_bytes: u64,
    max_range_bytes: u64,
) -> Vec<CoalescedOriginRange> {
    if blocks.is_empty() {
        return Vec::new();
    }
    let mut sorted = blocks.to_vec();
    sorted.sort_by_key(|b| b.1);

    let mut groups: Vec<CoalescedOriginRange> = Vec::new();
    for &(bi, off, sz) in &sorted {
        if sz == 0 {
            continue;
        }
        let end = off + sz as u64 - 1;
        if let Some(last) = groups.last_mut() {
            let gap = off.saturating_sub(last.end + 1);
            let merged_len = end.max(last.end) - last.start + 1;
            if gap <= max_merge_gap_bytes && merged_len <= max_range_bytes {
                last.end = last.end.max(end);
                last.blocks.push((bi, off, sz));
                continue;
            }
        }
        groups.push(CoalescedOriginRange {
            start: off,
            end,
            blocks: vec![(bi, off, sz)],
        });
    }
    groups
}
