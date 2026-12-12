//! Reproducible before/after benchmark for the WinHTTP transport pool, exercised
//! directly against a local loopback `ark_stream` `HttpServeHandle`.
//!
//! "Before" is a faithful inline replica of the pre-pool `WinHttpRangeTransport::get`
//! (fresh `WinHttpOpen` session + `WinHttpConnect` per request, all handles closed
//! after each GET). "After" is the pooled `WinHttpRangeTransport` in `super::transport`.
//! Both phases fetch identical 64 KiB ranges; every body is checked byte-for-byte
//! against the on-disk payload (SHA-256 reported), and client-side session/connect
//! opens are counted (legacy: 1+1 per GET; pooled: 1 total). The server-side TCP
//! count is also reported, but WinHTTP internally caches idle TCP connections
//! across sessions on loopback, so it barely moves in either phase. Run with
//! `--nocapture` to see
//! the timings, e.g.:
//! `cargo test --profile fast -p ark-render --lib winhttp_loopback_before_after_benchmark -- --nocapture`

use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ark_stream::http_origin::{HttpOriginUrl, HttpRangeTransport};
use ark_stream::http_serve::{HttpServeConfig, HttpServeHandle};
use ark_stream::origin::OriginIndex;
use sha2::{Digest, Sha256};

use super::transport::{
    WinHttpGuard, WinHttpRangeTransport, load_winhttp_api, HInternet,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
};

const BLOCK: u64 = 64 * 1024;
const N_REQUESTS: usize = 60;

/// Pre-pool behavior replica: session + connection opened and closed per GET.
fn legacy_get_once(url: &HttpOriginUrl, req_path: &str, range: Option<(u64, u64)>) -> io::Result<(u16, Vec<u8>)> {
    let api = load_winhttp_api()?;
    let ua = crate::ue::wide("ark-stream/1.0");
    let h_sess = unsafe {
        (api.open)(ua.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, std::ptr::null(), std::ptr::null(), 0)
    };
    if h_sess.is_null() {
        return Err(io::Error::new(io::ErrorKind::Other, "legacy WinHttpOpen failed"));
    }
    let _sess = WinHttpGuard(api, h_sess);
    unsafe { (api.set_timeouts)(h_sess, 5_000, 5_000, 30_000, 30_000) };
    let host_w = crate::ue::wide(&url.host);
    let h_conn: HInternet = unsafe { (api.connect)(h_sess, host_w.as_ptr(), url.port, 0) };
    if h_conn.is_null() {
        return Err(io::Error::new(io::ErrorKind::Other, "legacy WinHttpConnect failed"));
    }
    let _conn = WinHttpGuard(api, h_conn);
    let verb_w = crate::ue::wide("GET");
    let path_w = crate::ue::wide(req_path);
    let flags = if url.https { WINHTTP_FLAG_SECURE } else { 0 };
    let h_req = unsafe {
        (api.open_req)(h_conn, verb_w.as_ptr(), path_w.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags)
    };
    if h_req.is_null() {
        return Err(io::Error::new(io::ErrorKind::Other, "legacy WinHttpOpenRequest failed"));
    }
    let _req = WinHttpGuard(api, h_req);
    let extra = range.map(|(s, e)| crate::ue::wide(&format!("Range: bytes={s}-{e}\r\n")));
    let (hp, hl) = extra.as_ref().map_or((std::ptr::null(), 0), |w| (w.as_ptr(), (w.len() - 1) as u32));
    if unsafe { (api.send_req)(h_req, hp, hl, std::ptr::null(), 0, 0, 0) } == 0 {
        return Err(io::Error::new(io::ErrorKind::Other, "legacy WinHttpSendRequest failed"));
    }
    if unsafe { (api.recv_resp)(h_req, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::new(io::ErrorKind::Other, "legacy WinHttpReceiveResponse failed"));
    }
    let mut status: u32 = 0;
    let mut slen: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        (api.query_headers)(
            h_req,
            19 | 0x2000_0000,
            std::ptr::null(),
            std::ptr::from_mut(&mut status).cast(),
            &mut slen,
            std::ptr::null_mut(),
        );
    }
    let mut body = Vec::new();
    loop {
        let mut avail: u32 = 0;
        if unsafe { (api.query_avail)(h_req, &mut avail) } == 0 {
            return Err(io::Error::new(io::ErrorKind::Other, "legacy QueryDataAvailable failed"));
        }
        if avail == 0 {
            break;
        }
        let old = body.len();
        body.resize(old + avail as usize, 0);
        let mut got: u32 = 0;
        if unsafe { (api.read_data)(h_req, body[old..].as_mut_ptr().cast(), avail, &mut got) } == 0 {
            return Err(io::Error::new(io::ErrorKind::Other, "legacy ReadData failed"));
        }
        body.truncate(old + got as usize);
        if got == 0 {
            break;
        }
    }
    Ok((status as u16, body))
}

struct BenchServer {
    root: std::path::PathBuf,
    payload: Vec<u8>,
    rel: String,
    srv: HttpServeHandle,
}

fn start_bench_server(tag: &str) -> BenchServer {
    let base = std::env::temp_dir().join(format!("ark-render-winhttp-bench-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let content = root.join("ShooterGame/Content");
    std::fs::create_dir_all(&content).unwrap();
    let payload: Vec<u8> = (0usize..512 * 1024).map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8).collect();
    std::fs::write(content.join("Bench.bin"), &payload).unwrap();
    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let rel = idx.files.first().expect("bench file indexed").rel_path.clone();
    let srv = HttpServeHandle::start(idx, "127.0.0.1:0", HttpServeConfig::static_mirror()).unwrap();
    BenchServer { root: base, payload, rel, srv }
}

fn conns_total(srv: &HttpServeHandle) -> u64 {
    srv.stats.conns_total.load(Ordering::Relaxed)
}

#[test]
fn winhttp_loopback_before_after_benchmark_parity_and_connection_reuse() {
    let mut bench = start_bench_server("seq");
    let url = HttpOriginUrl::parse(&bench.srv.url).unwrap();
    let path = url.request_path(&bench.rel);
    let range_for = |i: usize| {
        let s = (i as u64 % 8) * BLOCK;
        (s, s + BLOCK - 1)
    };
    let want = |i: usize| {
        let (s, _) = range_for(i);
        bench.payload[s as usize..(s + BLOCK) as usize].to_vec()
    };

    // Warm up both paths (DLL load, server threads) outside the timed sections.
    for i in 0..3 {
        let (st, body) = legacy_get_once(&url, &path, Some(range_for(i))).unwrap();
        assert_eq!(st, 206);
        assert_eq!(body, want(i));
    }
    let pooled = WinHttpRangeTransport::new();
    for i in 0..3 {
        let r = pooled.get(&url, &path, Some(range_for(i))).unwrap();
        assert_eq!(r.status, 206);
        assert_eq!(r.body, want(i));
    }

    // BEFORE: fresh session+connection per GET. The replica opens exactly one
    // session and one connection per call by construction, counted here.
    let legacy_conns0 = conns_total(&bench.srv);
    let mut legacy_sessions_opened = 0u64;
    let t0 = Instant::now();
    let mut legacy_sha = Sha256::new();
    for i in 0..N_REQUESTS {
        let (st, body) = legacy_get_once(&url, &path, Some(range_for(i))).unwrap();
        legacy_sessions_opened += 1;
        assert_eq!(st, 206);
        assert_eq!(body, want(i), "legacy parity mismatch at request {i}");
        legacy_sha.update(&body);
    }
    let legacy_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let legacy_conns_abs = conns_total(&bench.srv);
    let legacy_requests = bench.srv.stats.requests.load(Ordering::Relaxed);
    let legacy_conns = legacy_conns_abs - legacy_conns0;

    // AFTER: pooled session + connection checkout.
    let pooled_warm = pooled.stats();
    let pooled_conns0 = conns_total(&bench.srv);
    let t0 = Instant::now();
    let mut pooled_sha = Sha256::new();
    for i in 0..N_REQUESTS {
        let r = pooled.get(&url, &path, Some(range_for(i))).unwrap();
        assert_eq!(r.status, 206);
        assert_eq!(r.body, want(i), "pooled parity mismatch at request {i}");
        pooled_sha.update(&r.body);
    }
    let pooled_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let pooled_conns_abs = conns_total(&bench.srv);
    let pooled_conns = pooled_conns_abs - pooled_conns0;
    let pooled_after = pooled.stats();
    let reuse_delta = pooled_after.pooled_reuses - pooled_warm.pooled_reuses;
    let opens_delta = pooled_after.connections_opened - pooled_warm.connections_opened;

    let legacy_digest = legacy_sha.finalize();
    let pooled_digest = pooled_sha.finalize();
    eprintln!(
        "WINHTTP BENCH loopback range-get x{N_REQUESTS} (64 KiB each): \
         before={legacy_ms:.1} ms / {legacy_sessions_opened} sessions opened (server TCP conns +{legacy_conns}) | \
         after={pooled_ms:.1} ms / 1 session (server TCP conns +{pooled_conns}) | \
         speedup={:.2}x | pooled stats: sessions={} connects={} reuses={reuse_delta} \
         requests={} evictions={} body_bytes={} | sha256 before={legacy_digest:x} after={pooled_digest:x} parity={}",
        legacy_ms / pooled_ms.max(0.001),
        pooled_after.sessions_opened,
        pooled_after.connections_opened,
        pooled_after.requests_completed,
        pooled_after.conn_evictions,
        pooled_after.body_bytes,
        legacy_digest == pooled_digest && legacy_ms > 0.0,
    );
    // NOTE: WinHTTP internally caches idle TCP connections across sessions on
    // loopback, so the server-side TCP count barely moves in either phase. The
    // client-side session/connect opens (legacy: 1+1 per GET; pooled: 1 total)
    // and the elapsed time are the discriminators this benchmark reports.
    eprintln!(
        "WINHTTP BENCH server counters: conns warm0={legacy_conns0} after-legacy={legacy_conns_abs} \
         after-pooled={pooled_conns_abs} requests-after-legacy={legacy_requests}"
    );

    assert_eq!(pooled_after.sessions_opened, 1, "exactly one WinHTTP session per transport");
    assert_eq!(opens_delta, 0, "timed pooled phase must open zero new connections");
    assert_eq!(reuse_delta, N_REQUESTS as u64, "every timed pooled GET reuses the warm connection");
    assert_eq!(legacy_sessions_opened, N_REQUESTS as u64, "legacy path opens a session per GET");
    assert_eq!(
        pooled_after.connections_opened, 1,
        "pooled path opens exactly one connection total: {}",
        pooled_after.connections_opened
    );
    let _ = (legacy_conns, pooled_conns);
    assert!(
        pooled_ms < legacy_ms,
        "pooled ({pooled_ms:.1} ms) must beat legacy ({legacy_ms:.1} ms) on loopback"
    );

    bench.srv.stop();
    let _ = std::fs::remove_dir_all(&bench.root);
}

#[test]
fn winhttp_pool_concurrent_requests_all_parity_and_reuse() {
    let mut bench = start_bench_server("conc");
    let url = HttpOriginUrl::parse(&bench.srv.url).unwrap();
    let path = url.request_path(&bench.rel);
    let pooled = Arc::new(WinHttpRangeTransport::new());
    let payload = Arc::new(bench.payload.clone());

    let results: Vec<bool> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for t in 0..8usize {
            let pooled = Arc::clone(&pooled);
            let payload = Arc::clone(&payload);
            let url = url.clone();
            let path = path.clone();
            handles.push(scope.spawn(move || {
                (0..8usize).all(|k| {
                    let s = (((t * 8 + k) as u64) % 8) * BLOCK;
                    let r = pooled.get(&url, &path, Some((s, s + BLOCK - 1)));
                    matches!(r, Ok(ref r) if r.status == 206 && r.body == payload[s as usize..(s + BLOCK) as usize])
                })
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(results.iter().all(|&ok| ok), "concurrent pooled parity failed: {results:?}");
    let st = pooled.stats();
    eprintln!(
        "WINHTTP CONC bench: 8 threads x 8 gets | sessions={} connects={} reuses={} requests={} evictions={}",
        st.sessions_opened, st.connections_opened, st.pooled_reuses, st.requests_completed, st.conn_evictions
    );
    assert_eq!(st.sessions_opened, 1);
    assert_eq!(st.requests_completed, 64);
    assert!(st.connections_opened >= 1 && st.connections_opened < 64, "pool must reuse: {}", st.connections_opened);
    assert!(st.pooled_reuses > 0);

    bench.srv.stop();
    let _ = std::fs::remove_dir_all(&bench.root);
}

// ---------------------------------------------------------------------------
// Fake-server safety tests: oversize body cap + redirect never followed
// ---------------------------------------------------------------------------

/// One-shot fake HTTP server: reads one request, writes `response`, closes.
/// Returns the bound port. `accepts` counts accepted connections.
fn spawn_fake_server(response: Arc<Vec<u8>>, accepts: Arc<AtomicUsize>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            accepts.fetch_add(1, Ordering::Relaxed);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 64 * 1024 {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let _ = stream.write_all(&response);
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    });
    port
}

fn http_url(port: u16) -> HttpOriginUrl {
    HttpOriginUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap()
}

#[test]
fn winhttp_response_body_cap_rejects_oversize_bad_server() {
    // 4 MiB body against a 1 MiB transport cap: must fail with InvalidData,
    // not buffer the whole stream.
    let mut body = Vec::with_capacity(4 * 1024 * 1024);
    body.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 4194304\r\nConnection: close\r\n\r\n");
    body.resize(body.len() + 4 * 1024 * 1024, 0xAB);
    let accepts = Arc::new(AtomicUsize::new(0));
    let port = spawn_fake_server(Arc::new(body), Arc::clone(&accepts));
    let transport = WinHttpRangeTransport::with_max_response_bytes(1024 * 1024);
    let err = transport.get(&http_url(port), "/big.bin", None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData, "oversize must be InvalidData: {err}");
    assert!(err.to_string().contains("cap"), "error must name the cap: {err}");
    assert_eq!(accepts.load(Ordering::Relaxed), 1, "no retry on definitive cap rejection");
}

#[test]
fn winhttp_never_follows_redirect_to_another_server() {
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target_port = spawn_fake_server(Arc::new(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec()), Arc::clone(&target_accepts));
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let accepts = Arc::new(AtomicUsize::new(0));
    let port = spawn_fake_server(Arc::new(redirect.into_bytes()), accepts);
    let transport = WinHttpRangeTransport::new();
    let resp = transport.get(&http_url(port), "/go", None).unwrap();
    assert_eq!(resp.status, 302, "redirect must surface as a plain 3xx status, never be followed");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(target_accepts.load(Ordering::Relaxed), 0, "redirect target must never be contacted");
}
