//! Safe Linux inotify directory/file watchers and pidfd exit watchers replacing poll loops and tail.
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const DEFAULT_MASK: u32 =
    libc::IN_MODIFY | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_DELETE;

/// Parses nul-terminated event filenames out of a raw `inotify_event` read buffer.
#[cfg(target_os = "linux")]
fn parse_inotify_names(buf: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let hdr_sz = std::mem::size_of::<libc::inotify_event>();
    let mut off = 0usize;
    while off + hdr_sz <= buf.len() {
        let ev = unsafe { &*(buf.as_ptr().add(off) as *const libc::inotify_event) };
        let name_len = ev.len as usize;
        if name_len > 0 && off + hdr_sz + name_len <= buf.len() {
            let raw = &buf[off + hdr_sz..off + hdr_sz + name_len];
            let s = raw.split(|&b| b == 0).next().unwrap_or(&[]);
            if let Ok(name) = std::str::from_utf8(s) {
                names.push(name.to_string());
            }
        }
        off += hdr_sz + name_len;
    }
    names
}

/// RAII Linux inotify directory watcher so callers can block on `poll(2)` without sleep loops.
pub struct DirWatch {
    #[cfg(target_os = "linux")]
    fd: libc::c_int,
    #[cfg(not(target_os = "linux"))]
    _dummy: (),
}

impl DirWatch {
    #[cfg(target_os = "linux")]
    pub fn open(dir: &Path) -> Option<Self> {
        use std::ffi::CString;
        let cdir = CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let wd = unsafe { libc::inotify_add_watch(fd, cdir.as_ptr(), DEFAULT_MASK) };
        if wd < 0 {
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Self { fd })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(_dir: &Path) -> Option<Self> {
        None
    }

    /// Blocks up to `timeout` for at least one directory event and returns affected filenames.
    #[cfg(target_os = "linux")]
    pub fn poll_names(&self, timeout: Duration) -> Vec<String> {
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc <= 0 {
            return Vec::new();
        }
        let mut buf = [0u8; 4096];
        let mut out = Vec::new();
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            out.extend(parse_inotify_names(&buf[..n as usize]));
        }
        out
    }

    #[cfg(not(target_os = "linux"))]
    pub fn poll_names(&self, _timeout: Duration) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
impl Drop for DirWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

/// Waits up to `timeout` for an inotify event on `target_name` inside `dir`.
pub fn wait_dir_file_event(dir: &Path, target_name: &str, timeout: Duration) -> bool {
    let Some(watch) = DirWatch::open(dir) else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let names = watch.poll_names(rem);
        if names.iter().any(|n| n == target_name) {
            return true;
        }
    }
    false
}

/// Waits up to `timeout` for an inotify event on `path` (watched through its parent directory).
pub fn wait_file_modified(path: &Path, timeout: Duration) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    wait_dir_file_event(parent, name, timeout)
}

/// Arms an inotify watch on `dir` BEFORE evaluating `check()`, then blocks on `poll(2)` until
/// `check()` returns `Some(v)` or `timeout` elapses. Avoids both lost wakeups and sleep polling.
pub fn wait_until_in_dir<T>(
    dir: &Path,
    watch_names: &[&str],
    timeout: Duration,
    mut check: impl FnMut() -> Option<T>,
) -> Option<T> {
    let watch = DirWatch::open(dir);
    if let Some(v) = check() {
        return Some(v);
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        if let Some(ref w) = watch {
            let names = w.poll_names(rem.min(Duration::from_millis(500)));
            if watch_names.is_empty() || names.is_empty() || names.iter().any(|n| watch_names.iter().any(|t| n == t)) {
                if let Some(v) = check() {
                    return Some(v);
                }
            }
        } else {
            // Non-Linux fallback (never reached on the Linux VPS).
            std::thread::sleep(rem.min(Duration::from_millis(25)));
            if let Some(v) = check() {
                return Some(v);
            }
        }
    }
    check()
}

/// Spawns a background thread calling `on_change()` whenever `target_name` is moved/closed in `dir`.
/// Exits cleanly when `on_change()` returns `false`.
#[cfg(target_os = "linux")]
pub fn spawn_dir_watch_thread(
    dir: &Path,
    target_name: &'static str,
    on_change: impl Fn() -> bool + Send + 'static,
) {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let Some(watch) = DirWatch::open(&dir) else { return };
        loop {
            let names = watch.poll_names(Duration::from_secs(60));
            if names.iter().any(|n| n == target_name) && !on_change() {
                return;
            }
        }
    });
}

/// Watches `pid` via Linux `pidfd_open` + `poll(2)` and invokes `on_exit` the instant it exits.
/// Falls back cleanly on kernels without `SYS_pidfd_open`.
#[cfg(target_os = "linux")]
pub fn spawn_pid_watch(pid: u32, on_exit: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let pfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) as libc::c_int };
        if pfd >= 0 {
            let mut fds = libc::pollfd { fd: pfd, events: libc::POLLIN, revents: 0 };
            loop {
                let rc = unsafe { libc::poll(&mut fds, 1, -1) };
                if rc > 0 {
                    break;
                }
                if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
            unsafe { libc::close(pfd) };
            on_exit();
            return;
        }
        // If ESRCH, the process already exited before we could open a pidfd.
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            on_exit();
            return;
        }
        // Fallback if pidfd_open is unavailable (e.g. older container seccomp filter).
        let _ = std::process::Command::new("tail")
            .args([&format!("--pid={pid}"), "-f", "/dev/null"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        on_exit();
    });
}

#[cfg(not(target_os = "linux"))]
pub fn spawn_pid_watch(_pid: u32, _on_exit: impl FnOnce() + Send + 'static) {}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn wait_until_in_dir_wakes_immediately_on_atomic_rename() {
        let dir = std::env::temp_dir().join(format!("ark-inotify-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("receipt.json");
        let tmp = dir.join("receipt.json.tmp");

        let dir2 = dir.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            std::fs::write(&tmp, r#"{"ok":true}"#).unwrap();
            std::fs::rename(&tmp, dir2.join("receipt.json")).unwrap();
        });

        let t0 = Instant::now();
        let got = wait_until_in_dir(&dir, &["receipt.json"], Duration::from_secs(2), || {
            std::fs::read_to_string(&target).ok()
        });
        h.join().unwrap();
        assert_eq!(got.as_deref(), Some(r#"{"ok":true}"#));
        assert!(t0.elapsed() < Duration::from_millis(500), "woke slowly: {:?}", t0.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
