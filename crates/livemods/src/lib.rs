//! Live mod installation, hot-reloadable server features, and game-thread tick orchestrator for Linux ARK.
pub mod atlas;
pub mod census;
pub mod hitreg;
pub mod item_remap;
pub mod live_settings;
pub mod map_beds;
pub mod map_inspect;
pub mod map_social;
pub mod map_sync;
pub mod mod_disable;
pub mod netrate;
pub mod payload_ver;
pub mod pings;
pub mod plan;
pub mod sdk_dump;
pub mod skin_wardrobe;
pub mod spawns;
pub mod sync;
pub mod telemetry;
pub mod wild_levels;
#[cfg(target_os = "linux")]
mod analytics;
#[cfg(target_os = "linux")]
mod players;
#[cfg(target_os = "linux")]
mod probe;
#[cfg(target_os = "linux")]
mod rpc;
#[cfg(target_os = "linux")]
mod sampler;
#[cfg(target_os = "linux")]
mod weapons;

/// Hooks whose classes load late retry every this many 100 ms passes (~8.5 s), 8 times.
#[cfg(target_os = "linux")]
pub(crate) const RETRY_PASSES: u32 = 85;

#[cfg(target_os = "linux")]
mod tick {
    use crate::plan;
    use crate::players::{self, Player};
    use crate::sync::{self, Out, Sync};
    use ark_contracts::gate;
    use ark_contracts::kv::{atomic_write_logged, file_mtime, json_clean};
    use ark_contracts::paths::{
        DEFAULT_MODS_REL_DIR, LIVE_MOD_RELOAD_REQ, LIVE_MOD_RELOAD_RES, LIVE_MODS_JSON, LIVE_MODS_TXT,
        LIVE_RECONNECT_DONE, LIVE_RECONNECT_TXT, is_testmap_env,
    };
    use ark_server_abi::watch::{Changed, DirWatch};
    use ark_server_abi::world::{active_mod_ids, mount_mods, update_published_session};
    use std::cell::RefCell;
    use std::ffi::{CStr, c_char};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const PASS: Duration = Duration::from_millis(100);

    struct State {
        dir: PathBuf,
        gm: usize,
        watch: DirWatch,
        last_pass: Option<Instant>,
        mtime: (u64, u32),
        sync: Sync<Player>,
        on: Vec<Player>,
        last: String,
        freeze_ms: Option<f64>,
        gate_refusal: Option<String>,
        disabled_mods: Vec<(u64, String)>,
        disable_error: Option<String>,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// Entry point called by `arkfix` on every `AShooterGameMode::Tick` (game thread).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_tick_v2(dir: *const c_char, game_mode: usize) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.is_none() {
                let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
                let dir = PathBuf::from(d);
                *s = Some(State {
                    watch: DirWatch::new(&dir),
                    dir,
                    gm: game_mode,
                    last_pass: None,
                    mtime: (0, 0),
                    sync: Sync::default(),
                    on: vec![],
                    last: String::new(),
                    freeze_ms: None,
                    gate_refusal: None,
                    disabled_mods: vec![],
                    disable_error: None,
                });
            }
            let st = s.as_mut().unwrap();
            st.gm = game_mode;
            tick(st, game_mode);
        });
    }

    /// Entry point called by `arkfix` before hot-swapping out `liblivemods.so` (game thread).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn livemods_deactivate_v1() {
        crate::wild_levels::deactivate();
        crate::telemetry::deactivate();
    }

    /// Entry point called by `arkfix` for `ServerGlobalCommand` / `ServerCheat` (game thread).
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
                if let Some(st) = s.borrow().as_ref()
                    && let Some(&p) = st.on.iter().find(|p| p.pc == pc)
                {
                    crate::pings::client_command(p, &text);
                }
            });
            return true;
        }
        if crate::map_sync::is_map_command(&text) {
            let ctx = STATE.with(|s| {
                let b = s.borrow();
                let st = b.as_ref()?;
                let p = *st.on.iter().find(|p| p.pc == pc)?;
                Some((st.dir.clone(), p, st.sync.capable.clone()))
            });
            if let Some((dir, p, capable)) = ctx {
                crate::map_sync::client_command(&dir, p, &capable, &text);
            }
            return true;
        }
        if crate::map_social::is_social_command(&text) {
            let ctx = STATE.with(|s| {
                let b = s.borrow();
                let st = b.as_ref()?;
                let p = *st.on.iter().find(|p| p.pc == pc)?;
                Some((st.dir.clone(), st.gm, p, st.on.clone()))
            });
            if let Some((dir, gm, p, on)) = ctx {
                crate::map_social::client_command(&dir, gm, p, &on, &text);
            }
            return true;
        }
        if crate::map_beds::is_bed_command(&text) {
            let ctx = STATE.with(|s| {
                let b = s.borrow();
                let st = b.as_ref()?;
                let p = *st.on.iter().find(|p| p.pc == pc)?;
                Some((st.dir.clone(), st.gm, p))
            });
            if let Some((dir, gm, p)) = ctx {
                crate::map_beds::client_command(&dir, gm, p, &text);
            }
            return true;
        }
        if crate::map_inspect::is_inspect_command(&text) {
            let ctx = STATE.with(|s| {
                let b = s.borrow();
                let st = b.as_ref()?;
                let p = *st.on.iter().find(|p| p.pc == pc)?;
                Some((st.dir.clone(), st.gm, p, st.on.clone()))
            });
            if let Some((dir, gm, p, on)) = ctx {
                crate::map_inspect::client_command(&dir, gm, p, &on, &text);
            }
            return true;
        }
        if let Some(ack) = crate::mod_disable::parse_mod_disabled_reply(&text) {
            STATE.with(|s| {
                let who = s
                    .borrow()
                    .as_ref()
                    .and_then(|st| st.on.iter().find(|p| p.pc == pc).map(|&p| players::name(p)))
                    .unwrap_or_else(|| format!("{pc:#x}"));
                eprintln!(
                    "livemods: {who} disabled mod {} ({} widgets detached in {:.2} ms)",
                    ack.mod_id, ack.widgets_removed, ack.ms
                );
            });
            return true;
        }
        if crate::item_remap::parse_convert_stacks_command(&text) {
            let allowed = STATE.with(|s| {
                let b = s.borrow();
                let Some(st) = b.as_ref() else { return false };
                pc == 0
                    || st
                        .on
                        .iter()
                        .find(|p| p.pc == pc)
                        .is_some_and(|&p| players::is_admin(p) == Some(true))
            });
            if allowed {
                let _ = crate::item_remap::convert_world_items("command");
            } else {
                eprintln!("livemods: ignored convert_stacks from non-admin {pc:#x}");
            }
            return true;
        }
        if crate::skin_wardrobe::parse_wardrobe_command(&text).is_some() {
            let ctx = STATE.with(|s| {
                let b = s.borrow();
                let st = b.as_ref()?;
                let p = *st.on.iter().find(|p| p.pc == pc)?;
                Some((st.gm, p))
            });
            if let Some((gm, p)) = ctx {
                crate::skin_wardrobe::client_command(gm, p, &text);
            }
            return true;
        }
        if let Some(mod_id) = crate::mod_disable::parse_disable_command(&text) {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                let Some(st) = s.as_mut() else { return };
                let allowed = pc == 0
                    || st
                        .on
                        .iter()
                        .find(|p| p.pc == pc)
                        .is_some_and(|&p| players::is_admin(p) == Some(true));
                if !allowed {
                    eprintln!("livemods: ignored disable_mod {mod_id} from non-admin {pc:#x}");
                    return;
                }
                let gm = st.gm;
                disable_mod_ids(st, gm, &[mod_id], true);
            });
            return true;
        }
        let Some(r) = sync::parse_reply(&text) else { return true };
        let is_hello = matches!(r, sync::Reply::Hello(_));
        let hello_sync = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(st) = s.as_mut() else { return None };
            let Some(&p) = st.on.iter().find(|p| p.pc == pc) else {
                eprintln!("livemods: {pc:#x} isn't a connected player's controller ({:?})", st.on);
                return None;
            };
            eprintln!("livemods: {} says {}", players::name(p), &text[8..]);
            let out = st.sync.reply(p, r);
            send(&out);
            let disabled_cmds: Vec<String> = if is_hello {
                st.disabled_mods.iter().map(|(_, cmd)| cmd.clone()).collect()
            } else {
                Vec::new()
            };
            receipt(st);
            is_hello.then(|| (st.dir.clone(), st.gm, p, st.on.clone(), disabled_cmds))
        });
        if let Some((dir, gm, p, on, disabled_cmds)) = hello_sync {
            crate::map_sync::sync_player(&dir, p);
            crate::map_social::sync_player(&dir, gm, p, &on);
            crate::map_beds::sync_player(gm, p);
            for cmd in disabled_cmds {
                let _ = players::send(p, &cmd);
            }
        }
        true
    }

    fn send(out: &[Out<Player>]) {
        for o in out {
            if let Out::Send(p, text) = o
                && !players::send(*p, text)
            {
                eprintln!("livemods: couldn't send '{text}' to {}", players::name(*p));
            }
        }
    }

    fn installed(id: u64) -> bool {
        Path::new(DEFAULT_MODS_REL_DIR).join(format!("{id}.mod")).exists()
    }

    fn tick(st: &mut State, gm: usize) {
        crate::sampler::end_frame();
        crate::hitreg::settle_if_waiting();
        crate::probe::step(&st.dir);
        crate::spawns::kill_test_step(&st.dir);
        let now = Instant::now();
        crate::telemetry::on_tick(now);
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
        players::sync_allowed_admins(gm, &on);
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
        if ch.has(LIVE_MODS_TXT) {
            check_list(st, gm, now);
        }
        if ch.has(crate::mod_disable::DISABLE_MODS_TXT) {
            check_disable_file(st, gm);
        }
        if ch.has(LIVE_MOD_RELOAD_REQ) {
            check_reload_req(st);
        }
        if ch.has(LIVE_RECONNECT_TXT) {
            check_reconnect(st);
        }
        crate::analytics::tick(&st.dir, gm, ch);
        crate::pings::tick(&st.sync.capable);
        crate::map_sync::tick(&st.dir, &st.sync.capable);
        crate::map_social::tick(&st.dir, gm, &st.on, &st.sync.capable, ch);
        crate::map_beds::tick(&st.dir, gm, &st.sync.capable, ch);
        crate::atlas::tick(&st.dir, ch);
        crate::census::tick(&st.dir, ch);
        crate::probe::tick(&st.dir, ch);
        crate::weapons::tick(&st.dir, ch);
        crate::hitreg::tick(&st.dir);
        crate::netrate::tick(&st.dir, gm, ch);
        crate::sampler::tick(&st.dir, ch);
        crate::live_settings::tick(&st.dir, gm, ch);
        crate::skin_wardrobe::tick(&st.dir, gm);
        crate::item_remap::tick(now);
        crate::wild_levels::tick(&st.dir, ch);
        crate::sdk_dump::tick(&st.dir, ch);
        crate::spawns::tick(&st.dir, ch);
        crate::telemetry::tick(&st.dir, gm, st.on.len() as u32, st.sync.capable.len() as u32, now, ch);
    }

    fn step_install(st: &mut State, now: Instant) {
        let ready = st.sync.pending.as_ref().is_some_and(|p| p.new.iter().all(|&id| installed(id)));
        for o in st.sync.step(ready, now) {
            match o {
                Out::Send(..) => send(&[o]),
                Out::Mount(wanted) => {
                    let active = active_mod_ids();
                    let added: Vec<u64> = wanted.iter().copied().filter(|id| !active.contains(id)).collect();
                    let mut refused: Option<String> = None;
                    for id in &added {
                        if let Err(why) = gate::verify_mod_mount(&st.dir, *id) {
                            eprintln!("livemods: GATE REFUSED mount of mod {id}: {why}");
                            refused = Some(why);
                            break;
                        }
                    }
                    if let Some(why) = refused {
                        st.gate_refusal = Some(why);
                    } else {
                        st.gate_refusal = None;
                        match mount_mods(&wanted, false) {
                            Ok(ms) => {
                                eprintln!("livemods: mounted [{}] in {:.0} ms", sync::ids(&wanted), ms);
                                st.freeze_ms = Some(ms);
                                if let Err(why) = update_published_session(st.gm) {
                                    eprintln!("livemods: post-mount UpdatePublishedSession skipped ({why})");
                                }
                                let _ = crate::payload_ver::force_refresh();
                                let _ = crate::item_remap::convert_world_items("post_mount");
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

    fn check_reconnect(st: &mut State) {
        let req = st.dir.join(LIVE_RECONNECT_TXT);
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
        atomic_write_logged("livemods", &st.dir.join(LIVE_RECONNECT_DONE), &format!("{sent}\n"));
    }

    fn check_reload_req(st: &mut State) {
        if !is_testmap_env() {
            return;
        }
        let req = st.dir.join(LIVE_MOD_RELOAD_REQ);
        let Ok(raw) = std::fs::read_to_string(&req) else { return };
        let _ = std::fs::remove_file(&req);
        let id = raw.trim().to_string();
        if id.is_empty() {
            return;
        }
        let wanted = std::fs::read_to_string(st.dir.join(LIVE_MODS_TXT))
            .map(|t| plan::parse(&t))
            .unwrap_or_default();
        if wanted.is_empty() {
            return;
        }
        match mount_mods(&wanted, true) {
            Ok(ms) => {
                eprintln!("livemods: reloaded [{}] (req {id}) in {:.0} ms", sync::ids(&wanted), ms);
                st.freeze_ms = Some(ms);
                let _ = crate::item_remap::convert_world_items("post_mount");
                let body = format!("{{\"id\":\"{}\",\"ok\":true,\"ms\":{:.1}}}\n", json_clean(&id), ms);
                atomic_write_logged("livemods", &st.dir.join(LIVE_MOD_RELOAD_RES), &body);
            }
            Err(e) => {
                eprintln!("livemods: reload failed (req {id}): {e}");
                let body = format!("{{\"id\":\"{}\",\"ok\":false,\"error\":\"{}\"}}\n", json_clean(&id), json_clean(&e));
                atomic_write_logged("livemods", &st.dir.join(LIVE_MOD_RELOAD_RES), &body);
            }
        }
        st.last.clear();
        receipt(st);
    }

    fn disable_mod_ids(st: &mut State, gm: usize, ids: &[u64], sync_live_mods_file: bool) {
        let mut active = active_mod_ids();
        let mods_dir = Path::new(DEFAULT_MODS_REL_DIR);
        let mut total_ms = 0.0f64;
        let mut any_disabled = false;
        st.disable_error = None;

        for &mod_id in ids {
            if !active.contains(&mod_id) {
                eprintln!("livemods: disable_mod {mod_id}: not currently active");
                continue;
            }
            let remaining: Vec<u64> = active.iter().copied().filter(|&x| x != mod_id).collect();
            match crate::mod_disable::disable_mod_live(
                gm,
                mod_id,
                mods_dir,
                &remaining,
                &st.sync.capable,
                &st.on,
            ) {
                Ok((report, wire_cmd)) => {
                    total_ms += report.elapsed_ms;
                    any_disabled = true;
                    active = remaining;
                    st.disabled_mods.retain(|(id, _)| *id != mod_id);
                    st.disabled_mods.push((mod_id, wire_cmd));
                }
                Err(why) => {
                    eprintln!("livemods: live disable of mod {mod_id} failed: {why}");
                    st.disable_error = Some(why);
                    break;
                }
            }
        }

        if any_disabled {
            st.freeze_ms = Some(total_ms);
            if sync_live_mods_file {
                let path = st.dir.join(LIVE_MODS_TXT);
                let mut body = active.iter().map(u64::to_string).collect::<Vec<_>>().join("\n");
                if !body.is_empty() {
                    body.push('\n');
                }
                atomic_write_logged("livemods", &path, &body);
                if let Some(mt) = file_mtime(&path) {
                    st.mtime = mt;
                }
            }
        }
        st.last.clear();
        receipt(st);
    }

    fn check_disable_file(st: &mut State, gm: usize) {
        let req = st.dir.join(crate::mod_disable::DISABLE_MODS_TXT);
        let Ok(raw) = std::fs::read_to_string(&req) else { return };
        let _ = std::fs::remove_file(&req);
        let ids = plan::parse(&raw);
        if ids.is_empty() {
            return;
        }
        disable_mod_ids(st, gm, &ids, true);
    }

    fn check_list(st: &mut State, gm: usize, now: Instant) {
        let path = st.dir.join(LIVE_MODS_TXT);
        let Some(mtime) = file_mtime(&path) else { return };
        if st.mtime == mtime {
            return;
        }
        st.mtime = mtime;
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let wanted = plan::parse(&text);
        let mut action = plan::plan(&active_mod_ids(), &wanted);
        if let plan::Plan::Disable(removed) = action {
            st.sync.pending = None;
            st.gate_refusal = None;
            eprintln!("livemods: live-disabling [{}] (0 s disconnect)", sync::ids(&removed));
            disable_mod_ids(st, gm, &removed, false);
            // If `wanted` also added new mods in the same write, proceed to Add cleanly.
            action = plan::plan(&active_mod_ids(), &wanted);
        }
        match action {
            plan::Plan::Add(new) => {
                if st.sync.pending.as_ref().is_some_and(|p| p.wanted == wanted) {
                    return;
                }
                for &id in &new {
                    if installed(id)
                        && let Err(why) = gate::verify_mod_mount(&st.dir, id)
                    {
                        eprintln!("livemods: GATE REFUSED mod {id}: {why}");
                        st.gate_refusal = Some(why);
                        st.last.clear();
                        receipt(st);
                        return;
                    }
                }
                for &id in &new {
                    st.disabled_mods.retain(|(d, _)| *d != id);
                }
                st.disable_error = None;
                st.gate_refusal = None;
                eprintln!("livemods: adding [{}]; {} players with the DLL start downloading", sync::ids(&new), st.sync.capable.len());
                st.freeze_ms = None;
                let out = st.sync.want(wanted, new, now);
                send(&out);
            }
            plan::Plan::Disable(_) => {}
            plan::Plan::NeedsRestart(why) => eprintln!("livemods: needs a restart: {why}"),
            plan::Plan::Nothing => {}
        }
        st.last.clear();
        receipt(st);
    }

    fn receipt(st: &mut State) {
        let q = |v: &[u64]| v.iter().map(|id| format!("\"{id}\"")).collect::<Vec<_>>().join(",");
        let active = active_mod_ids();
        let wanted = std::fs::read_to_string(st.dir.join(LIVE_MODS_TXT))
            .map(|t| plan::parse(&t))
            .unwrap_or_default();
        let (phase, restart): (&str, Option<String>) = if let Some(ref why) = st.gate_refusal {
            ("gate_refused", Some(json_clean(why)))
        } else {
            match (&st.sync.pending, plan::plan(&active, &wanted)) {
                (Some(p), _) if p.mount_sent.is_some() => ("mounting", None),
                (Some(p), _) if !p.new.iter().all(|&id| installed(id)) => ("server downloading", None),
                (Some(_), _) => ("players downloading", None),
                (None, plan::Plan::NeedsRestart(why)) => ("needs restart", Some(json_clean(&why))),
                (None, plan::Plan::Disable(_)) => ("failed", st.disable_error.as_deref().map(json_clean)),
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
            let pv_field = match st.sync.payload_versions.get(p).copied() {
                Some(v) => format!(",\"payload_version\":{v}"),
                None => String::new(),
            };
            format!(
                "{{\"name\":\"{}\",\"status\":\"{}\"{pv_field}}}",
                json_clean(&players::name(*p)),
                json_clean(&status)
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
        atomic_write_logged("livemods", &st.dir.join(LIVE_MODS_JSON), &body);
    }
}
