// Test-only fixtures for the `virtual_ucas` tests: deterministic byte
// generator, mock HTTP range server, and JSON test helpers.
use super::*;
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

/// Deterministic byte generator for arbitrarily large virtual files (e.g. 60 GiB) without allocating 60 GiB RAM.
#[inline]
pub(super) fn synthetic_byte_at(offset: u64) -> u8 {
    let mut x = offset
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    (x & 0xFF) as u8
}

pub(super) fn expected_slice(offset: u64, len: usize) -> Vec<u8> {
    (0..len).map(|i| synthetic_byte_at(offset + i as u64)).collect()
}

pub(super) struct MockRangeServer {
    pub(super) url: String,
    stop: Arc<AtomicBool>,
    pub(super) requests: Arc<AtomicU64>,
    addr: SocketAddr,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockRangeServer {
    /// Starts a local keep-alive HTTP/1.1 Range server emulating a `virtual_size`-byte `.ucas` file
    /// (supports >4 GiB offsets, optional HEAD support to test BOTH HEAD and client-stream GET-0-0 fallback).
    pub(super) fn start(virtual_size: u64, support_head: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicU64::new(0));
        let stop_bg = stop.clone();
        let req_bg = requests.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let st = stop_bg.clone();
                        let rq = req_bg.clone();
                        thread::spawn(move || {
                            let mut writer = stream.try_clone().unwrap();
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while !st.load(Ordering::Relaxed) {
                                line.clear();
                                let Ok(n) = reader.read_line(&mut line) else {
                                    break;
                                };
                                if n == 0 {
                                    break;
                                }
                                let mut parts = line.trim().split_whitespace();
                                let method = parts.next().unwrap_or("").to_string();
                                let path = parts.next().unwrap_or("").to_string();
                                let mut range: Option<(u64, u64)> = None;
                                loop {
                                    line.clear();
                                    let Ok(hn) = reader.read_line(&mut line) else {
                                        return;
                                    };
                                    if hn == 0 || line == "\r\n" || line == "\n" {
                                        break;
                                    }
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("range") {
                                            if let Some(spec) = v.trim().strip_prefix("bytes=") {
                                                if let Some((s, e)) = spec.split_once('-') {
                                                    if let (Ok(start), Ok(end)) = (s.parse::<u64>(), e.parse::<u64>()) {
                                                        range = Some((start, end));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                rq.fetch_add(1, Ordering::Relaxed);
                                if path != "/ucas/pakchunk99-Windows" {
                                    let _ = writer.write_all(
                                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                    );
                                    let _ = writer.flush();
                                    continue;
                                }
                                if method == "HEAD" {
                                    if support_head {
                                        let hdr = format!(
                                            "HTTP/1.1 200 OK\r\nContent-Length: {virtual_size}\r\nAccept-Ranges: bytes\r\nConnection: keep-alive\r\n\r\n"
                                        );
                                        let _ = writer.write_all(hdr.as_bytes());
                                    } else {
                                        let _ = writer.write_all(
                                            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                        );
                                    }
                                    let _ = writer.flush();
                                    continue;
                                }
                                if method == "GET" {
                                    if let Some((start, end)) = range {
                                        if start <= end && end < virtual_size {
                                            let len = (end - start + 1) as usize;
                                            let body = expected_slice(start, len);
                                            let hdr = format!(
                                                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {start}-{end}/{virtual_size}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
                                            );
                                            if writer.write_all(hdr.as_bytes()).is_err()
                                                || writer.write_all(&body).is_err()
                                                || writer.flush().is_err()
                                            {
                                                break;
                                            }
                                            continue;
                                        }
                                    }
                                }
                                let _ = writer.write_all(
                                    b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                );
                                let _ = writer.flush();
                            }
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            url: format!("http://{addr}/ucas/pakchunk99-Windows"),
            stop,
            requests,
            addr,
            handle: Some(handle),
        }
    }
}

impl Drop for MockRangeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub(super) fn stream_cfg(raw: &str) -> Result<ArkStreamConfig, String> {
    parse_ark_stream_json(raw, Path::new("ark-stream.json"))
}

pub(super) fn probe_health_body(body: &str) -> Result<bool, String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let owned = body.to_string();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{owned}",
                owned.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    let result = probe_daemon_health(addr, Duration::from_millis(500));
    let _ = handle.join();
    result
}
