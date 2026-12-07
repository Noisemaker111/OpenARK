//! Live mod installs for the Linux ARK server: a Workshop mod added in the panel goes
//! into a running map, and into every connected player's game, without a restart.
//! arkfix loads this library, calls `livemods_tick` from `AShooterGameMode::Tick` (the
//! game thread) and `livemods_command` for each `ServerGlobalCommand`; it reloads the
//! library when the file changes, so a change here needs a build and a copy, not a map
//! restart (`tools/livemod/dev.sh`).
//!
//! The map's folder (the one holding `live-settings.kv`) is the interface:
//! `live-mods.txt` is the wanted list (panel-written, one Workshop id per line, highest
//! priority first); `live-mods.json` is the receipt: phase, who is still downloading,
//! what is loaded and how long the server and each client stood still for it.

pub mod live_settings;
pub mod payload_ver;
pub mod pings;
pub mod plan;
pub mod sync;
#[cfg(target_os = "linux")]
mod analytics;
#[cfg(target_os = "linux")]
mod census;
#[cfg(target_os = "linux")]
pub(crate) mod gate;
#[cfg(target_os = "linux")]
mod mount;
#[cfg(target_os = "linux")]
mod players;
#[cfg(target_os = "linux")]
mod reflect;
#[cfg(target_os = "linux")]
mod rpc;
#[cfg(target_os = "linux")]
mod spawns;
#[cfg(target_os = "linux")]
mod sampler;
#[cfg(target_os = "linux")]
mod weapons;

#[cfg(target_os = "linux")]
mod tick {
    use crate::players::{self, Player};
    use crate::sync::{self, Out, Sync};
    use crate::{mount, plan};
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::path::{Path, PathBuf};
    use std::time::{Instant, UNIX_EPOCH};

    const IN_NONBLOCK: i32 = 0o4000;
    const IN_CLOEXEC: i32 = 0o2000000;
    const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    const IN_MOVED_TO: u32 = 0x0000_0080;
    const IN_CREATE: u32 = 0x0000_0100;

    unsafe extern "C" {
        fn inotify_init1(flags: i32) -> i32;
        fn inotify_add_watch(fd: i32, pathname: *const c_char, mask: u32) -> i32;
        fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
    }

    /// Non-blocking `inotify` watcher on the map's state directory so steady-state ticks
    /// perform zero `open`/`stat` syscalls when no control file changed.
    struct DirWatch {
        fd: i32,
        armed: bool,
    }

    impl DirWatch {
        fn new(dir: &Path) -> Self {
            let fd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
            let mut armed = false;
            if fd >= 0 {
                if let Ok(c) = CString::new(dir.as_os_str().as_encoded_bytes()) {
                    let wd = unsafe { inotify_add_watch(fd, c.as_ptr(), IN_MOVED_TO | IN_CLOSE_WRITE | IN_CREATE) };
                    armed = wd >= 0;
                }
            }
            Self { fd, armed }
        }

        fn drain_events(&self) -> bool {
            if !self.armed || self.fd < 0 {
                return true; // fallback if inotify unavailable
            }
            let mut buf = [0u8; 4096];
            let mut any = false;
            loop {
                let n = unsafe { read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                if n > 0 {
                    any = true;
                } else {
                    break;
                }
            }
            any
        }
    }

    impl Drop for DirWatch {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe { close(self.fd) };
            }
        }
    }

    struct State {
        dir: PathBuf,
        watch: DirWatch,
        initialized: bool,
        last_periodic: Option<Instant>,
        last_fallback_fs: Option<Instant>,
        mtime: (u64, u32),
        sync: Sync<Player>,
        on: Vec<Player>,
        last: String,
        freeze_ms: Option<f64>,
        gate_refusal: Option<String>,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
        static GAME_MODE: Cell<usize> = const { Cell::new(0) };
    }

    /// 1-arg entry kept for maps running pre-v2 `libarkfix.so` so they still get live
    /// dino census without restarting.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_tick(dir: *const c_char) {
        if dir.is_null() {
            return;
        }
        let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
        let path = Path::new(d);
        crate::census::tick(path);
        crate::live_settings::tick(path, 0);
        crate::spawns::tick(path);
        crate::payload_ver::tick(path);
    }

    /// Called every game-mode tick with the map's folder and the game mode.
    ///
    /// # Safety
    /// `dir` is a NUL-terminated path; the caller is the game thread.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_tick_v2(dir: *const c_char, game_mode: usize) {
        GAME_MODE.set(game_mode);
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.is_none() {
                let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
                let dir = PathBuf::from(d);
                let watch = DirWatch::new(&dir);
                *s = Some(State {
                    dir,
                    watch,
                    initialized: false,
                    last_periodic: None,
                    last_fallback_fs: None,
                    mtime: (0, 0),
                    sync: Sync::default(),
                    on: vec![],
                    last: String::new(),
                    freeze_ms: None,
                    gate_refusal: None,
                });
            }
            tick(s.as_mut().unwrap(), game_mode);
        });
    }

    /// A client's `ServerGlobalCommand`; true when it was ours (the game never sees it).
    ///
    /// # Safety
    /// `text` is the RPC's `FString`; the caller is the game thread.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_command_v2(pc: usize, text: *const u8) -> bool {
        let text = players::fstring(text);
        if !text.starts_with("arkmods ") {
            return false;
        }
        eprintln!("livemods: command from {pc:#x}: {text}");
        if text.starts_with("arkmods ping ") {
            STATE.with(|s| {
                if let Some(st) = s.borrow().as_ref() {
                    if let Some(&p) = st.on.iter().find(|p| p.pc == pc) {
                        crate::pings::client_command(p, &text);
                    }
                }
            });
            return true;
        }
        let Some(r) = sync::parse_reply(&text) else { return true };
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(st) = s.as_mut() else { return };
            let Some(&p) = st.on.iter().find(|p| p.pc == pc) else {
                eprintln!("livemods: {pc:#x} isn't a connected player's controller ({:?})", st.on);
                return;
            };
            eprintln!("livemods: {} says {}", players::name(p), &text[8..]);
            let out = st.sync.reply(p, r);
            send(&out);
            receipt(st);
        });
        true
    }

    fn send(out: &[Out<Player>]) {
        for o in out {
            if let Out::Send(p, text) = o {
                if !players::send(*p, text) {
                    eprintln!("livemods: couldn't send '{text}' to {}", players::name(*p));
                }
            }
        }
    }

    fn installed(id: u64) -> bool {
        Path::new(&format!("../../Content/Mods/{id}.mod")).exists()
    }

    fn tick(st: &mut State, gm: usize) {
        // Fast path for active per-frame hooks only (1 relaxed atomic / TLS check each).
        crate::sampler::end_frame_if_active();
        if crate::census::probe_is_active() {
            crate::census::tick(&st.dir);
        }

        let now = Instant::now();
        let periodic_due = !st.initialized || st.last_periodic.is_none_or(|t| now.duration_since(t).as_millis() >= 100);
        if !periodic_due && st.sync.pending.is_none() {
            return;
        }

        let fs_changed = if !st.initialized {
            st.initialized = true;
            st.last_fallback_fs = Some(now);
            true
        } else if periodic_due {
            let ev = st.watch.drain_events();
            let fallback = st.last_fallback_fs.is_none_or(|t| now.duration_since(t).as_secs() >= 5);
            if ev || fallback {
                st.last_fallback_fs = Some(now);
            }
            ev || fallback
        } else {
            false
        };

        if periodic_due {
            st.last_periodic = Some(now);
            crate::payload_ver::tick(&st.dir);
            let on = players::connected(gm);
            if on != st.on {
                st.on = on.clone();
                let out = st.sync.players_with_payload(&on, crate::payload_ver::current_wanted());
                send(&out);
                receipt(st);
            }
            crate::analytics::tick(&st.dir, gm);
            crate::pings::tick(&st.sync.capable);
            crate::spawns::tick(&st.dir);
            if fs_changed {
                check_list(st, now);
                check_reload_req(st);
                check_reconnect(st);
                crate::census::tick(&st.dir);
                crate::weapons::tick(&st.dir);
                crate::sampler::tick(&st.dir);
                crate::live_settings::tick(&st.dir, gm);
            } else {
                crate::census::tick_periodic(&st.dir);
            }
        }
        if st.sync.pending.is_some() {
            let ready = st.sync.pending.as_ref().is_some_and(|p| p.new.iter().all(|&id| installed(id)));
            for o in st.sync.step(ready, now) {
                match o {
                    Out::Send(..) => send(&[o]),
                    Out::Mount(wanted) => {
                        let active = mount::active_ids();
                        let added: Vec<u64> = wanted.iter().copied().filter(|id| !active.contains(id)).collect();
                        let mut refused: Option<String> = None;
                        for id in &added {
                            if let Err(why) = crate::gate::verify_mod_mount(&st.dir, *id) {
                                eprintln!("livemods: GATE REFUSED mount of mod {id}: {why}");
                                refused = Some(why);
                                break;
                            }
                        }
                        if let Some(why) = refused {
                            st.gate_refusal = Some(why);
                        } else {
                            st.gate_refusal = None;
                            match mount::mount(&wanted) {
                                Ok(m) => {
                                    eprintln!("livemods: mounted [{}] in {:.0} ms", sync::ids(&wanted), m.ms);
                                    st.freeze_ms = Some(m.ms);
                                }
                                Err(e) => eprintln!("livemods: mount failed: {e}"),
                            }
                        }
                        st.last.clear();
                    }
                }
            }
            receipt(st);
        }
    }

    /// Triggered by the panel right before a process handover: tells every connected
    /// player to reconnect automatically (`arkmods reconnect` for DLL clients, native
    /// `ClientTravel` for vanilla clients) and writes `live-reconnect.done`.
    fn check_reconnect(st: &mut State) {
        let req = st.dir.join("live-reconnect.txt");
        let Ok(raw) = std::fs::read_to_string(&req) else { return };
        let _ = std::fs::remove_file(&req);
        let line = raw.trim();
        if line.is_empty() {
            return;
        }
        let mut parts = line.splitn(3, '|');
        let addr = parts.next().unwrap_or("").trim();
        let _qport = parts.next().unwrap_or("").trim();
        let pw = parts.next().unwrap_or("").trim();
        let travel_url = if pw.is_empty() { addr.to_string() } else { format!("{addr}?Password={pw}") };
        let mut sent = 0usize;
        for &p in &st.on {
            let ok = if st.sync.capable.contains(&p) {
                players::send(p, &format!("reconnect {line}"))
            } else {
                players::client_travel(p, &travel_url)
            };
            if ok {
                sent += 1;
            }
            eprintln!("livemods: handover reconnect -> {} (dll={}, ok={ok})", players::name(p), st.sync.capable.contains(&p));
        }
        let done = st.dir.join("live-reconnect.done");
        let tmp = st.dir.join("live-reconnect.done.tmp");
        if std::fs::write(&tmp, format!("{sent}\n")).is_ok() {
            let _ = std::fs::rename(&tmp, &done);
        }
    }

    /// On testmaps, `<state_dir>/live-mod-reload.req` asks livemods to rescan and re-mount
    /// already-active mods (e.g. after editing a cooked data mod like 123456789) and updates
    /// `live-mods.json` with `reload_id` so `ark stage mod` sees the real reload finish.
    fn check_reload_req(st: &mut State) {
        if std::env::var("ARKFIX_TESTMAP").ok().is_none_or(|v| v.trim().is_empty()) {
            return;
        }
        let req = st.dir.join("live-mod-reload.req");
        let Ok(raw) = std::fs::read_to_string(&req) else { return };
        let _ = std::fs::remove_file(&req);
        let id = raw.trim().to_string();
        if id.is_empty() {
            return;
        }
        let wanted = std::fs::read_to_string(st.dir.join("live-mods.txt"))
            .map(|t| plan::parse(&t))
            .unwrap_or_default();
        if wanted.is_empty() {
            return;
        }
        match mount::mount(&wanted) {
            Ok(m) => {
                eprintln!("livemods: reloaded [{}] (req {id}) in {:.0} ms", sync::ids(&wanted), m.ms);
                st.freeze_ms = Some(m.ms);
                let _ = std::fs::write(
                    st.dir.join("live-mod-reload.res"),
                    format!("{{\"id\":\"{id}\",\"ok\":true,\"ms\":{:.1}}}\n", m.ms),
                );
            }
            Err(e) => {
                eprintln!("livemods: reload failed (req {id}): {e}");
                let clean = e.replace('"', "'");
                let _ = std::fs::write(
                    st.dir.join("live-mod-reload.res"),
                    format!("{{\"id\":\"{id}\",\"ok\":false,\"error\":\"{clean}\"}}\n"),
                );
            }
        }
        st.last.clear();
        receipt(st);
    }

    fn check_list(st: &mut State, now: Instant) {
        let path = st.dir.join("live-mods.txt");
        let Ok(meta) = std::fs::metadata(&path) else { return };
        let dur = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
        let mtime = (dur.as_secs(), dur.subsec_nanos());
        if st.mtime == mtime {
            return;
        }
        st.mtime = mtime;
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let wanted = plan::parse(&text);
        match plan::plan(&mount::active_ids(), &wanted) {
            plan::Plan::Add(new) => {
                if st.sync.pending.as_ref().is_some_and(|p| p.wanted == wanted) {
                    return;
                }
                // Check staging gate immediately for any already-installed mod before notifying players.
                for &id in &new {
                    if installed(id) {
                        if let Err(why) = crate::gate::verify_mod_mount(&st.dir, id) {
                            eprintln!("livemods: GATE REFUSED mod {id}: {why}");
                            st.gate_refusal = Some(why);
                            st.last.clear();
                            receipt(st);
                            return;
                        }
                    }
                }
                st.gate_refusal = None;
                eprintln!("livemods: adding [{}]; {} players with the DLL start downloading", sync::ids(&new), st.sync.capable.len());
                st.freeze_ms = None;
                let out = st.sync.want(wanted, new, now);
                send(&out);
            }
            plan::Plan::NeedsRestart(why) => eprintln!("livemods: needs a restart: {why}"),
            plan::Plan::Nothing => {}
        }
        st.last.clear();
        receipt(st);
    }

    /// Rewrites `live-mods.json` when what it says changed.
    fn receipt(st: &mut State) {
        let q = |v: &[u64]| v.iter().map(|id| format!("\"{id}\"")).collect::<Vec<_>>().join(",");
        let active = mount::active_ids();
        let wanted = std::fs::read_to_string(st.dir.join("live-mods.txt")).map(|t| plan::parse(&t)).unwrap_or_default();
        let (phase, restart): (&str, Option<String>) = if let Some(ref why) = st.gate_refusal {
            ("gate_refused", Some(why.replace('"', "'")))
        } else {
            match (&st.sync.pending, plan::plan(&active, &wanted)) {
                (Some(p), _) if p.mount_sent.is_some() => ("mounting", None),
                (Some(p), _) if !p.new.iter().all(|&id| installed(id)) => ("server downloading", None),
                (Some(_), _) => ("players downloading", None),
                (None, plan::Plan::NeedsRestart(why)) => ("needs restart", Some(why)),
                (None, plan::Plan::Add(_)) => ("failed", None),
                (None, plan::Plan::Nothing) => ("done", None),
            }
        };
        let waiting = st.sync.waiting_on();
        let player = |p: &Player| {
            let status = if waiting.contains(p) {
                "downloading".to_string()
            } else if let Some(ms) = st.sync.mounted.get(p) {
                format!("mounted in {ms:.0} ms")
            } else if let Some(Err(why)) = st.sync.pending.as_ref().and_then(|pd| pd.answers.get(p)) {
                format!("failed: {why}")
            } else if st.sync.capable.contains(p) {
                "ready".into()
            } else {
                "no DLL".into()
            };
            let pv = st.sync.payload_versions.get(p).copied();
            let pv_field = match pv {
                Some(v) => format!(",\"payload_version\":{v}"),
                None => String::new(),
            };
            format!(
                "{{\"name\":\"{}\",\"status\":\"{}\"{pv_field}}}",
                players::name(*p).replace('"', "'"),
                status.replace('"', "'")
            )
        };
        let body = format!(
            "{{\"mtime_s\":{},\"mtime_ns\":{},\"phase\":\"{phase}\",{}\"mods\":[{}],\"wanted\":[{}],\"freeze_ms\":{},\"players\":[{}]}}\n",
            st.mtime.0,
            st.mtime.1,
            restart.map(|w| format!("\"why\":\"{w}\",")).unwrap_or_default(),
            q(&active),
            q(&wanted),
            st.freeze_ms.map(|m| format!("{m:.1}")).unwrap_or("null".into()),
            st.on.iter().map(player).collect::<Vec<_>>().join(",")
        );
        if body == st.last {
            return;
        }
        st.last = body.clone();
        let tmp = st.dir.join("live-mods.json.tmp");
        if std::fs::write(&tmp, &body).is_ok() {
            let _ = std::fs::rename(&tmp, st.dir.join("live-mods.json"));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::DirWatch;
        use std::time::{SystemTime, UNIX_EPOCH};

        #[test]
        fn dir_watch_fires_only_when_file_written() {
            let ns = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("livemods-watch-test-{ns}"));
            std::fs::create_dir_all(&dir).unwrap();
            let w = DirWatch::new(&dir);
            assert!(w.armed, "inotify should arm on temp dir");
            assert!(!w.drain_events(), "no events before any write");
            std::fs::write(dir.join("probe.req"), "1").unwrap();
            assert!(w.drain_events(), "event must fire after file write");
            assert!(!w.drain_events(), "second drain must be empty");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
