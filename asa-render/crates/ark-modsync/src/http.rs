// http.rs — Zero-dependency HTTP/1.1 parser/writer, Range (`206 Partial Content`) support, and SSE streaming client.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct HttpResponseHead {
    pub status: u16,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end_inclusive: u64,
}

/// Parses `Range: bytes=<start>-<end>` or `Range: bytes=<start>-` for a file of `total_len` bytes.
pub fn parse_byte_range(header: &str, total_len: u64) -> Option<Result<ByteRange, ()>> {
    let val = header.trim();
    let spec = val.strip_prefix("bytes=")?;
    if spec.contains(',') {
        // Multi-range not needed; reject cleanly with 416.
        return Some(Err(()));
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if total_len == 0 {
        return Some(Err(()));
    }
    if start_s.is_empty() {
        // Suffix range: bytes=-N
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let start = total_len.saturating_sub(suffix);
        return Some(Ok(ByteRange {
            start,
            end_inclusive: total_len - 1,
        }));
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total_len {
        return Some(Err(()));
    }
    let end_inclusive = if end_s.trim().is_empty() {
        total_len - 1
    } else {
        let parsed: u64 = end_s.trim().parse().ok()?;
        if parsed < start {
            return Some(Err(()));
        }
        parsed.min(total_len - 1)
    };
    Some(Ok(ByteRange {
        start,
        end_inclusive,
    }))
}

/// Reads an HTTP/1.1 request head from a TCP stream (header cap 16 KiB).
pub fn read_http_request(stream: &mut TcpStream) -> io::Result<Option<HttpRequest>> {
    let mut reader = BufReader::new(stream);
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line)?;
    if n == 0 {
        return Ok(None);
    }
    let mut parts = first_line.trim_end_matches(&['\r', '\n'][..]).split_whitespace();
    let Some(method) = parts.next() else {
        return Ok(None);
    };
    let Some(raw_target) = parts.next() else {
        return Ok(None);
    };
    let path = raw_target
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(raw_target)
        .to_string();

    let mut headers = HashMap::new();
    let mut total_bytes = first_line.len();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        total_bytes += n;
        if total_bytes > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    Ok(Some(HttpRequest {
        method: method.to_ascii_uppercase(),
        path,
        headers,
    }))
}

pub fn write_simple_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Parsed `http://host:port/path` endpoint.
#[derive(Debug, Clone)]
pub struct ParsedHttpUrl {
    pub host_header: String,
    pub connect_addr: String,
    pub path: String,
}

pub fn parse_http_url(url: &str) -> io::Result<ParsedHttpUrl> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("expected http:// URL, got '{url}'")))?;
    let (authority, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], stripped[idx..].to_string()),
        None => (stripped, "/".to_string()),
    };
    let connect_addr = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    Ok(ParsedHttpUrl {
        host_header: authority.to_string(),
        connect_addr,
        path,
    })
}

pub fn join_url(base: &str, suffix: &str) -> String {
    let b = base.trim_end_matches('/');
    let s = suffix.trim_start_matches('/');
    format!("{b}/{s}")
}

/// Sends an HTTP/1.1 request and returns `(response_head, buffered_reader)` positioned at the body start.
pub fn http_request_stream(
    method: &str,
    url: &str,
    extra_headers: &[(&str, &str)],
    read_timeout: Option<Duration>,
) -> io::Result<(HttpResponseHead, BufReader<TcpStream>)> {
    let parsed = parse_http_url(url)?;
    let mut stream = TcpStream::connect(&parsed.connect_addr)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(read_timeout)?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;

    let mut req = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ark-modsync/0.1\r\nConnection: close\r\n",
        parsed.path, parsed.host_header
    );
    for (k, v) in extra_headers {
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader.read_line(&mut status_line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "empty HTTP response",
        ));
    }
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed HTTP status line: {status_line:?}"),
            )
        })?;

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    Ok((HttpResponseHead { status, headers }, reader))
}

/// Performs an HTTP GET/POST and reads the entire response body into memory.
pub fn http_request_bytes(
    method: &str,
    url: &str,
    extra_headers: &[(&str, &str)],
) -> io::Result<(HttpResponseHead, Vec<u8>)> {
    let (head, mut reader) =
        http_request_stream(method, url, extra_headers, Some(Duration::from_secs(30)))?;
    let mut body = Vec::new();
    if let Some(len) = head
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        body.resize(len, 0);
        reader.read_exact(&mut body)?;
    } else {
        reader.read_to_end(&mut body)?;
    }
    Ok((head, body))
}
