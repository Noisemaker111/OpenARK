//! Single libc-backed Linux inotify directory watcher supporting non-blocking drain, blocking poll, and file waits.

/// File names changed since the last drain. `all` means assume everything (first drain,
/// inotify queue overflow, or unavailable inotify).
#[derive(Default, Debug)]
pub struct Changed {
    pub all: bool,
    names: Vec<String>,
}

impl Changed {
    pub fn everything() -> Self {
        Self { all: true, names: vec![] }
    }

    pub fn has(&self, name: &str) -> bool {
        self.all || self.names.iter().any(|n| n == name)
    }

    pub fn any(&self) -> bool {
        self.all || !self.names.is_empty()
    }

    pub fn into_names(self) -> Vec<String> {
        self.names
    }

    fn add(&mut self, name: &str) {
        if !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_string());
        }
    }
}

const IN_Q_OVERFLOW: u32 = 0x4000;
const EVENT_HEAD: usize = 16; // wd: i32, mask: u32, cookie: u32, len: u32

pub fn parse_events(buf: &[u8], out: &mut Changed) {
    let mut at = 0;
    while at + EVENT_HEAD <= buf.len() {
        let mask = u32::from_ne_bytes(buf[at + 4..at + 8].try_into().unwrap());
        let len = u32::from_ne_bytes(buf[at + 12..at + 16].try_into().unwrap()) as usize;
        let name = &buf[(at + EVENT_HEAD).min(buf.len())..(at + EVENT_HEAD + len).min(buf.len())];
        at += EVENT_HEAD + len;
        if mask & IN_Q_OVERFLOW != 0 {
            out.all = true;
            continue;
        }
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        if let Ok(n) = std::str::from_utf8(&name[..end])
            && !n.is_empty()
        {
            out.add(n);
        }
    }
}

pub use os::DirWatch;

#[cfg(target_os = "linux")]
mod os {
    use super::{Changed, parse_events};
    use std::collections::HashMap;
    use std::ffi::{CString, c_void};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const WATCH_MASK: u32 =
        libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
    const POLL_MASK: u32 =
        libc::IN_MODIFY | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_DELETE;
    /// Fallback metadata-diff poll interval when `inotify` is unavailable (`max_user_instances`
    /// exhausted). Diffing directory entries at 2 Hz avoids spamming `Changed::everything()`
    /// across 20+ server modules on every 100 ms / 25 ms tick.
    const FALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(500);

    type EntrySig = (i64, i64, u64); // (mtime_sec, mtime_nsec, size)
    type DirSig = (i64, i64, i64); // (mtime_sec, mtime_nsec, st_size)

    pub struct DirWatch {
        fd: i32,
        watched_dirs: Vec<PathBuf>,
        dir_fds: Vec<(i32, DirSig)>,
        failed: bool,
        first: bool,
        last_read: Option<Instant>,
        fallback_last: Option<Instant>,
        fallback_snap: HashMap<String, EntrySig>,
    }

    impl DirWatch {
        /// Starts watching one directory; the first `drain()` reports `Changed::everything()`.
        pub fn new(dir: &Path) -> Self {
            let mut w = Self::empty();
            w.watch_dir(dir);
            if w.failed {
                eprintln!("ark-watch: no inotify on {}; falling back to polling", dir.display());
            }
            w
        }

        /// Opens a strict watcher for blocking `poll_names` (includes `IN_MODIFY` for live logs).
        /// Returns `None` if inotify cannot be armed on `dir`.
        pub fn open(dir: &Path) -> Option<Self> {
            let mut w = Self::empty();
            if w.fd < 0 {
                return None;
            }
            w.watch_dir_mask(dir, POLL_MASK);
            if w.failed {
                return None;
            }
            w.first = false;
            Some(w)
        }

        /// Starts an empty multi-directory watcher (`watch_dir` adds directories later).
        pub fn empty() -> Self {
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            Self {
                fd,
                watched_dirs: Vec::new(),
                dir_fds: Vec::new(),
                failed: fd < 0,
                first: true,
                last_read: None,
                fallback_last: None,
                fallback_snap: HashMap::new(),
            }
        }

        pub fn watch_dir(&mut self, dir: &Path) {
            self.watch_dir_mask(dir, WATCH_MASK);
        }

        fn watch_dir_mask(&mut self, dir: &Path, mask: u32) {
            if self.watched_dirs.iter().any(|d| d == dir) {
                return;
            }
            if self.fd < 0 {
                self.watched_dirs.push(dir.to_path_buf());
                self.failed = true;
                return;
            }
            let armed = CString::new(dir.as_os_str().as_encoded_bytes())
                .is_ok_and(|c| (unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), mask) }) >= 0);
            self.watched_dirs.push(dir.to_path_buf());
            if !armed {
                self.failed = true;
            }
        }

        pub fn needs_polling(&self) -> bool {
            self.failed
        }

        /// Blocks up to `timeout` for at least one directory event and returns affected filenames.
        pub fn poll_names(&self, timeout: Duration) -> Vec<String> {
            if self.fd < 0 || self.failed {
                return Vec::new();
            }
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if rc <= 0 {
                return Vec::new();
            }
            let mut out = Changed::default();
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                if n <= 0 {
                    break;
                }
                parse_events(&buf[..n as usize], &mut out);
            }
            out.into_names()
        }

        /// Non-blocking drain of pending events. Returns `Changed::everything()` on the first
        /// call. When inotify is unavailable (`failed`), polls directory metadata every 500 ms and
        /// returns only the exact filenames whose `(mtime, size)` changed, appeared, or disappeared.
        pub fn drain(&mut self) -> Changed {
            if std::mem::take(&mut self.first) {
                self.discard();
                if self.fd < 0 || self.failed {
                    self.ensure_dir_fds();
                    self.refresh_dir_sigs();
                    self.fallback_snap = self.snapshot_dirs();
                    self.fallback_last = Some(Instant::now());
                }
                return Changed::everything();
            }
            if self.fd < 0 || self.failed {
                return self.drain_fallback(Instant::now(), FALLBACK_POLL_INTERVAL);
            }
            let mut out = Changed::default();
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                if n <= 0 {
                    break;
                }
                parse_events(&buf[..n as usize], &mut out);
            }
            out
        }

        fn fstat_dir(fd: i32) -> DirSig {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if fd >= 0 && unsafe { libc::fstat(fd, &mut st) } == 0 {
                (st.st_mtime, st.st_mtime_nsec, st.st_size)
            } else {
                (0, 0, 0)
            }
        }

        fn ensure_dir_fds(&mut self) {
            while self.dir_fds.len() < self.watched_dirs.len() {
                let dir = &self.watched_dirs[self.dir_fds.len()];
                let dfd = CString::new(dir.as_os_str().as_encoded_bytes())
                    .ok()
                    .map_or(-1, |c| unsafe {
                        libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
                    });
                self.dir_fds.push((dfd, Self::fstat_dir(dfd)));
            }
        }

        fn refresh_dir_sigs(&mut self) -> bool {
            self.ensure_dir_fds();
            let mut changed = false;
            for (dfd, sig) in &mut self.dir_fds {
                if *dfd < 0 {
                    changed = true;
                    continue;
                }
                let cur = Self::fstat_dir(*dfd);
                if cur != *sig {
                    *sig = cur;
                    changed = true;
                }
            }
            changed
        }

        fn snapshot_dirs(&self) -> HashMap<String, EntrySig> {
            let mut map = HashMap::new();
            for dir in &self.watched_dirs {
                let Ok(rd) = std::fs::read_dir(dir) else { continue };
                for entry in rd.flatten() {
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
                    if let Ok(md) = entry.metadata() {
                        map.insert(name, (md.mtime(), md.mtime_nsec(), md.size()));
                    }
                }
            }
            map
        }

        pub(super) fn drain_fallback(&mut self, now: Instant, min_interval: Duration) -> Changed {
            if self.watched_dirs.is_empty() {
                return Changed::default();
            }
            let dir_changed = self.refresh_dir_sigs();
            if !dir_changed && self.fallback_last.is_some_and(|t| now.duration_since(t) < min_interval) {
                return Changed::default();
            }
            self.fallback_last = Some(now);
            let cur = self.snapshot_dirs();
            let mut out = Changed::default();
            for (name, sig) in &cur {
                if self.fallback_snap.get(name) != Some(sig) {
                    out.add(name);
                }
            }
            for name in self.fallback_snap.keys() {
                if !cur.contains_key(name) {
                    out.add(name);
                }
            }
            self.fallback_snap = cur;
            out
        }

        #[cfg(test)]
        pub(super) fn force_fallback_for_test(&mut self) {
            if self.fd >= 0 {
                unsafe { libc::close(self.fd) };
                self.fd = -1;
            }
            self.failed = true;
        }

        /// Throttled boolean event drain (at most once per `min_interval`), avoiding syscalls on
        /// every 120 Hz tick.
        pub fn drain_any_throttled(&mut self, now: Instant, min_interval: Duration) -> bool {
            if self.fd < 0 || self.last_read.is_some_and(|t| now.duration_since(t) < min_interval) {
                return false;
            }
            self.last_read = Some(now);
            let mut buf = [0u8; 4096];
            let mut any = false;
            loop {
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                if n > 0 {
                    any = true;
                } else {
                    break;
                }
            }
            any
        }

        /// Blocks on `poll(inotify_fd)` until any file in `names` appears inside `dir`, returning
        /// the matching file name without blind sleep polling.
        pub fn wait_for_file<'a>(dir: &Path, names: &[&'a str]) -> &'a str {
            let w = Self::new(dir);
            loop {
                for &name in names {
                    if dir.join(name).exists() {
                        return name;
                    }
                }
                if w.fd >= 0 && !w.failed {
                    let mut pfd = libc::pollfd { fd: w.fd, events: libc::POLLIN, revents: 0 };
                    unsafe { libc::poll(&mut pfd, 1, 250) };
                    w.discard();
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        fn discard(&self) {
            let mut buf = [0u8; 4096];
            while self.fd >= 0 && unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) } > 0 {}
        }
    }

    impl Drop for DirWatch {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe { libc::close(self.fd) };
            }
            for &(dfd, _) in &self.dir_fds {
                if dfd >= 0 {
                    unsafe { libc::close(dfd) };
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod os {
    use std::path::Path;
    use std::time::Duration;

    pub struct DirWatch(());

    impl DirWatch {
        pub fn open(_dir: &Path) -> Option<Self> {
            None
        }

        pub fn poll_names(&self, _timeout: Duration) -> Vec<String> {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(mask: u32, name: &str) -> Vec<u8> {
        let padded = (name.len() + 1).div_ceil(16) * 16;
        let mut v = vec![];
        v.extend(1i32.to_ne_bytes());
        v.extend(mask.to_ne_bytes());
        v.extend(0u32.to_ne_bytes());
        v.extend((padded as u32).to_ne_bytes());
        let mut n = name.as_bytes().to_vec();
        n.resize(padded, 0);
        v.extend(n);
        v
    }

    #[test]
    fn names_from_several_events_and_overflow_means_everything() {
        let mut buf = event(0x8, "live-mods.txt");
        buf.extend(event(0x80, "sampler.start"));
        buf.extend(event(0x8, "live-mods.txt"));
        let mut c = Changed::default();
        parse_events(&buf, &mut c);
        assert!(c.has("live-mods.txt") && c.has("sampler.start") && !c.has("live-settings.kv"));
        assert!(!c.all);
        parse_events(&event(IN_Q_OVERFLOW, ""), &mut c);
        assert!(c.has("anything"));
        assert!(!Changed::default().any());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn quiet_folder_reports_nothing_and_write_reports_name() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-contracts-watch-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("early.req"), "1").unwrap();
        let mut w = DirWatch::new(&dir);
        assert!(w.drain().all);
        assert!(!w.drain().any());
        std::fs::write(dir.join("probe.req"), "1").unwrap();
        let tmp = dir.join("live-mods.txt.tmp");
        std::fs::write(&tmp, "1").unwrap();
        std::fs::rename(&tmp, dir.join("live-mods.txt")).unwrap();
        let c = if w.needs_polling() {
            w.drain_fallback(std::time::Instant::now(), std::time::Duration::ZERO)
        } else {
            w.drain()
        };
        assert!(c.has("probe.req") && c.has("live-mods.txt") && !c.all);
        std::fs::remove_file(dir.join("probe.req")).unwrap();
        let c_del = if w.needs_polling() {
            w.drain_fallback(std::time::Instant::now(), std::time::Duration::ZERO)
        } else {
            w.drain()
        };
        assert!(c_del.has("probe.req"));
        assert!(!w.drain().any());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fallback_diff_reports_only_changed_names_and_stays_quiet() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-contracts-watch-fb-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("seed.kv"), "a=1").unwrap();
        let mut w = DirWatch::new(&dir);
        w.force_fallback_for_test();
        assert!(w.drain().all);
        // Within poll interval, drain returns empty with zero rescans.
        assert!(!w.drain().any());
        // Create + modify after interval -> only changed names reported, not `all`.
        std::fs::write(dir.join("handover-save.req"), "id1").unwrap();
        let c = w.drain_fallback(std::time::Instant::now(), std::time::Duration::ZERO);
        assert!(c.has("handover-save.req") && !c.has("seed.kv") && !c.all);
        // Quiet after snapshot update.
        assert!(!w.drain_fallback(std::time::Instant::now(), std::time::Duration::ZERO).any());
        // Delete reported.
        std::fs::remove_file(dir.join("handover-save.req")).unwrap();
        let c2 = w.drain_fallback(std::time::Instant::now(), std::time::Duration::ZERO);
        assert!(c2.has("handover-save.req") && !c2.all);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
