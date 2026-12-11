// daemon.rs — Single-instance `/health` reuse probe and event-driven `--watch-pid` daemon lifecycle (Win32 `OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject`, Linux `pidfd_open` + `poll`).

use crate::cache::PersistentDiskLru;
use crate::config::{discover_containers, normalize_origin_url, ResolvedDaemonConfig};
use crate::origin::HttpOriginClient;
use crate::readahead::ReadaheadConfig;
use crate::server::{HealthMetadata, LiveIoStoreServer, ProxyBackend, WireCompression};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const SERVICE_NAME: &str = "asa-client-stream";
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthStatus {
    pub ok: bool,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub listen_addr: Option<String>,
    #[serde(default)]
    pub origin_url: Option<String>,
    #[serde(default)]
    pub containers: Option<usize>,
    #[serde(default)]
    pub container_names: Option<Vec<String>>,
    #[serde(default)]
    pub virtual_containers: Option<Vec<String>>,
    #[serde(default)]
    pub watch_pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingleInstanceOutcome {
    ProceedToBind,
    ReuseExisting(HealthStatus),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShutdownReason {
    WatchedPidExited(u32),
    Signal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonExit {
    ReusedExisting(HealthStatus),
    WatchedPidAlreadyExited(u32),
    ShutdownClean {
        reason: ShutdownReason,
        listen_addr: SocketAddr,
    },
}

fn loopback_probe_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::from(([127, 0, 0, 1], v4.port()))
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
        }
        other => other,
    }
}

/// Probe `GET /health` on `addr` with bounded connect/read/write timeouts.
pub fn probe_health(addr: SocketAddr, timeout: Duration) -> io::Result<HealthStatus> {
    let target = loopback_probe_addr(addr);
    let mut stream = TcpStream::connect_timeout(&target, timeout)?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "GET /health HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader.read_line(&mut status_line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "empty /health HTTP status line",
        ));
    }
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed /health HTTP status: {}", status_line.trim()),
            )
        })?;
    if status_code != 200 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("/health returned HTTP {status_code}"),
        ));
    }

    let mut content_len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let hn = reader.read_line(&mut line)?;
        if hn == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().ok();
            }
        }
    }

    let body = if let Some(len) = content_len {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf)?;
        buf
    };

    serde_json::from_slice::<HealthStatus>(&body).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid /health JSON payload: {e}"),
        )
    })
}

/// Inspect `listen_addr` to detect an already-running `asa-client-stream` instance.
/// - Same `service` and matching canonical `origin_url` -> `ReuseExisting` (caller exits 0).
/// - Same `service` with a different `origin_url` -> fail closed (`AddrInUse`).
/// - Unrelated HTTP service or no listener -> `ProceedToBind` (bind will fail if port is occupied).
pub fn check_existing_instance(
    listen_addr: SocketAddr,
    origin_url: &str,
    timeout: Duration,
) -> io::Result<SingleInstanceOutcome> {
    if listen_addr.port() == 0 {
        return Ok(SingleInstanceOutcome::ProceedToBind);
    }
    let expected_origin = normalize_origin_url(origin_url);
    match probe_health(listen_addr, timeout) {
        Ok(health) if health.ok && health.service.as_deref() == Some(SERVICE_NAME) => {
            let live_origin = health
                .origin_url
                .as_deref()
                .map(normalize_origin_url)
                .unwrap_or_default();
            if live_origin == expected_origin {
                Ok(SingleInstanceOutcome::ReuseExisting(health))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!(
                        "{SERVICE_NAME} is already serving {listen_addr} (pid={:?}) with a different origin_url ('{live_origin}' != '{expected_origin}')",
                        health.pid
                    ),
                ))
            }
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("port {listen_addr} is already in use by another HTTP service"),
        )),
        Err(_) => Ok(SingleInstanceOutcome::ProceedToBind),
    }
}

// ---------------------------------------------------------------------------
// Event-driven OS PID watcher (zero polling sleeps!)
// ---------------------------------------------------------------------------

pub enum PidAttach {
    Attached(PidWatcher),
    AlreadyExited,
}

#[cfg(windows)]
mod os_watch {
    use std::ffi::c_void;
    use std::io;

    type Handle = *mut c_void;

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;
    const ERROR_INVALID_PARAMETER: i32 = 87;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn SetConsoleCtrlHandler(
            handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    pub struct PidWatcher {
        pid: u32,
        handle: Handle,
    }

    // SAFETY: Win32 process synchronization handles can be waited on and closed from any thread.
    unsafe impl Send for PidWatcher {}

    impl PidWatcher {
        pub fn attach(pid: u32) -> io::Result<super::PidAttach> {
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                    return Ok(super::PidAttach::AlreadyExited);
                }
                return Err(io::Error::new(
                    err.kind(),
                    format!("OpenProcess(SYNCHRONIZE, pid={pid}) failed: {err}"),
                ));
            }
            Ok(super::PidAttach::Attached(Self { pid, handle }))
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        /// Block until the watched process terminates using kernel `WaitForSingleObject` (0 polling sleeps).
        pub fn wait_for_exit(self) -> io::Result<()> {
            let rc = unsafe { WaitForSingleObject(self.handle, INFINITE) };
            if rc == WAIT_OBJECT_0 {
                Ok(())
            } else if rc == WAIT_FAILED {
                Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!(
                        "WaitForSingleObject(pid={}) failed: {}",
                        self.pid,
                        io::Error::last_os_error()
                    ),
                ))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!(
                        "WaitForSingleObject(pid={}) returned unexpected code 0x{rc:08x}",
                        self.pid
                    ),
                ))
            }
        }
    }

    impl Drop for PidWatcher {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }

    pub fn install_console_ctrl_handler(handler: unsafe extern "system" fn(u32) -> i32) {
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
}

#[cfg(target_os = "linux")]
mod os_watch {
    use std::ffi::{c_int, c_long, c_short};
    use std::io;

    // Linux universal syscall number for `pidfd_open` (kernel >= 5.3, x86_64 & aarch64).
    const SYS_PIDFD_OPEN: c_long = 434;
    const POLLIN: c_short = 0x0001;
    const ESRCH: i32 = 3;
    const EINTR: i32 = 4;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    unsafe extern "C" {
        fn syscall(num: c_long, ...) -> c_long;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
        fn close(fd: c_int) -> c_int;
    }

    pub struct PidWatcher {
        pid: u32,
        pidfd: c_int,
    }

    impl PidWatcher {
        pub fn attach(pid: u32) -> io::Result<super::PidAttach> {
            let fd = unsafe { syscall(SYS_PIDFD_OPEN, pid as c_int, 0u32) };
            if fd < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ESRCH) {
                    return Ok(super::PidAttach::AlreadyExited);
                }
                return Err(io::Error::new(
                    err.kind(),
                    format!("pidfd_open(pid={pid}) failed: {err}"),
                ));
            }
            Ok(super::PidAttach::Attached(Self {
                pid,
                pidfd: fd as c_int,
            }))
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        /// Block until the watched process terminates using kernel `poll(pidfd)` (0 polling sleeps).
        pub fn wait_for_exit(self) -> io::Result<()> {
            let mut pfd = PollFd {
                fd: self.pidfd,
                events: POLLIN,
                revents: 0,
            };
            loop {
                let rc = unsafe { poll(&mut pfd as *mut PollFd, 1, -1) };
                if rc > 0 {
                    return Ok(());
                }
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(EINTR) {
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    impl Drop for PidWatcher {
        fn drop(&mut self) {
            if self.pidfd >= 0 {
                unsafe {
                    let _ = close(self.pidfd);
                }
                self.pidfd = -1;
            }
        }
    }
}

#[cfg(all(not(windows), not(target_os = "linux")))]
mod os_watch {
    use std::ffi::c_int;
    use std::io;
    use std::time::Duration;

    const ESRCH: i32 = 3;

    unsafe extern "C" {
        fn kill(pid: c_int, sig: c_int) -> c_int;
    }

    pub struct PidWatcher {
        pid: u32,
    }

    impl PidWatcher {
        pub fn attach(pid: u32) -> io::Result<super::PidAttach> {
            let rc = unsafe { kill(pid as c_int, 0) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ESRCH) {
                    return Ok(super::PidAttach::AlreadyExited);
                }
                return Err(err);
            }
            Ok(super::PidAttach::Attached(Self { pid }))
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        pub fn wait_for_exit(self) -> io::Result<()> {
            loop {
                let rc = unsafe { kill(self.pid as c_int, 0) };
                if rc != 0 {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

pub use os_watch::PidWatcher;

struct ShutdownSignal {
    reason: Mutex<Option<ShutdownReason>>,
    cv: Condvar,
}

impl ShutdownSignal {
    fn new() -> Self {
        Self {
            reason: Mutex::new(None),
            cv: Condvar::new(),
        }
    }

    fn trigger(&self, reason: ShutdownReason) {
        let mut g = self.reason.lock().unwrap();
        if g.is_none() {
            *g = Some(reason);
        }
        self.cv.notify_all();
    }

    fn wait_timeout(&self, dur: Duration) -> Option<ShutdownReason> {
        let g = self.reason.lock().unwrap();
        if let Some(ref r) = *g {
            return Some(r.clone());
        }
        let (g2, _) = self.cv.wait_timeout(g, dur).unwrap();
        g2.clone()
    }
}

static GLOBAL_SIGNAL: OnceLock<Mutex<Option<Arc<ShutdownSignal>>>> = OnceLock::new();

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    if let Some(slot) = GLOBAL_SIGNAL.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(sig) = guard.as_ref() {
                sig.trigger(ShutdownReason::Signal);
                return 1;
            }
        }
    }
    0
}

fn register_shutdown_signal(sig: &Arc<ShutdownSignal>) {
    let slot = GLOBAL_SIGNAL.get_or_init(|| {
        #[cfg(windows)]
        os_watch::install_console_ctrl_handler(console_ctrl_handler);
        Mutex::new(None)
    });
    if let Ok(mut g) = slot.lock() {
        *g = Some(sig.clone());
    }
}

fn clear_shutdown_signal() {
    if let Some(slot) = GLOBAL_SIGNAL.get() {
        if let Ok(mut g) = slot.lock() {
            *g = None;
        }
    }
}

/// Run the streaming proxy daemon with single-instance `/health` reuse, L2 persistent disk LRU,
/// and optional event-driven `--watch-pid <pid>` clean auto-shutdown.
pub fn run_daemon(cfg: &ResolvedDaemonConfig, exe_dir: &Path) -> io::Result<DaemonExit> {
    // 1. Single-instance fast check BEFORE touching cache files or binding sockets.
    if let SingleInstanceOutcome::ReuseExisting(health) =
        check_existing_instance(cfg.listen_addr, &cfg.origin_url, HEALTH_PROBE_TIMEOUT)?
    {
        println!(
            "{SERVICE_NAME} already serving http://{} (pid={}, origin={}); reusing existing instance",
            cfg.listen_addr,
            health.pid.unwrap_or(0),
            cfg.origin_url
        );
        let _ = io::stdout().flush();
        return Ok(DaemonExit::ReusedExisting(health));
    }

    // 2. Attach parent PID handle early so a parent exit during startup is never missed.
    let watcher = if let Some(pid) = cfg.watch_pid {
        match PidWatcher::attach(pid)? {
            PidAttach::Attached(w) => Some(w),
            PidAttach::AlreadyExited => {
                println!(
                    "{SERVICE_NAME} watched parent pid={pid} already exited; shutting down cleanly"
                );
                let _ = io::stdout().flush();
                return Ok(DaemonExit::WatchedPidAlreadyExited(pid));
            }
        }
    } else {
        None
    };

    // 3. Load IoStore containers, open persistent L2 disk LRU, and build proxy backend.
    let containers = Arc::new(discover_containers(cfg, exe_dir)?);
    let lru = PersistentDiskLru::open(
        &cfg.cache_dir,
        cfg.cache_mb * 1024 * 1024,
        cfg.ram_mb * 1024 * 1024,
    )?;
    let restored = lru.metrics.restored_from_disk;
    let origin_client = HttpOriginClient::new(&cfg.origin_url)?;
    let proxy = ProxyBackend::with_multi_container_options(
        origin_client,
        lru,
        cfg.force_origin,
        containers.clone(),
        cfg.readahead.then(ReadaheadConfig::default),
        &cfg.virtual_containers,
        cfg.sidecar_dir.as_deref(),
    )?;
    let sidecar_count = proxy.sidecars.len();
    let virtual_count = containers
        .iter()
        .filter(|c| proxy.is_container_virtual(c))
        .count();

    let bind_str = cfg.listen_addr.to_string();
    let health_meta = HealthMetadata {
        origin_url: Some(cfg.origin_url.clone()),
        watch_pid: cfg.watch_pid,
    };

    // 4. Bind listener, handling simultaneous-launch `AddrInUse` races cleanly via `/health` reuse.
    let srv = match LiveIoStoreServer::start_with_health(
        containers.clone(),
        &bind_str,
        WireCompression::Passthrough,
        0,
        Some(proxy.clone()),
        health_meta,
    ) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse && cfg.listen_addr.port() != 0 => {
            let deadline = Instant::now() + Duration::from_millis(250);
            loop {
                match check_existing_instance(cfg.listen_addr, &cfg.origin_url, HEALTH_PROBE_TIMEOUT) {
                    Ok(SingleInstanceOutcome::ReuseExisting(health)) => {
                        println!(
                            "{SERVICE_NAME} already serving http://{} (pid={}, origin={}); reusing existing instance",
                            cfg.listen_addr,
                            health.pid.unwrap_or(0),
                            cfg.origin_url
                        );
                        let _ = io::stdout().flush();
                        return Ok(DaemonExit::ReusedExisting(health));
                    }
                    Err(conflict) => return Err(conflict),
                    Ok(SingleInstanceOutcome::ProceedToBind) => {
                        if Instant::now() >= deadline {
                            return Err(e);
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
        Err(e) => return Err(e),
    };

    let bound_addr = srv.addr;
    println!(
        "Live UE 5.8.3 IoStore CDN-Proxy listening on http://{} -> origin {} ({} containers, {} virtual, {} sidecars, cap={} MiB, ram={} MiB, restored={} blocks, readahead={}, watch_pid={:?})",
        bound_addr,
        cfg.origin_url,
        containers.len(),
        virtual_count,
        sidecar_count,
        cfg.cache_mb,
        cfg.ram_mb,
        restored,
        if cfg.readahead { "on" } else { "off" },
        cfg.watch_pid,
    );
    let _ = io::stdout().flush();

    // 5. Event-driven wait on watched PID (zero polling sleeps!) + console Ctrl-C hook.
    let signal = Arc::new(ShutdownSignal::new());
    register_shutdown_signal(&signal);

    if let Some(w) = watcher {
        let watched_pid = w.pid();
        let sig_bg = signal.clone();
        thread::Builder::new()
            .name(format!("watch-pid-{watched_pid}"))
            .spawn(move || {
                let _ = w.wait_for_exit();
                sig_bg.trigger(ShutdownReason::WatchedPidExited(watched_pid));
            })?;
    }

    let reason = loop {
        if let Some(r) = signal.wait_timeout(Duration::from_secs(60)) {
            break r;
        }
        let _ = proxy.save_hazard(&cfg.cache_dir);
    };

    clear_shutdown_signal();

    // 6. Shut down listener cleanly and flush L2 cache metadata (`lru_index.bin`, `lru_index.json`, `readahead_hazard.json`).
    srv.shutdown();

    Ok(DaemonExit::ShutdownClean {
        reason,
        listen_addr: bound_addr,
    })
}
