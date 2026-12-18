//! World/menu observer, player controller helpers, watchdog thread, and serve-mode status/RPC writers.
use super::*;

pub(super) fn poll_diag_context(e: &Engine) {
    if e.exe != Exe::Client {
        return;
    }
    let now = crate::diag::elapsed_ms();
    let prev = LAST_CTX_POLL_MS.load(Relaxed);
    if now.saturating_sub(prev) < 500 || LAST_CTX_POLL_MS.compare_exchange(prev, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let pc = any_controller(e);
    let has_controller = pc.is_some();
    if let Ok(mut guard) = LAST_CTX_SHOWN.try_lock() {
        let cur = observe(e, guard.as_ref());
        let spawn_ui = !cur.pawn
            && !cur.loading
            && !cur.map.is_empty()
            && !crate::join::is_menu_map(&cur.map)
            && spawn_ui_open(e, pc);
        if guard.as_ref() != Some(&cur) {
            let mode = match cur.mode {
                Some(0) => "menu_or_sp",
                Some(1) => "server",
                Some(2) => "host",
                Some(3) => "joined",
                _ => "boot",
            };
            crate::diag::update_context(&cur.map, mode, cur.loading, cur.pawn);
            crate::join::on_game_context(&cur.map, cur.loading, cur.pawn, cur.mode, has_controller, spawn_ui);
            crate::loadfix::stream_file::on_game_context(&cur.map, cur.loading, cur.pawn);
        }
        crate::join::on_game_poll(&cur.map, cur.loading, cur.pawn, cur.mode, has_controller, spawn_ui);
        *guard = Some(cur);
    }
    if let (Some(f), Some(pc)) = (fields(), pc) {
        let pos = place(f, pc);
        crate::timeline::set_place(pos, player_name(f, pc).as_deref());
        let active_map = LAST_CTX_SHOWN
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.map.clone()))
            .unwrap_or_default();
        crate::loadfix::stream_file::tick_spatial_prefetch(pos, &active_map);
    }
}

fn spawn_ui_open(e: &Engine, pc: Option<*mut c_void>) -> bool {
    let (Some(get_vc), Some(get_ui), Some(cls_fn)) = (e.get_viewport_client, e.get_ui_scene, e.ui_spawn_class) else {
        return false;
    };
    let Some(world) = game_toolkit::ptr::GamePtr::<*mut c_void>::new(e.world)
        .and_then(|p| p.read_at::<*mut c_void>(0))
        .filter(|w| !w.is_null())
    else {
        return false;
    };
    unsafe {
        let vc = get_vc(world);
        let cls = cls_fn();
        if vc.is_null() || cls.is_null() {
            return false;
        }
        let mut ui = get_ui(vc, cls, std::ptr::null_mut());
        if ui.is_null() {
            if let Some(p) = pc {
                ui = get_ui(vc, cls, p);
            }
        }
        !ui.is_null()
    }
}

/// Where the local player's body is in the world (its root component's transform).
pub(super) fn place(f: &Fields, pc: *mut c_void) -> Option<[f32; 3]> {
    let ctw = f.component_to_world?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let root = unsafe { *(pawn.add(f.root_component) as *const *const u8) };
    if root.is_null() {
        return None;
    }
    // FTransform: Rotation, then Translation (each 16 bytes, vectorised).
    Some(unsafe { *(root.add(ctw + 16) as *const [f32; 3]) })
}

pub(super) fn player_name(f: &Fields, pc: *mut c_void) -> Option<String> {
    let off = f.player_name?;
    let ps = unsafe { *((pc as *const u8).add(f.player_state) as *const *const u8) };
    if ps.is_null() {
        return None;
    }
    Some(read_fstring(unsafe { &*(ps.add(off) as *const FString) }))
}


/// The local player's controller in a joined or hosted game, never the main menu's.
pub(super) fn controller(e: &Engine) -> Option<*mut c_void> {
    let pc = any_controller(e)?;
    let mode = e.net_mode.map(|f| unsafe { f(pc) });
    in_game(hosting(), mode).then_some(pc)
}

/// Whether a controller in a world of net mode `mode` is the game's player. A client joining
/// a server first stands in the main menu's world with a controller of its own; a listen host
/// keeps `?listen` on its command line after it leaves for the main menu, whose controller
/// (standalone, no ShooterPlayerController RPCs) once took a hot-swapped payload's `hello`
/// and crashed ARK (Stage 86). Without `GetNetMode` every controller counts, as before.
fn in_game(hosting: bool, mode: Option<i32>) -> bool {
    let Some(mode) = mode else { return true };
    // A joined server world is `NM_CLIENT` even when the process launched as
    // `<map>?listen` (the rig client boots a local world, then joins): the
    // command line says "hosting" but the live world is a client world, and
    // its controller IS the game player (agent move/look dead otherwise).
    mode == NM_CLIENT || (hosting && mode == NM_LISTEN_SERVER)
}

/// The open Join ARK list (null while it isn't open); None without its symbols.
pub(super) fn list_sessions_ui(e: &Engine) -> Option<*mut c_void> {
    let (get_vc, get_ui, cls_fn) = (e.get_viewport_client?, e.get_ui_scene?, e.ui_list_sessions_class?);
    unsafe {
        let world = *(e.world as *const *mut c_void);
        let vc = if world.is_null() { std::ptr::null_mut() } else { get_vc(world) };
        let cls = cls_fn();
        if vc.is_null() || cls.is_null() {
            return Some(std::ptr::null_mut());
        }
        let mut u = get_ui(vc, cls, std::ptr::null_mut());
        if u.is_null() {
            if let Some(apc) = any_controller(e) {
                u = get_ui(vc, cls, apc);
            }
        }
        Some(u)
    }
}

/// The local player's controller in whatever world is loaded, the main menu's included.
pub(super) fn any_controller(e: &Engine) -> Option<*mut c_void> {
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return None;
    }
    let pc = unsafe { (e.get_pc)(world, 0) };
    (!pc.is_null()).then_some(pc)
}

pub(super) fn close_lingering_spawn_ui(e: &Engine, pc: *mut c_void) {
    // Calling ServerRequestRespawnAtPoint directly bypasses UUI_Spawn's button handler,
    // leaving UUI_Spawn and its 3D PreviewCharacter USceneCaptureComponent2D open in the
    // background (~5.9% GT + ~26% active RT). Close it cleanly once the player has a body.
    if let (Some(get_vc), Some(get_ui), Some(cls_fn), Some(rem)) =
        (e.get_viewport_client, e.get_ui_scene, e.ui_spawn_class, e.ui_spawn_remove)
    {
        unsafe {
            let world = *(e.world as *const *mut c_void);
            let vc = get_vc(world);
            let cls = cls_fn();
            if !vc.is_null() && !cls.is_null() {
                let mut ui = get_ui(vc, cls, std::ptr::null_mut());
                if ui.is_null() && !pc.is_null() {
                    ui = get_ui(vc, cls, pc);
                }
                if !ui.is_null() {
                    rem(ui);
                    say("closed lingering UUI_Spawn");
                }
            }
        }
    }
}

pub(super) fn pawn(pc: *mut c_void) -> bool {
    fields().is_some_and(|f| !unsafe { *((pc as *const u8).add(f.pawn) as *const *const c_void) }.is_null())
}

pub(super) fn virtual_fn(object: *mut c_void, slot: usize) -> usize {
    unsafe { *(*(object as *const *const usize)).add(slot) }
}

pub(super) fn console(e: &Engine, pc: *mut c_void, cmd: &str) -> String {
    // `ConsoleCommand(const FString&, bool)`: by reference, so a borrowed buffer is fine.
    let wide = crate::ue::wide(cmd);
    let arg = FString::borrowed(&wide);
    let mut ret = FString::empty();
    let f: ConsoleCommand = unsafe { std::mem::transmute(virtual_fn(pc, slot::APlayerController_ConsoleCommand)) };
    unsafe { f(pc, &mut ret, &arg, true) };
    if ret.data.is_null() {
        return String::new();
    }
    let n = (ret.num - 1).max(0) as usize;
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ret.data, n) });
    unsafe { (e.free)(ret.data as *mut c_void) };
    out
}

/// Whether this client hosts the game (`<map>?listen`) rather than joining a server.
pub(super) fn hosting() -> bool {
    crate::command_line().to_ascii_lowercase().contains("?listen") // not-a-symbol: URL option
}

/// A fresh save has no player data, and without it `PlayerCanRestart` refuses every
/// spawn: confirm character creation first, as the creation screen does. A client that
/// joined a server never sees the server's player data, so it confirms once per
/// connection (`done`). Returns whether it confirmed.
pub(super) fn create_player_if_missing(e: &Engine, pc: *mut c_void, done: bool) -> bool {
    let (Some(f), Some(create), Some(malloc)) = (fields(), e.create_player, e.malloc) else { return false };
    let ps = unsafe { *((pc as *const u8).add(f.player_state) as *const *mut u8) };
    if ps.is_null() || !has_function(e, ps as *const c_void, e.create_player_name) || !unsafe { *(ps.add(f.my_player_data) as *const *const c_void) }.is_null() || (done && !hosting()) {
        return false;
    }
    static NAME_AT: OnceLock<Option<usize>> = OnceLock::new();
    let Some(at) = *NAME_AT.get_or_init(|| {
        if crate::exe() != Some(crate::Exe::Server) {
            return Some(crate::game::field::FPrimalPlayerCharacterConfigStructReplicated_PlayerCharacterName);
        }
        crate::symbols::field_offsets(&crate::pdb_path()?, &[("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName")]).ok()?.first().copied()
    }) else {
        say("PlayerCharacterName not in the PDB");
        return false;
    };
    let name: Vec<u16> = "Bench\0".encode_utf16().collect();
    let data = unsafe { malloc(name.len() * 2, 0) } as *mut u16;
    if data.is_null() {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), data, name.len()) };
    let mut cfg = CharacterConfig { bytes: [0; 512] };
    // FString: data, num, max.
    cfg.bytes[at..at + 8].copy_from_slice(&(data as usize).to_le_bytes());
    cfg.bytes[at + 8..at + 12].copy_from_slice(&(name.len() as i32).to_le_bytes());
    cfg.bytes[at + 12..at + 16].copy_from_slice(&(name.len() as i32).to_le_bytes());
    say("no player data; confirming character creation as \"Bench\"");
    unsafe { create(ps as *mut c_void, &mut cfg) };
    true
}

/// Whether `obj`'s class has the RPC whose FName global is at `name`, so its stub
/// won't hand `ProcessEvent` a null function.
pub(super) fn has_function(e: &Engine, obj: *const c_void, name: Option<usize>) -> bool {
    let (Some(find), Some(name)) = (e.find_function, name) else { return false };
    !unsafe { find(obj, *(name as *const u64)) }.is_null()
}

/// A bench line: to `ark-render.log`, and as a `bench` event to the diag stream the
/// runner (tools/bench/run.ts) follows live.
pub(super) fn say(msg: &str) {
    crate::log(&format!("bench: {msg}"));
    crate::diag::event("bench", msg, "");
}

/// When the engine last ticked (ms on the diag clock), for the watch thread and join publisher.
pub(super) static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
/// The main thread, sampled by `watch` until the engine's first tick.
pub(super) static STARTUP_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Latest symbolized stack frames from startup / busy sampling (read by `join::publisher`).
static LATEST_STUCK_FRAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn last_tick_ms() -> u64 {
    LAST_TICK_MS.load(Relaxed)
}

pub(crate) fn latest_stuck_frames() -> Vec<String> {
    LATEST_STUCK_FRAMES.try_lock().ok().map(|g| g.clone()).unwrap_or_default()
}

fn top_frames_from(c: &Counts) -> Vec<String> {
    if c.samples == 0 {
        return Vec::new();
    }
    let mut own: Vec<(u32, u64)> = c.exclusive.iter().map(|(k, v)| (*k, *v)).collect();
    own.sort_by(|a, b| b.1.cmp(&a.1));
    own.into_iter()
        .take(6)
        .map(|(f, n)| format!("{} ({:.0}%)", function_name(f), n as f64 * 100.0 / c.samples as f64))
        .collect()
}

/// Every 5 s, from its own thread: an `alive` event while the game ticks, or a `busy`
/// event saying where the game thread is and how much the process has read from disk
/// while it doesn't (a load, a join handshake). The runner's only liveness signal: no
/// event at all for long means the game or this DLL is hung.
pub(super) fn watch() {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS, WaitForSingleObject};
    const WAIT_OBJECT_0: u32 = 0;
    let stop_ev = deactivate_event();
    if stop_ev.is_null() {
        return;
    }
    let mut last_alive = 0u64;
    // Before the first tick: the main thread's own samples since the last report.
    let mut startup: Option<(Sampler, Vec<Counts>)> = None;
    loop {
        if unsafe { WaitForSingleObject(stop_ev, 5000) } == WAIT_OBJECT_0 || crate::host::is_deactivated() {
            return;
        }
        let now = crate::diag::elapsed_ms();
        let started = LAST_TICK_MS.load(Relaxed) != 0;
        let quiet_ms = now.saturating_sub(LAST_TICK_MS.load(Relaxed));
        let mut io: IO_COUNTERS = unsafe { core::mem::zeroed() };
        unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut io) };
        let read_mb = io.ReadTransferCount / 1_048_576;
        let mut mem: PROCESS_MEMORY_COUNTERS = unsafe { core::mem::zeroed() };
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut mem, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) };
        let mem_mb = mem.PagefileUsage / 1_048_576;
        if !started {
            // The main thread, and the render thread once the engine has started it.
            let render = crate::symbols()
                .and_then(|s| s.rva("?GRenderThreadId@@3IA"))
                .map(|r| unsafe { *((crate::exe_base() + r as usize) as *const u32) })
                .unwrap_or(0);
            let ids: Vec<u32> = [STARTUP_THREAD.load(Relaxed), render].into_iter().filter(|&id| id != 0).collect();
            if !crate::has_switch("-arknosample") && startup.as_ref().is_none_or(|(_, then)| then.len() != ids.len()) {
                let base = crate::exe_base() as u64;
                let size = unsafe { crate::ue::pe_image_size(base as usize) } as u64;
                startup = Sampler::start(&ids, base, base + size, 10).map(|s| (s, vec![Counts::default(); ids.len()]));
            }
            let place = startup.as_mut().map(|(s, then)| {
                let now = s.counts();
                if let (Some(n0), Some(t0)) = (now.first(), then.first()) {
                    let frames = top_frames_from(&n0.since(t0));
                    if !frames.is_empty() {
                        if let Ok(mut g) = LATEST_STUCK_FRAMES.lock() {
                            *g = frames;
                        }
                    }
                }
                let shown: Vec<String> = now
                    .iter()
                    .zip(then.iter())
                    .map(|(n, t)| stuck_in(&n.since(t)))
                    .enumerate()
                    .filter(|(_, x)| !x.is_empty())
                    .map(|(i, x)| if i == 0 { x } else { format!("; render thread{}", x) })
                    .collect();
                *then = now;
                shown.concat()
            });
            crate::diag::event(
                "busy",
                &format!("starting up for {:.0} s, {mem_mb} MB committed{}", now as f64 / 1000.0, place.unwrap_or_default()),
                &format!("\"busy_s\":{},\"read_mb\":{read_mb},\"mem_mb\":{mem_mb}", now / 1000),
            );
            continue;
        }
        startup = None;
        if quiet_ms >= 5000 {
            let place = RUN.try_lock().ok().and_then(|g| {
                let r = g.as_ref()?;
                let (s, _) = r.sampler.as_ref()?;
                let (_, then) = r.baseline.as_ref()?;
                s.counts().first().map(|c| {
                    let diff = c.since(then);
                    let frames = top_frames_from(&diff);
                    if !frames.is_empty() {
                        if let Ok(mut fg) = LATEST_STUCK_FRAMES.lock() {
                            *fg = frames;
                        }
                    }
                    stuck_in(&diff)
                })
            });
            crate::diag::event(
                "busy",
                &format!("game thread busy for {:.0} s{}", quiet_ms as f64 / 1000.0, place.unwrap_or_default()),
                &format!("\"busy_s\":{},\"read_mb\":{read_mb},\"mem_mb\":{mem_mb}", quiet_ms / 1000),
            );
        } else if now - last_alive >= 10_000 {
            last_alive = now;
            let shows = RUN.try_lock().ok().and_then(|g| g.as_ref().and_then(|r| r.shown.as_ref().map(|s| s.to_string()))).unwrap_or_default();
            crate::diag::event("alive", &shows, &format!("\"read_mb\":{read_mb}"));
        }
    }
}

/// Seconds since the process started (its creation time, so DLL load and engine start
/// count too).
pub(super) fn since_launch() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut a, mut b, mut c, mut now) = (z, z, z, z, z);
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut a, &mut b, &mut c);
        GetSystemTimeAsFileTime(&mut now);
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(now).saturating_sub(v(created)) as f64 / 1e7
}

/// What the game shows now. The map name is only read when the world changes.
pub(super) fn observe(e: &Engine, before: Option<&Shown>) -> Shown {
    let world = unsafe { *(e.world as *const *mut c_void) } as usize;
    let pc = if e.exe == Exe::Client { any_controller(e) } else { None };
    let map = match (before, e.map_name) {
        (Some(b), _) if b.world == world && b.pc == pc.map_or(0, |p| p as usize) => b.map.clone(),
        (_, Some(f)) if world != 0 => {
            let mut ret = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
            unsafe { f(world as *mut c_void, &mut ret) };
            let name = read_fstring(&ret);
            if !ret.data.is_null() {
                unsafe { (e.free)(ret.data as *mut c_void) };
            }
            name
        }
        _ => String::new(),
    };
    Shown {
        world,
        pc: pc.map_or(0, |p| p as usize),
        map,
        mode: pc.and_then(|pc| e.net_mode.map(|f| unsafe { f(pc) })),
        loading: unsafe { *(e.async_loading as *const bool) },
        controller: pc.is_some(),
        pawn: pc.is_some_and(pawn),
    }
}

/// Clears any in-progress sub-step state and releases held combat inputs so the shared
/// warm client returns cleanly to `Step::Serve` after a failure or cancel.
pub(super) fn reset_active_serve_step(e: &Engine, r: &mut Run) {
    if let (Exe::Client, Some(pc), Some(stop)) = (e.exe, controller(e), e.stop_fire) {
        unsafe { stop(pc) };
    }
    r.recording = None;
    r.pending = None;
    r.attack = None;
    r.shoot_reload = None;
    r.fight = None;
    r.join_sent = None;
    r.join_retry_after = None;
    r.waiting_logged = false;
}

/// Aborts the active `warm-exec` request, writes its failure/cancel result, drops remaining
/// spliced request steps, and parks the shared warm client back on `Step::Serve` without exiting.
pub(super) fn return_to_serve(e: &Engine, r: &mut Run, why: &str) -> bool {
    let Some(serve_idx) = r.steps.iter().position(|s| matches!(s, Step::Serve)) else {
        return false;
    };
    let Some((id, started, ticks0)) = r.serve_req.take() else {
        return false;
    };
    write_serve_result(r, &id, false, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), Some(why));
    reset_active_serve_step(e, r);
    if r.next < serve_idx {
        r.steps.drain(r.next..serve_idx);
    } else {
        r.next = serve_idx;
    }
    r.since = Instant::now();
    r.progress = (Instant::now(), r.ticks);
    write_serve_status(e, r);
    r.serve_status_at = Some(Instant::now());
    true
}

/// Ends the run: the reason goes to the log and the results (run.ts prints it and
/// fails), and the game closes — except in warm `serve` mode, where only the active
/// request fails so the shared warm client stays alive for the next request.
pub(super) fn fail(e: &Engine, r: &mut Run, why: &str) {
    use std::io::Write;
    let safe = redact_secrets(why);
    crate::log(&format!("bench: FAILED: {safe}"));
    crate::diag::event("failed", &safe, "");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = writeln!(f, "failed {safe}");
    }
    if return_to_serve(e, r, &safe) {
        return;
    }
    if let Some((id, started, ticks0)) = r.serve_req.take() {
        write_serve_result(r, &id, false, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), Some(&safe));
    }
    r.next = r.steps.len();
    // Leave a joined server first, as `quit` does, or the next run's join is refused
    // until the server times this one out.
    if let (Exe::Client, Some(pc)) = (e.exe, controller(e)) {
        let _ = console(e, pc, "disconnect");
    }
    unsafe { (e.exit)(false) };
}

/// Logs a freeze of the game thread (no engine tick for 2 s or more: a blocking load,
/// a join handshake, a hitch) with where it spent that time. Outside recordings only,
/// where copying the samples once a second costs nothing that is measured.
pub(super) fn frozen_check(r: &mut Run) {
    let now = Instant::now();
    let gap = r.tick_at.map(|t| now - t);
    r.tick_at = Some(now);
    let Some((s, _)) = &r.sampler else { return };
    if let Some(gap) = gap.filter(|g| g.as_secs_f64() >= 2.0) {
        let t = since_launch();
        let place = match (&r.baseline, &r.recording) {
            (Some((_, then)), None) => s.counts().first().map(|c| stuck_in(&c.since(then))).unwrap_or_default(),
            _ => String::new(),
        };
        say(&format!("the game froze for {:.1} s (until {t:.1} s after launch){place}", gap.as_secs_f64()));
    }
    if r.recording.is_none() && r.baseline.as_ref().is_none_or(|(at, _)| at.elapsed().as_secs() >= 1) {
        r.baseline = s.counts().into_iter().next().map(|c| (now, c));
    } else if r.recording.is_some() {
        r.baseline = None;
    }
}

/// Where a stretch of game-thread samples went: the path the time took from the root
/// while one callee held most of it, then the functions that held the most samples
/// themselves.
pub(super) fn stuck_in(c: &Counts) -> String {
    if c.samples == 0 {
        return String::new();
    }
    let called: std::collections::HashSet<u32> = c.calls.keys().map(|k| k.1).collect();
    let Some((mut f, _)) = c.inclusive.iter().filter(|(f, _)| !called.contains(f)).max_by_key(|(_, n)| **n).map(|(f, n)| (*f, *n)) else {
        return String::new();
    };
    let mut path = vec![f];
    while let Some((&(_, next), &n)) = c.calls.iter().filter(|((a, b), _)| *a == f && !path.contains(b)).max_by_key(|(_, n)| **n) {
        if n * 2 < c.samples {
            break;
        }
        path.push(next);
        f = next;
    }
    let shown: Vec<String> = path.iter().rev().take(4).rev().map(|f| function_name(*f)).collect();
    let mut own: Vec<(u32, u64)> = c.exclusive.iter().map(|(k, v)| (*k, *v)).collect();
    own.sort_by(|a, b| b.1.cmp(&a.1));
    let own: Vec<String> = own.iter().take(3).map(|(f, n)| format!("{} {:.0}%", function_name(*f), *n as f64 * 100.0 / c.samples as f64)).collect();
    format!(", in {}; busiest: {}", shown.join(" > "), own.join(", "))
}

/// A step that only passes time; it can't stall.
/// `WaitEvent` is intentionally NOT here: if the game sits idle without the event ever
/// arriving, the stall guard fails the run instead of holding the test slot forever.
pub(super) fn timed(s: &Step) -> bool {
    matches!(s, Step::Wait(_) | Step::Begin(_) | Step::End | Step::Serve | Step::Quit)
}

pub(super) fn write_serve_status(e: &Engine, r: &Run) {
    let shown = r.shown.as_ref();
    let map = shown.map_or("", |s| s.map.as_str()).replace('\\', "\\\\").replace('"', "'");
    let mode = shown.and_then(|s| s.mode).unwrap_or(-1);
    let connected = mode == NM_CLIENT;
    let in_body = shown.is_some_and(|s| s.pawn);
    let loading = shown.is_some_and(|s| s.loading);
    let pos = fields()
        .and_then(|f| controller(e).and_then(|pc| place(f, pc)))
        .map(|[x, y, z]| format!("[{x:.1},{y:.1},{z:.1}]"))
        .unwrap_or_else(|| "null".into());
    let unix_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let busy_fields = if let Some((ref id, started, _)) = r.serve_req {
        let clean_id = id.replace('\\', "\\\\").replace('"', "'");
        let serve_idx = r.steps[r.next..].iter().position(|s| matches!(s, Step::Serve)).map_or(r.steps.len(), |i| r.next + i);
        let steps_left = serve_idx.saturating_sub(r.next);
        let step_label = r.steps.get(r.next).map_or("done", Step::short_label);
        let cur_elapsed = r.fight.as_ref().map_or_else(|| r.since.elapsed().as_secs_f64(), |f| f.started.elapsed().as_secs_f64());
        let rem_s = bench_script::remaining_est_secs(&r.steps, r.next, cur_elapsed);
        let elapsed_s = started.elapsed().as_secs_f64();
        format!(
            ",\"busy\":true,\"req_id\":\"{clean_id}\",\"step_label\":\"{step_label}\",\"steps_left\":{steps_left},\"elapsed_s\":{elapsed_s:.1},\"est_remaining_s\":{rem_s:.1}"
        )
    } else {
        ",\"busy\":false".to_string()
    };
    let body = format!(
        "{{\"serving\":true,\"pid\":{},\"payload_version\":{},\"payload_tag\":\"{}\",\"map\":\"{map}\",\"mode\":{mode},\"connected\":{connected},\"in_body\":{in_body},\"loading\":{loading},\"ticks\":{},\"ts_ms\":{},\"unix_s\":{unix_s},\"pos\":{pos}{busy_fields}}}\n",
        unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() },
        crate::host::payload_version(),
        crate::PAYLOAD_TAG,
        r.ticks,
        crate::diag::elapsed_ms(),
    );
    let dir = crate::exe_dir();
    let tmp = dir.join("ark-bench-status.json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("ark-bench-status.json"));
    }
}

pub(super) fn write_serve_result(r: &Run, id: &str, ok: bool, ms: u64, ticks_delta: u64, err: Option<&str>) {
    let shown = r.shown.as_ref();
    let map = shown.map_or("", |s| s.map.as_str()).replace('\\', "\\\\").replace('"', "'");
    let mode = shown.and_then(|s| s.mode).unwrap_or(-1);
    let connected = mode == NM_CLIENT;
    let in_body = shown.is_some_and(|s| s.pawn);
    let clean_id = id.replace('\\', "\\\\").replace('"', "'");
    let err_field = match err {
        Some(m) => format!(",\"error\":\"{}\"", m.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ")),
        None => String::new(),
    };
    let body = format!(
        "{{\"id\":\"{clean_id}\",\"ok\":{ok},\"payload_version\":{},\"payload_tag\":\"{}\",\"ms\":{ms},\"ticks_delta\":{ticks_delta},\"ticks\":{},\"map\":\"{map}\",\"connected\":{connected},\"in_body\":{in_body},\"ts_ms\":{}{err_field}}}\n",
        crate::host::payload_version(),
        crate::PAYLOAD_TAG,
        r.ticks,
        crate::diag::elapsed_ms(),
    );
    let dir = crate::exe_dir();
    let tmp = dir.join("ark-bench-res.json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("ark-bench-res.json"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ENetMode::NM_Standalone`: the main menu's world.
    const NM_STANDALONE: i32 = 0;

    #[test]
    fn the_main_menu_controller_is_never_the_game_player() {
        // Dump-991477520: a listen host back at the main menu (`?listen` still on its
        // command line) handed the menu's controller to livemods, whose hello crashed ARK.
        assert!(!in_game(true, Some(NM_STANDALONE)));
        assert!(in_game(true, Some(NM_LISTEN_SERVER)));
        // A joining client: its menu world first, then the server's.
        assert!(!in_game(false, Some(NM_STANDALONE)));
        assert!(in_game(false, Some(NM_CLIENT)));
        assert!(!in_game(false, Some(NM_LISTEN_SERVER)));
        // Rig-shaped session: launched `?listen` (command line still says
        // hosting) but the live world is a joined client world.
        assert!(in_game(true, Some(NM_CLIENT)));
        // No GetNetMode symbol: every controller counts, as before.
        assert!(in_game(false, None) && in_game(true, None));
    }
}
