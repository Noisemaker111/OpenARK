// client_hot_reload.rs — Real Windows DLL load -> attach -> detach -> FreeLibrary -> reload v2 -> attach -> detach proof
// verifying zero leaks, clean shadow-copy cleanup, automatic mtime/hash watcher swap, and preserved virtual `.ucas` handle state!

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use asa_client_loader::{lifecycle, vucas_bridge};

#[inline]
fn synth_byte(offset: u64) -> u8 {
    let mut x = offset
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    (x & 0xFF) as u8
}

fn expected_bytes(offset: u64, len: usize) -> Vec<u8> {
    (0..len).map(|i| synth_byte(offset + i as u64)).collect()
}

struct MockUcasServer {
    url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    reads: Arc<AtomicU64>,
    join: Option<thread::JoinHandle<()>>,
}

impl MockUcasServer {
    fn start(virtual_size: u64) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicU64::new(0));
        let stop_bg = stop.clone();
        let reads_bg = reads.clone();

        let join = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let st = stop_bg.clone();
                        let rd = reads_bg.clone();
                        thread::spawn(move || {
                            let mut writer = stream.try_clone().unwrap();
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while !st.load(Ordering::Relaxed) {
                                line.clear();
                                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                    break;
                                }
                                let method = line.split_whitespace().next().unwrap_or("").to_string();
                                let mut range: Option<(u64, u64)> = None;
                                loop {
                                    line.clear();
                                    let n = reader.read_line(&mut line).unwrap_or(0);
                                    if n == 0 || line == "\r\n" || line == "\n" {
                                        break;
                                    }
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("range") {
                                            if let Some(spec) = v.trim().strip_prefix("bytes=") {
                                                if let Some((s, e)) = spec.split_once('-') {
                                                    if let (Ok(sv), Ok(ev)) =
                                                        (s.parse::<u64>(), e.parse::<u64>())
                                                    {
                                                        range = Some((sv, ev));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if method == "HEAD" {
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {virtual_size}\r\nConnection: keep-alive\r\n\r\n"
                                    );
                                    let _ = writer.write_all(hdr.as_bytes());
                                    let _ = writer.flush();
                                    continue;
                                }
                                if let Some((s, e)) = range {
                                    let len = (e - s + 1) as usize;
                                    let body = expected_bytes(s, len);
                                    rd.fetch_add(1, Ordering::Relaxed);
                                    let hdr = format!(
                                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/{virtual_size}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
                                    );
                                    if writer.write_all(hdr.as_bytes()).is_err()
                                        || writer.write_all(&body).is_err()
                                        || writer.flush().is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            url: format!("http://{addr}/ucas/pakchunk99-Windows"),
            addr,
            stop,
            reads,
            join: Some(join),
        }
    }
}

impl Drop for MockUcasServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn find_built_client_payload_dll() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    for profile in ["debug", "release"] {
        let p = workspace_root
            .join("target")
            .join(profile)
            .join("asa_client_prof.dll");
        if p.is_file() {
            return p;
        }
    }
    panic!(
        "asa_client_prof.dll not built yet (build with `cargo build -p asa-client-prof` first)"
    );
}

#[test]
fn real_windows_dll_hot_reload_preserves_open_virtual_ucas_handle_and_cleans_shadow_files() {
    let src_dll = find_built_client_payload_dll();
    let tmp_dir = std::env::temp_dir().join(format!(
        "asa_client_hot_reload_proof_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let staged_dll = tmp_dir.join("asa_client_payload.dll");
    std::fs::copy(&src_dll, &staged_dll).expect("stage v1 payload");

    let virtual_size: u64 = 59_049_730_288; // exact >4 GiB pakchunk99-Windows.ucas size
    let srv = MockUcasServer::start(virtual_size);

    // Configure virtual .ucas env + persistent bridge (which lives permanently in asa-client-loader).
    unsafe {
        std::env::set_var("ASA_VIRTUAL_UCAS_URL", &srv.url);
        std::env::set_var("ASA_VIRTUAL_UCAS_SIZE", virtual_size.to_string());
    }
    vucas_bridge::bridge().configure(
        vucas_bridge::DEFAULT_VIRTUAL_UCAS_FILE.to_string(),
        virtual_size,
    );

    // 1. Open a real virtual `.ucas` handle in the loader BEFORE loading payload v1.
    let h = vucas_bridge::bridge()
        .open(
            r"\\?\C:\Steam\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk99-Windows.ucas",
            0x8000_0000,
            0x4000_0000,
        )
        .expect("open ok")
        .expect("virtual handle");
    assert_eq!(vucas_bridge::bridge().open_handle_count(), 1);

    // 2. Load v1 (`LoadLibraryW` shadow copy -> `asa_payload_attach(&CLIENT_HOST_API)`).
    let gen1 = lifecycle::load_or_swap_payload_from(&staged_dll).expect("load v1");
    assert_eq!(gen1, 1);
    assert_eq!(lifecycle::current_generation(), 1);

    // 3. Read first 256 bytes sequentially through v1 (cursor advances 0 -> 256).
    let mut buf1 = vec![0u8; 256];
    assert_eq!(vucas_bridge::bridge().read_sync(h, &mut buf1).unwrap(), 256);
    assert_eq!(buf1, expected_bytes(0, 256));
    assert_eq!(vucas_bridge::bridge().open_handle_count(), 1);

    // 4. Start live file watcher (25 ms poll) and trigger a hot-reload to v2 via atomic replacement + trigger!
    let watcher = lifecycle::spawn_payload_watcher(staged_dll.clone(), 25);
    let tmp_v2 = tmp_dir.join("asa_client_payload.dll.tmp");
    std::fs::copy(&src_dll, &tmp_v2).expect("copy v2 tmp");
    std::fs::rename(&tmp_v2, &staged_dll).expect("atomic rename v2");
    std::fs::write(staged_dll.with_extension("reload"), b"v2").expect("write trigger");

    let deadline = Instant::now() + Duration::from_secs(5);
    while lifecycle::current_generation() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        lifecycle::current_generation(),
        2,
        "watcher must hot-swap v1 -> v2 cleanly"
    );
    watcher.stop();

    // 5. Verify v1's shadow copy was unloaded (`FreeLibrary`) and deleted from disk!
    let v1_shadow = tmp_dir.join(format!("asa_client_payload.active.{}.1.dll", std::process::id()));
    assert!(
        !v1_shadow.exists(),
        "v1 shadow DLL must be freed & deleted after hot-swap"
    );

    // 6. CRITICAL PROOF: Continue reading from the EXACT SAME open handle `h` through v2!
    // Cursor MUST still be at 256 (reading bytes [256..512)), and >4 GiB overlapped read MUST succeed!
    assert_eq!(vucas_bridge::bridge().open_handle_count(), 1);
    let mut buf2 = vec![0u8; 256];
    assert_eq!(vucas_bridge::bridge().read_sync(h, &mut buf2).unwrap(), 256);
    assert_eq!(buf2, expected_bytes(256, 256));

    let high_off = (5u64 << 32) + 4096;
    let mut buf_hi = vec![0u8; 128];
    assert_eq!(
        vucas_bridge::bridge().read_at(h, high_off, &mut buf_hi).unwrap(),
        Some(128)
    );
    assert_eq!(buf_hi, expected_bytes(high_off, 128));
    assert!(srv.reads.load(Ordering::Relaxed) >= 3);

    // 7. Clean unload (`asa_payload_detach` -> `FreeLibrary`) and handle close!
    assert!(lifecycle::unload_payload());
    assert_eq!(lifecycle::current_generation(), 0);
    let v2_shadow = tmp_dir.join(format!("asa_client_payload.active.{}.2.dll", std::process::id()));
    assert!(
        !v2_shadow.exists(),
        "v2 shadow DLL must be freed & deleted on unload"
    );
    assert!(vucas_bridge::bridge().close(h));
    assert_eq!(vucas_bridge::bridge().open_handle_count(), 0);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
