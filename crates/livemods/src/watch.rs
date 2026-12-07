//! Which control files in the map's state folder changed, from one inotify watch, so a
//! quiet tick makes no file system calls at all. Every module asks `Changed::has(name)`
//! instead of opening or stat-ing its own files every tick.

/// File names that changed since the last drain. `all` means "assume everything": the
/// first drain, an inotify queue overflow, or no inotify at all.
#[derive(Default, Debug)]
pub struct Changed {
    pub all: bool,
    names: Vec<String>,
}

impl Changed {
    pub fn everything() -> Self {
        Changed { all: true, names: vec![] }
    }

    pub fn has(&self, name: &str) -> bool {
        self.all || self.names.iter().any(|n| n == name)
    }

    pub fn any(&self) -> bool {
        self.all || !self.names.is_empty()
    }

    fn add(&mut self, name: &str) {
        if !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_string());
        }
    }
}

const IN_Q_OVERFLOW: u32 = 0x4000;
const EVENT_HEAD: usize = 16; // wd: i32, mask: u32, cookie: u32, len: u32

/// Adds the names in a buffer of `struct inotify_event`s to `out`.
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

#[cfg(target_os = "linux")]
pub use os::Watch;

#[cfg(target_os = "linux")]
mod os {
    use super::Changed;
    use std::ffi::{CString, c_char, c_void};
    use std::path::Path;

    const IN_NONBLOCK: i32 = 0o4000;
    const IN_CLOEXEC: i32 = 0o2000000;
    const IN_ATTRIB: u32 = 0x0000_0004;
    const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    const IN_MOVED_TO: u32 = 0x0000_0080;
    const IN_CREATE: u32 = 0x0000_0100;
    const IN_DELETE: u32 = 0x0000_0200;

    unsafe extern "C" {
        fn inotify_init1(flags: i32) -> i32;
        fn inotify_add_watch(fd: i32, pathname: *const c_char, mask: u32) -> i32;
        fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
    }

    /// A non-blocking inotify watch on one folder; -1 when inotify isn't available, and
    /// then every drain says "everything changed" (the old polling, never a missed file).
    pub struct Watch {
        fd: i32,
        first: bool,
    }

    impl Watch {
        pub fn new(dir: &Path) -> Self {
            let mut fd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
            let mask = IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE | IN_DELETE | IN_ATTRIB;
            let armed = fd >= 0
                && CString::new(dir.as_os_str().as_encoded_bytes())
                    .is_ok_and(|c| unsafe { inotify_add_watch(fd, c.as_ptr(), mask) } >= 0);
            if !armed && fd >= 0 {
                unsafe { close(fd) };
                fd = -1;
            }
            if fd < 0 {
                eprintln!("livemods: no inotify on {}; checking every control file each pass", dir.display());
            }
            Watch { fd, first: true }
        }

        /// What changed since the last call: one `read` that returns at once when quiet.
        pub fn drain(&mut self) -> Changed {
            if self.fd < 0 || std::mem::take(&mut self.first) {
                // The first pass looks at every file: requests written before we started.
                self.discard();
                return Changed::everything();
            }
            let mut out = Changed::default();
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe { read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                if n <= 0 {
                    break;
                }
                super::parse_events(&buf[..n as usize], &mut out);
            }
            out
        }

        fn discard(&self) {
            let mut buf = [0u8; 4096];
            while self.fd >= 0 && unsafe { read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) } > 0 {}
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe { close(self.fd) };
            }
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
        assert_eq!(c.names.len(), 2);
        assert!(!c.all);
        parse_events(&event(IN_Q_OVERFLOW, ""), &mut c);
        assert!(c.has("anything"));
        assert!(!Changed::default().any());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_quiet_folder_reports_nothing_and_a_write_reports_its_name() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("livemods-watch-{ns}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("early.req"), "1").unwrap();
        let mut w = Watch::new(&dir);
        assert!(w.drain().all, "the first pass checks everything");
        assert!(!w.drain().any(), "quiet folder");
        std::fs::write(dir.join("probe.req"), "1").unwrap();
        let tmp = dir.join("live-mods.txt.tmp");
        std::fs::write(&tmp, "1").unwrap();
        std::fs::rename(&tmp, dir.join("live-mods.txt")).unwrap();
        let c = w.drain();
        assert!(c.has("probe.req") && c.has("live-mods.txt") && !c.all);
        std::fs::remove_file(dir.join("probe.req")).unwrap();
        assert!(w.drain().has("probe.req"), "a removed toggle file counts as a change");
        assert!(!w.drain().any());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
