// http_serve.rs — Zero-dep multi-threaded HTTP/1.1 Range file server with Bearer token auth for fast parallel GCP->PC transfer.
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

fn handle(mut stream: TcpStream, root: Arc<PathBuf>, token: Arc<String>) {
    let _ = stream.set_nodelay(true);
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let raw_path = parts[1].split('?').next().unwrap_or("/");

    let mut auth_ok = false;
    let mut range_hdr: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vv = v.trim();
            if kl == "authorization" && vv == format!("Bearer {}", token.as_str()) {
                auth_ok = true;
            } else if kl == "range" {
                range_hdr = Some(vv.to_string());
            }
        }
    }

    if raw_path == "/health" {
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        return;
    }
    if !auth_ok {
        let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorized");
        return;
    }

    let name = raw_path.trim_start_matches('/');
    if name.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad");
        return;
    }
    let full = root.join(name);
    let mut file = match File::open(&full) {
        Ok(f) => f,
        Err(_) => {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found");
            return;
        }
    };
    let total = match file.metadata() {
        Ok(m) => m.len(),
        Err(_) => return,
    };

    if method == "HEAD" {
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(hdr.as_bytes());
        return;
    }

    let (start, end, status) = if let Some(rh) = range_hdr {
        if let Some(spec) = rh.strip_prefix("bytes=") {
            let (s_str, e_str) = spec.split_once('-').unwrap_or(("", ""));
            let s = s_str.parse::<u64>().unwrap_or(0);
            let e = if e_str.is_empty() {
                total.saturating_sub(1)
            } else {
                e_str.parse::<u64>().unwrap_or(total.saturating_sub(1)).min(total.saturating_sub(1))
            };
            if s <= e && s < total {
                (s, e, "206 Partial Content")
            } else {
                let _ = stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            }
        } else {
            (0, total.saturating_sub(1), "200 OK")
        }
    } else {
        (0, total.saturating_sub(1), "200 OK")
    };

    let len = if total == 0 { 0 } else { end - start + 1 };
    let hdr = if status.starts_with("206") {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
        )
    };
    if stream.write_all(hdr.as_bytes()).is_err() {
        return;
    }
    if len == 0 {
        return;
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut buf = vec![0u8; 1024 * 1024];
    let mut rem = len;
    while rem > 0 {
        let want = (rem as usize).min(buf.len());
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                rem -= n as u64;
            }
            Err(_) => break,
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("Usage: http_serve <port> <dir> <bearer_token>");
        std::process::exit(1);
    }
    let port = &args[1];
    let root = Arc::new(PathBuf::from(&args[2]));
    let token = Arc::new(args[3].clone());
    let listener = TcpListener::bind(format!("0.0.0.0:{port}")).expect("bind");
    eprintln!("http_serve listening on 0.0.0.0:{port} serving {}", root.display());
    for conn in listener.incoming().flatten() {
        let r = Arc::clone(&root);
        let t = Arc::clone(&token);
        thread::spawn(move || handle(conn, r, t));
    }
}
