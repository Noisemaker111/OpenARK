//! HTTP/HTTPS `206 Partial Content` Range origin client & read-only HTTP Range origin server.
//!
//! Designed for static object stores like Cloudflare R2 (`$0` egress) or any HTTP/1.1 Range
//! mirror alongside the fast binary TCP RPC protocol:
//! - Persistent HTTP/1.1 `Connection: keep-alive` with exponential-backoff auto-reconnect
//! - Coalesces contiguous missing `64 KiB` blocks into ONE single `Range: bytes=start-end` GET
//! - Supports both raw static asset files AND `ark-texwire` `ChunkEnvelope` objects (`X-Ark-Codec`,
//!   `X-Ark-Texwire`, `X-Ark-Chunk-Envelope: 1`)
//! - Pluggable `HttpRangeTransport` trait so Windows builds (`ark-render`) attach zero-dep
//!   `winhttp.dll` TLS 1.3 for `https://` R2 URLs while keeping `ark-stream` 100% safe pure Rust.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::http_serve::{HttpServeConfig, HttpServeHandle};
use crate::origin::OriginIndex;
use crate::texwire_meta::{ChunkEnvelope, TexWireMeta, WireCodec};

/// Parsed `http://` or `https://` origin base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpOriginUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Leading `/` or empty string; never ends with `/`.
    pub base_path: String,
}

impl HttpOriginUrl {
    /// Parses an explicit `http://` or `https://` URL. Returns `None` for bare `host:port` / `tcp://`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let (https, rest) = if let Some(r) = s.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = s.strip_prefix("http://") {
            (false, r)
        } else {
            return None;
        };
        let (authority, path_raw) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return None;
        }
        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
            let close = after_bracket.find(']')?;
            let h = after_bracket[..close].to_string();
            let tail = &after_bracket[close + 1..];
            let p = if let Some(ps) = tail.strip_prefix(':') {
                ps.parse::<u16>().ok()?
            } else if tail.is_empty() {
                default_port
            } else {
                return None;
            };
            (h, p)
        } else if let Some((h, ps)) = authority.rsplit_once(':') {
            let p = ps.parse::<u16>().ok()?;
            (h.to_string(), p)
        } else {
            (authority.to_string(), default_port)
        };
        if host.is_empty() {
            return None;
        }
        let trimmed_path = path_raw.trim_end_matches('/');
        let base_path = if trimmed_path.is_empty() || trimmed_path == "/" {
            String::new()
        } else if trimmed_path.starts_with('/') {
            trimmed_path.to_string()
        } else {
            format!("/{trimmed_path}")
        };
        Some(Self {
            https,
            host,
            port,
            base_path,
        })
    }

    pub fn host_header(&self) -> String {
        let default_port = if self.https { 443 } else { 80 };
        if self.port == default_port {
            self.host.clone()
        } else if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Builds a percent-encoded request target path under `base_path`.
    pub fn request_path(&self, rel: &str) -> String {
        let mut out = String::with_capacity(self.base_path.len() + rel.len() + 8);
        out.push_str(&self.base_path);
        if !rel.starts_with('/') {
            out.push('/');
        }
        for b in rel.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                    out.push(b as char);
                }
                other => {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{other:02X}");
                }
            }
        }
        out
    }
}

/// Decoded HTTP response for a catalog or byte-range request.
#[derive(Clone, Debug)]
pub struct HttpRangeResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_range: Option<String>,
    pub codec_header: Option<WireCodec>,
    pub texwire_header: Option<TexWireMeta>,
    pub is_chunk_envelope: bool,
}

/// Pluggable HTTP/HTTPS byte-range transport (pure-Rust HTTP/1.1 by default; WinHTTP for `https://`).
pub trait HttpRangeTransport: Send + Sync {
    fn get(
        &self,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> io::Result<HttpRangeResponse>;

    fn reconnect_count(&self) -> u64 {
        0
    }
}

/// Exponential backoff settings shared by TCP RPC and HTTP Range transports.
#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub connect_timeout: Duration,
    pub io_timeout: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 5,
            initial_backoff_ms: 40,
            max_backoff_ms: 1_600,
            connect_timeout: Duration::from_secs(5),
            io_timeout: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    pub fn backoff_for(&self, attempt: usize) -> Duration {
        let shift = (attempt as u32).min(16);
        let ms = self
            .initial_backoff_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_backoff_ms);
        Duration::from_millis(ms)
    }
}

struct KeepAliveConn {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
}

/// Pure-Rust persistent HTTP/1.1 Keep-Alive Range client with automatic exponential-backoff reconnect.
pub struct Http1KeepAliveTransport {
    conn: Mutex<Option<KeepAliveConn>>,
    policy: RetryPolicy,
    shutdown: Arc<AtomicBool>,
    reconnects: AtomicU64,
}

impl Http1KeepAliveTransport {
    pub fn new(policy: RetryPolicy, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            conn: Mutex::new(None),
            policy,
            shutdown,
            reconnects: AtomicU64::new(0),
        }
    }

    fn dial(&self, url: &HttpOriginUrl) -> io::Result<KeepAliveConn> {
        let addr_str = if url.host.contains(':') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let addr = addr_str
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("cannot resolve {addr_str}")))?;
        let stream = TcpStream::connect_timeout(&addr, self.policy.connect_timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(self.policy.io_timeout))?;
        stream.set_write_timeout(Some(self.policy.io_timeout))?;
        let read_s = stream.try_clone()?;
        Ok(KeepAliveConn {
            reader: BufReader::with_capacity(256 * 1024, read_s),
            writer: BufWriter::with_capacity(32 * 1024, stream),
        })
    }

    fn send_once(
        conn: &mut KeepAliveConn,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> io::Result<(HttpRangeResponse, bool)> {
        write!(
            conn.writer,
            "GET {req_path} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\nAccept-Encoding: identity\r\n",
            url.host_header()
        )?;
        if let Some((start, end)) = range {
            write!(conn.writer, "Range: bytes={start}-{end}\r\n")?;
        }
        conn.writer.write_all(b"\r\n")?;
        conn.writer.flush()?;

        // Status line: HTTP/1.1 206 Partial Content
        let mut status_line = String::new();
        let n = conn.reader.read_line(&mut status_line)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "http origin closed connection before status line",
            ));
        }
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("malformed HTTP status line: {}", status_line.trim()),
                )
            })?;

        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        let mut close_after = false;
        let mut content_range: Option<String> = None;
        let mut codec_header: Option<WireCodec> = None;
        let mut texwire_header: Option<TexWireMeta> = None;
        let mut is_chunk_envelope = false;

        loop {
            let mut line = String::new();
            let got = conn.reader.read_line(&mut line)?;
            if got == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "http origin EOF inside headers",
                ));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let val = v.trim();
                match k.trim().to_ascii_lowercase().as_str() {
                    "content-length" => content_length = val.parse::<usize>().ok(),
                    "transfer-encoding" => {
                        if val.to_ascii_lowercase().contains("chunked") {
                            chunked = true;
                        }
                    }
                    "connection" => {
                        if val.to_ascii_lowercase().contains("close") {
                            close_after = true;
                        }
                    }
                    "content-range" => content_range = Some(val.to_string()),
                    "x-ark-codec" => codec_header = WireCodec::from_str_tag(val),
                    "x-ark-texwire" => texwire_header = TexWireMeta::from_header_value(val).ok(),
                    "x-ark-chunk-envelope" => {
                        is_chunk_envelope = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    _ => {}
                }
            }
        }

        let body = if chunked {
            read_chunked_body(&mut conn.reader)?
        } else if let Some(len) = content_length {
            let mut buf = vec![0u8; len];
            conn.reader.read_exact(&mut buf)?;
            buf
        } else {
            let mut buf = Vec::new();
            conn.reader.read_to_end(&mut buf)?;
            close_after = true;
            buf
        };

        Ok((
            HttpRangeResponse {
                status,
                body,
                content_range,
                codec_header,
                texwire_header,
                is_chunk_envelope,
            },
            close_after,
        ))
    }
}

pub(crate) fn read_chunked_body(r: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut sz_line = String::new();
        if r.read_line(&mut sz_line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF in chunked body",
            ));
        }
        let hex = sz_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let sz = usize::from_str_radix(hex, 16).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad chunked size '{hex}': {e}"),
            )
        })?;
        if sz == 0 {
            // Drain trailing CRLF / trailer headers until blank line.
            loop {
                let mut t = String::new();
                if r.read_line(&mut t)? == 0 || t.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        let old = out.len();
        out.resize(old + sz, 0);
        r.read_exact(&mut out[old..old + sz])?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf)?;
    }
    Ok(out)
}

impl HttpRangeTransport for Http1KeepAliveTransport {
    fn get(
        &self,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> io::Result<HttpRangeResponse> {
        if url.https {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "https:// origin requires a TLS/WinHTTP HttpRangeTransport in OriginClientConfig",
            ));
        }

        let mut guard = self.conn.lock().unwrap();
        let mut last_err: Option<io::Error> = None;

        for attempt in 0..=self.policy.max_retries {
            if attempt > 0 {
                if self.shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(self.policy.backoff_for(attempt - 1));
            }
            if guard.is_none() {
                match self.dial(url) {
                    Ok(c) => {
                        if attempt > 0 {
                            self.reconnects.fetch_add(1, Ordering::Relaxed);
                        }
                        *guard = Some(c);
                    }
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                }
            }
            let res = Self::send_once(guard.as_mut().unwrap(), url, req_path, range);
            match res {
                Ok((resp, close_after)) => {
                    if close_after {
                        *guard = None;
                    }
                    if resp.status >= 500 && attempt < self.policy.max_retries {
                        *guard = None;
                        last_err = Some(io::Error::new(
                            io::ErrorKind::Other,
                            format!("HTTP {} from origin", resp.status),
                        ));
                        continue;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    *guard = None;
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "HTTP range request failed")))
    }

    fn reconnect_count(&self) -> u64 {
        self.reconnects.load(Ordering::Relaxed)
    }
}

// ===========================================================================
// Static R2-parity HTTP origin (thin wrapper over the production `http_serve` server)
// ===========================================================================

pub use crate::http_serve::HttpServeStats as HttpOriginServerStats;

/// Static HTTP/1.1 `206 Partial Content` Range server that behaves like a plain object store
/// (Cloudflare R2): files, Range, catalog and health only, no `/v1/blocks`. Production origins use
/// `crate::http_serve::HttpServeHandle` with `HttpServeConfig::default()`.
pub struct HttpOriginServerHandle {
    pub addr: SocketAddr,
    pub url: String,
    pub stats: Arc<HttpOriginServerStats>,
    inner: HttpServeHandle,
}

impl HttpOriginServerHandle {
    pub fn start(index: Arc<OriginIndex>, bind_addr: &str) -> io::Result<Self> {
        Self::start_with_envelopes(index, bind_addr, HashMap::new())
    }

    /// Starts a static mirror with optional `ChunkEnvelope` responses keyed by lowercase
    /// `rel_path` (e.g. simulating pre-encoded `ark-texwire` AV1/Hybrid-VL texture objects on R2).
    pub fn start_with_envelopes(
        index: Arc<OriginIndex>,
        bind_addr: &str,
        envelopes: HashMap<String, ChunkEnvelope>,
    ) -> io::Result<Self> {
        let inner = HttpServeHandle::start_with_envelopes(index, bind_addr, HttpServeConfig::static_mirror(), envelopes)?;
        Ok(Self {
            addr: inner.addr,
            url: inner.url.clone(),
            stats: Arc::clone(&inner.stats),
            inner,
        })
    }

    pub fn stop(&mut self) {
        self.inner.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_and_https_origin_urls_and_leaves_tcp_alone() {
        assert_eq!(HttpOriginUrl::parse("127.0.0.1:17780"), None);
        assert_eq!(HttpOriginUrl::parse("tcp://127.0.0.1:17780"), None);

        let u1 = HttpOriginUrl::parse("http://127.0.0.1:18080/ark/v1/").unwrap();
        assert!(!u1.https);
        assert_eq!(u1.host, "127.0.0.1");
        assert_eq!(u1.port, 18080);
        assert_eq!(u1.base_path, "/ark/v1");
        assert_eq!(u1.host_header(), "127.0.0.1:18080");
        assert_eq!(
            u1.request_path("ShooterGame/Content/My File.uasset"),
            "/ark/v1/ShooterGame/Content/My%20File.uasset"
        );

        let u2 = HttpOriginUrl::parse("https://pub-demo.r2.dev/ase").unwrap();
        assert!(u2.https);
        assert_eq!(u2.host, "pub-demo.r2.dev");
        assert_eq!(u2.port, 443);
        assert_eq!(u2.host_header(), "pub-demo.r2.dev");
        assert_eq!(u2.base_path, "/ase");
    }
}
