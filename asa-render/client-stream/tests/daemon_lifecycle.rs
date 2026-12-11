// daemon_lifecycle.rs — End-to-end offline & live loopback proofs for sibling `ark-stream.json` auto-load,
// `CLI > env > file > defaults` precedence, `/health` single-instance reuse, and event-driven `--watch-pid` shutdown.

use asa_client_stream::cache::CAS_BIN_MAGIC;
use asa_client_stream::config::STREAM_CONFIG_FILENAME;
use asa_client_stream::daemon::{probe_health, HealthStatus, SERVICE_NAME};
use std::fs;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_asa-client-stream"))
}

fn temp_dir(label: &str) -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "asa_stream_e2e_{label}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Reserve a currently-unused localhost TCP port and release it for the child daemon to bind.
fn free_loopback_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

/// RAII wrapper ensuring spawned test processes can never leak on panic or early return.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn id(&self) -> u32 {
        self.0.as_ref().unwrap().id()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.0.as_mut().unwrap().try_wait()
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let mut child = self.0.take().expect("child already waited");
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = thread::spawn(move || {
            let st = child.wait().expect("wait child");
            let _ = tx.send(st);
        });
        match rx.recv_timeout(timeout) {
            Ok(st) => {
                let _ = waiter.join();
                st
            }
            Err(_) => {
                panic!("timed out waiting for child process to exit after {timeout:?}");
            }
        }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// Spawn a lightweight dummy parent process (uses our own binary bound to ephemeral port `0`
/// so it starts in milliseconds with zero OS shell overhead and terminates cleanly on `kill`).
fn spawn_dummy_parent(work_dir: &Path) -> ChildGuard {
    let cache = work_dir.join("dummy-parent-cache");
    let child = Command::new(bin_path())
        .args([
            "daemon",
            "--origin",
            "http://127.0.0.1:1",
            "--listen",
            "127.0.0.1:0",
            "--cache-dir",
            cache.to_str().unwrap(),
            "--no-readahead",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy parent process");
    // Give the process a brief moment to complete loader initialization so it's live in the OS table.
    thread::sleep(Duration::from_millis(25));
    ChildGuard::new(child)
}

fn wait_for_health(addr: SocketAddr, child: &mut ChildGuard, timeout: Duration) -> HealthStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            panic!("daemon exited prematurely with status {st} before /health became ready on {addr}");
        }
        if let Ok(h) = probe_health(addr, Duration::from_millis(150)) {
            if h.ok {
                return h;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for /health 200 OK on {addr}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn zero_cli_sibling_ark_stream_json_auto_loads_and_serves_health() {
    let dir = temp_dir("zero_cli_sibling");
    let exe_name = bin_path().file_name().unwrap().to_os_string();
    let copied_exe = dir.join(&exe_name);
    fs::copy(bin_path(), &copied_exe).unwrap();

    let listen_addr = free_loopback_addr();
    // Exact ark-patcher schema + listen_addr for isolated test port.
    let cfg = serde_json::json!({
        "schema_version": 1,
        "product": "live-stream",
        "game": "asa",
        "managed_by": "ark-patcher",
        "version": "0.1.0",
        "stream_enabled": true,
        "perf_hooks_enabled": false,
        "origin_url": "http://127.0.0.1:18088",
        "listen_addr": listen_addr.to_string(),
        "cache_mb": 64,
        "ram_mb": 16,
        "virtual_container": "pakchunk99-Windows.ucas"
    });
    fs::write(
        dir.join(STREAM_CONFIG_FILENAME),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    // Invoke with ZERO CLI arguments and ZERO env vars!
    let mut daemon = ChildGuard::new(
        Command::new(&copied_exe)
            .env_remove("ASA_STREAM_CONFIG")
            .env_remove("ASA_STREAM_ORIGIN")
            .env_remove("ASA_STREAM_LISTEN")
            .env_remove("ASA_STREAM_BIND")
            .env_remove("ASA_STREAM_CACHE_DIR")
            .env_remove("ASA_VIRTUAL_UCAS_CACHE_DIR")
            .env_remove("ASA_STREAM_WATCH_PID")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn zero-cli daemon"),
    );

    let health = wait_for_health(listen_addr, &mut daemon, Duration::from_secs(5));
    assert!(health.ok);
    assert_eq!(health.service.as_deref(), Some(SERVICE_NAME));
    assert_eq!(health.pid, Some(daemon.id()));
    assert_eq!(health.listen_addr.as_deref(), Some(listen_addr.to_string().as_str()));
    assert_eq!(health.origin_url.as_deref(), Some("http://127.0.0.1:18088"));
    assert_eq!(health.watch_pid, None);

    daemon.kill_and_wait();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn single_instance_reuse_and_origin_mismatch_fail_closed() {
    let dir = temp_dir("single_instance");
    let listen_addr = free_loopback_addr();
    let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
    let cache_dir = dir.join("cache");
    fs::write(
        &cfg_path,
        serde_json::json!({
            "schema_version": 1,
            "stream_enabled": true,
            "origin_url": "http://127.0.0.1:18089",
            "listen_addr": listen_addr.to_string(),
            "cache_dir": cache_dir.to_string_lossy(),
            "cache_mb": 64,
            "ram_mb": 16
        })
        .to_string(),
    )
    .unwrap();

    let mut parent = spawn_dummy_parent(&dir);
    let parent_pid = parent.id();

    // Daemon #1 binds and serves /health.
    let mut daemon1 = ChildGuard::new(
        Command::new(bin_path())
            .args([
                "--from-config",
                cfg_path.to_str().unwrap(),
                "--watch-pid",
                &parent_pid.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn daemon #1"),
    );
    let h1 = wait_for_health(listen_addr, &mut daemon1, Duration::from_secs(5));
    assert_eq!(h1.pid, Some(daemon1.id()));
    assert_eq!(h1.origin_url.as_deref(), Some("http://127.0.0.1:18089"));

    // Daemon #2 with same listen_addr + equivalent origin_url (even with trailing slash!) exits 0 cleanly.
    let reuse_out = Command::new(bin_path())
        .args([
            "--from-config",
            cfg_path.to_str().unwrap(),
            "--origin",
            "http://127.0.0.1:18089/",
        ])
        .output()
        .expect("run daemon #2 reuse");
    assert!(
        reuse_out.status.success(),
        "expected exit 0 on single-instance reuse, got {:?}; stderr={}",
        reuse_out.status,
        String::from_utf8_lossy(&reuse_out.stderr)
    );
    let stdout2 = String::from_utf8_lossy(&reuse_out.stdout);
    assert!(stdout2.contains("reusing existing instance"), "stdout={stdout2}");

    // Daemon #1 must still be healthy and untouched.
    let h1_after = probe_health(listen_addr, Duration::from_millis(300)).unwrap();
    assert_eq!(h1_after.pid, Some(daemon1.id()));

    // Daemon #3 with SAME listen_addr but DIFFERENT origin_url must fail closed!
    let mismatch_out = Command::new(bin_path())
        .args([
            "--from-config",
            cfg_path.to_str().unwrap(),
            "--origin",
            "http://127.0.0.1:19999",
        ])
        .output()
        .expect("run daemon #3 mismatch");
    assert!(
        !mismatch_out.status.success(),
        "expected non-zero exit on origin mismatch"
    );
    let stderr3 = String::from_utf8_lossy(&mismatch_out.stderr);
    assert!(
        stderr3.contains("different origin_url"),
        "expected diagnostic mentioning different origin_url, got: {stderr3}"
    );

    // Terminate parent -> daemon #1 auto-exits cleanly.
    parent.kill_and_wait();
    let st = daemon1.wait_exit(Duration::from_secs(2));
    assert!(st.success(), "daemon #1 should exit 0 after parent exit, got {st}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn watch_pid_event_driven_shutdown_under_100ms_and_flushes_l2_metadata() {
    let dir = temp_dir("watch_pid_latency");
    let listen_addr = free_loopback_addr();
    let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
    let cache_dir = dir.join("l2-cache");
    fs::write(
        &cfg_path,
        serde_json::json!({
            "schema_version": 1,
            "stream_enabled": true,
            "origin_url": "http://127.0.0.1:18089",
            "listen_addr": listen_addr.to_string(),
            "cache_dir": cache_dir.to_string_lossy(),
            "cache_mb": 64,
            "ram_mb": 16
        })
        .to_string(),
    )
    .unwrap();

    let mut parent = spawn_dummy_parent(&dir);
    let parent_pid = parent.id();

    let mut daemon = ChildGuard::new(
        Command::new(bin_path())
            .args([
                "--from-config",
                cfg_path.to_str().unwrap(),
                "--watch-pid",
                &parent_pid.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn watched daemon"),
    );

    let health = wait_for_health(listen_addr, &mut daemon, Duration::from_secs(5));
    assert_eq!(health.watch_pid, Some(parent_pid));

    // Terminate parent and measure exact shutdown latency from parent termination to daemon exit!
    parent.kill_and_wait();
    let t_after_parent_exit = Instant::now();
    let status = daemon.wait_exit(Duration::from_secs(2));
    let shutdown_ms = t_after_parent_exit.elapsed().as_secs_f64() * 1000.0;

    println!("WATCH_PID_SHUTDOWN_MS={shutdown_ms:.2}");
    assert!(status.success(), "expected clean exit 0, got {status}");
    assert!(
        shutdown_ms < 100.0,
        "expected sub-100ms event-driven shutdown, measured {shutdown_ms:.2} ms"
    );

    // Zero stray daemon: /health must now refuse connection immediately.
    assert!(
        probe_health(listen_addr, Duration::from_millis(100)).is_err(),
        "daemon must stop listening on {listen_addr} after watched parent exits"
    );

    // L2 cache metadata must be cleanly flushed to disk on shutdown.
    let bin_idx = cache_dir.join("lru_index.bin");
    let json_idx = cache_dir.join("lru_index.json");
    let hazard = cache_dir.join("readahead_hazard.json");
    assert!(bin_idx.exists(), "expected flushed {}", bin_idx.display());
    assert!(json_idx.exists(), "expected flushed {}", json_idx.display());
    assert!(hazard.exists(), "expected flushed {}", hazard.display());
    let bin_bytes = fs::read(&bin_idx).unwrap();
    assert!(bin_bytes.starts_with(CAS_BIN_MAGIC));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn watch_pid_already_exited_parent_exits_cleanly_without_hanging() {
    let dir = temp_dir("watch_dead_pid");
    let listen_addr = free_loopback_addr();
    let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
    fs::write(
        &cfg_path,
        serde_json::json!({
            "schema_version": 1,
            "stream_enabled": true,
            "origin_url": "http://127.0.0.1:18089",
            "listen_addr": listen_addr.to_string(),
            "cache_mb": 64,
            "ram_mb": 16
        })
        .to_string(),
    )
    .unwrap();

    let mut parent = spawn_dummy_parent(&dir);
    let dead_pid = parent.id();
    parent.kill_and_wait();

    let t0 = Instant::now();
    let out = Command::new(bin_path())
        .args([
            "--from-config",
            cfg_path.to_str().unwrap(),
            "--watch-pid",
            &dead_pid.to_string(),
        ])
        .output()
        .expect("run daemon against dead pid");
    let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(
        out.status.success(),
        "expected exit 0 when watched parent already exited; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dt_ms < 2000.0, "took too long to exit on dead pid: {dt_ms:.1} ms");
    assert!(probe_health(listen_addr, Duration::from_millis(80)).is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_fail_closed_on_malformed_disabled_and_missing_configs() {
    let dir = temp_dir("cli_fail_closed");

    // 1. stream_enabled: false
    let disabled = dir.join("disabled.json");
    fs::write(
        &disabled,
        r#"{"schema_version":1,"stream_enabled":false,"origin_url":"http://127.0.0.1:8088"}"#,
    )
    .unwrap();
    let out = Command::new(bin_path())
        .args(["--from-config", disabled.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("stream_enabled=false"), "stderr={stderr}");

    // 2. malformed JSON
    let malformed = dir.join("malformed.json");
    fs::write(&malformed, "{bad json").unwrap();
    let out = Command::new(bin_path())
        .args(["--from-config", malformed.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("malformed"), "stderr={stderr}");

    // 3. missing explicit config
    let missing = dir.join("does-not-exist.json");
    let out = Command::new(bin_path())
        .args(["--from-config", missing.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("failed reading"), "stderr={stderr}");

    // 4. zero args without sibling ark-stream.json
    let isolated = dir.join("empty-bin");
    fs::create_dir_all(&isolated).unwrap();
    let exe_name = bin_path().file_name().unwrap().to_os_string();
    let copied = isolated.join(&exe_name);
    fs::copy(bin_path(), &copied).unwrap();
    let out = Command::new(&copied)
        .env_remove("ASA_STREAM_CONFIG")
        .env_remove("ASA_STREAM_ORIGIN")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(STREAM_CONFIG_FILENAME), "stderr={stderr}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_and_env_override_ark_stream_json_live() {
    let dir = temp_dir("live_precedence");
    let file_addr = free_loopback_addr();
    let cli_addr = free_loopback_addr();
    let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
    fs::write(
        &cfg_path,
        serde_json::json!({
            "schema_version": 1,
            "stream_enabled": true,
            "origin_url": "http://127.0.0.1:18080",
            "listen_addr": file_addr.to_string(),
            "cache_mb": 64,
            "ram_mb": 16
        })
        .to_string(),
    )
    .unwrap();

    let mut parent = spawn_dummy_parent(&dir);
    let parent_pid = parent.id();

    let mut daemon = ChildGuard::new(
        Command::new(bin_path())
            .args([
                "--from-config",
                cfg_path.to_str().unwrap(),
                "--listen",
                &cli_addr.to_string(),
                "--watch-pid",
                &parent_pid.to_string(),
            ])
            .env("ASA_STREAM_ORIGIN", "http://127.0.0.1:18091/")
            .env("ASA_STREAM_LISTEN", file_addr.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn override daemon"),
    );

    let health = wait_for_health(cli_addr, &mut daemon, Duration::from_secs(5));
    assert_eq!(health.origin_url.as_deref(), Some("http://127.0.0.1:18091"));
    assert_eq!(health.listen_addr.as_deref(), Some(cli_addr.to_string().as_str()));
    assert!(probe_health(file_addr, Duration::from_millis(80)).is_err());

    parent.kill_and_wait();
    assert!(daemon.wait_exit(Duration::from_secs(2)).success());
    let _ = fs::remove_dir_all(&dir);
}
