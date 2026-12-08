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

pub mod census_plan;
pub mod hitreg;
pub mod live_settings;
pub mod netrate;
pub mod payload_ver;
pub mod pings;
pub mod plan;
pub mod sync;
pub mod watch;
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

/// Hooks whose classes load late retry every this many livemods passes (about 8.5 s at
/// 10 passes a second), 8 times.
#[cfg(target_os = "linux")]
pub(crate) const RETRY_PASSES: u32 = 85;

#[cfg(target_os = "linux")]
mod tick {
    use crate::players::{self, Player};
    use crate::sync::{self, Out, Sync};
    use crate::watch::{Changed, Watch};
    use crate::{mount, plan};
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, c_char};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    /// How often the slow work runs: players joining, control files, census, pings.
    /// Nothing in it needs the game's tick rate; a player can't tell 100 ms from 8 ms here.
    const PASS: Duration = Duration::from_millis(100);

    struct State {
        dir: PathBuf,
        watch: Watch,
        last_pass: Option<Instant>,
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
                *s = Some(State {
                    watch: Watch::new(&dir),
                    dir,
                    last_pass: None,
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
        if text.starts_with("arkmods hit ") {
            STATE.with(|s| {
                if let Some(st) = s.borrow().as_ref()
                    && let Some(&p) = st.on.iter().find(|p| p.pc == pc)
                {
                    crate::hitreg::client_command(p, &text);
                }
            });
            return true;
        }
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

    /// Every tick does only what needs every tick (a running profiler, a hit waiting to be
    /// settled, a mod install in progress, a probe walking species); the rest runs once per
    /// `PASS`, and a module touches its control files only when the watch says they changed.
    fn tick(st: &mut State, gm: usize) {
        crate::sampler::end_frame();
        crate::hitreg::settle_if_waiting();
        crate::census::probe_step(&st.dir);
        crate::spawns::kill_test_step(&st.dir);
        let now = Instant::now();
        if st.sync.pending.is_some() {
            step_install(st, now);
        }
        if st.last_pass.is_some_and(|t| now.duration_since(t) < PASS) {
            return;
        }
        st.last_pass = Some(now);
        let ch = st.watch.drain();
        pass(st, gm, now, &ch);
    }

    fn pass(st: &mut State, gm: usize, now: Instant, ch: &Changed) {
        let payload_changed = crate::payload_ver::tick(&st.dir, ch);
        let wanted_payload = crate::payload_ver::current_wanted();
        let on = players::connected(gm);
        if on != st.on {
            st.on = on.clone();
            let out = st.sync.players_with_payload(&on, wanted_payload);
            send(&out);
            receipt(st);
        } else if payload_changed {
            let out = st.sync.set_wanted_payload(wanted_payload);
            if !out.is_empty() {
                eprintln!(
                    "livemods: broadcasting payload v{} to {} connected player(s)",
                    wanted_payload.unwrap_or(0),
                    out.len()
                );
                send(&out);
            }
        }
        if ch.has("live-mods.txt") {
            check_list(st, now);
        }
        if ch.has("live-mod-reload.req") {
            check_reload_req(st);
        }
        if ch.has("live-reconnect.txt") {
            check_reconnect(st);
        }
        crate::analytics::tick(&st.dir, gm, ch);
        crate::pings::tick(&st.sync.capable);
        crate::census::tick(&st.dir, ch);
        crate::weapons::tick(&st.dir, ch);
        crate::hitreg::tick(&st.dir);
        crate::netrate::tick(&st.dir, gm, ch);
        crate::sampler::tick(&st.dir, ch);
        crate::live_settings::tick(&st.dir, gm, ch);
        crate::spawns::tick(&st.dir, ch);
    }

    fn step_install(st: &mut State, now: Instant) {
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
}
