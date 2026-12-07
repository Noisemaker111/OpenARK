//! Live mod installs for the Linux ARK server: a Workshop mod added in the panel goes
//! into a running map without a restart. arkfix loads this library and calls
//! `livemods_tick` from `AShooterGameMode::Tick` (the game thread); it reloads the
//! library when the file changes, so a change here needs a build and a copy, not a map
//! restart (`tools/livemod/dev.sh`).
//!
//! The map's folder (the one holding `live-settings.kv`) is the interface:
//! `live-mods.txt` is the wanted list (panel-written, one Workshop id per line, highest
//! priority first); `live-mods.json` is the receipt: what is loaded, what was added and
//! how long the game thread stood still for it.

pub mod plan;
#[cfg(target_os = "linux")]
mod mount;

#[cfg(target_os = "linux")]
mod tick {
    use crate::{mount, plan};
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, c_char};
    use std::path::{Path, PathBuf};
    use std::time::{Instant, UNIX_EPOCH};

    thread_local! {
        static LAST_CHECK: Cell<Option<Instant>> = const { Cell::new(None) };
        static LAST_MTIME: Cell<(u64, u32)> = const { Cell::new((0, 0)) };
        static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Called every game-mode tick with the map's folder; acts at most every 500 ms.
    ///
    /// # Safety
    /// `dir` is a NUL-terminated path; the caller is the game thread.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_tick(dir: *const c_char) {
        let now = Instant::now();
        if LAST_CHECK.with(|c| c.get().is_some_and(|t| now.duration_since(t).as_millis() < 500)) {
            return;
        }
        LAST_CHECK.with(|c| c.set(Some(now)));
        if DIR.with(|d| d.borrow().is_none()) {
            let Ok(s) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
            DIR.with(|d| *d.borrow_mut() = Some(PathBuf::from(s)));
        }
        let dir = DIR.with(|d| d.borrow().clone().unwrap());
        check(&dir);
    }

    fn check(dir: &Path) {
        let path = dir.join("live-mods.txt");
        let Ok(meta) = std::fs::metadata(&path) else { return };
        let dur = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
        let mtime = (dur.as_secs(), dur.subsec_nanos());
        if LAST_MTIME.with(|m| m.replace(mtime)) == mtime {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let wanted = plan::parse(&text);
        let active = mount::active_ids();
        let list = |v: &[u64]| v.iter().map(|id| format!("\"{id}\"")).collect::<Vec<_>>().join(",");
        let body = match plan::plan(&active, &wanted) {
            plan::Plan::Nothing => format!("\"ok\":true,\"added\":[],\"mods\":[{}]", list(&active)),
            plan::Plan::NeedsRestart(why) => format!("\"ok\":false,\"restart\":true,\"why\":\"{why}\",\"mods\":[{}]", list(&active)),
            plan::Plan::Add(new) => match mount::mount(&wanted) {
                Ok(m) => {
                    eprintln!("livemods: mounted [{}] in {:.0} ms", list(&new), m.ms);
                    format!("\"ok\":true,\"added\":[{}],\"mods\":[{}],\"freeze_ms\":{:.1}", list(&new), list(&m.loaded), m.ms)
                }
                Err(e) => {
                    eprintln!("livemods: mount failed: {e}");
                    format!("\"ok\":false,\"why\":\"{}\",\"mods\":[{}]", e.replace('"', "'"), list(&mount::active_ids()))
                }
            },
        };
        let tmp = dir.join("live-mods.json.tmp");
        if std::fs::write(&tmp, format!("{{\"mtime_s\":{},\"mtime_ns\":{},{body}}}\n", mtime.0, mtime.1)).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("live-mods.json"));
        }
    }
}
