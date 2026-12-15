//! Steam +connect, invite hooks, ark-join-now IPC watcher, carryover join, and payload-version gate.
use super::*;

pub(super) fn parse_host_qport(raw: &str) -> Option<(String, u16)> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if let Some((host, port_str)) = s.rsplit_once(':') {
        let host = host.trim();
        let port = port_str.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
        if host.is_empty() {
            return None;
        }
        Some((host.to_string(), port))
    } else {
        Some((s.to_string(), 27015))
    }
}

pub(super) fn auto_join_url() -> Option<String> {
    if let Some(addr) = switch_value("-arkjoin=") {
        return if let Some(pw) = switch_value("-arkpw=") {
            Some(format!("{addr}?Password={pw}"))
        } else {
            Some(addr)
        };
    }
    let cmd = crate::command_line();
    let connect = ark_loader_abi::shared::parse_plus_switch_in(&cmd, "+connect")?;
    let (host, qport) = parse_host_qport(&connect)?;
    IPC_QPORT.store(qport, Relaxed);
    SUPPRESS_STARTUP_STEAM_CONNECT.store(true, Relaxed);
    if let Some(pw) = ark_loader_abi::shared::parse_plus_switch_in(&cmd, "+password") {
        Some(format!("{host}:0?Password={pw}"))
    } else {
        Some(format!("{host}:0"))
    }
}

/// True when the DLL intercepted a `+connect` launch from `steam://connect/` so the
/// game's own broken `CheckPendingSessionInvite` -> `Finalize` must be skipped once.
pub(super) static SUPPRESS_STARTUP_STEAM_CONNECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) type InviteFinalizeFn = unsafe extern "system" fn(*mut c_void);
pub(super) type SteamCallbackRunFn = unsafe extern "system" fn(*mut c_void, *const u8);

pub(super) static ORIG_INVITE_FINALIZE: OnceLock<InviteFinalizeFn> = OnceLock::new();

pub(super) fn c_str_field(buf: &[u8]) -> String {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).trim().to_string()
}

/// Replaces `CCallback<FOnlineAsyncTaskManagerSteam, GameServerChangeRequested_t, false>::Run`
/// (slots 0 & 1) so clicking `steam://connect/<ip>:<qport>/<pw>` while ARK is open bypasses
/// ARK's broken `FOnlineAsyncTaskSteamFindServer` (512-byte heap overflow, DNS lockup,
/// "Unable to query server info for invite.") and uses our direct A2S + modsync + Steam ticket join.
pub(super) unsafe extern "system" fn on_game_server_change_requested(_this: *mut c_void, pv_param: *const u8) {
    if pv_param.is_null() {
        return;
    }
    let raw = unsafe { std::slice::from_raw_parts(pv_param, 128) };
    let server = c_str_field(&raw[0..64]);
    let pw = c_str_field(&raw[64..128]);
    let Some((host, qport)) = parse_host_qport(&server) else {
        crate::log(&format!("steamjoin: ignoring empty/invalid GameServerChangeRequested '{server}'"));
        return;
    };
    crate::log(&format!(
        "steamjoin: GameServerChangeRequested -> {host}:{qport} (pw={} chars)",
        pw.len()
    ));
    crate::diag::event(
        "steamjoin",
        &format!("GameServerChangeRequested {host}:{qport}"),
        &format!("\"qport\":{qport},\"pw_len\":{}", pw.len()),
    );
    accept_ipc_join_line(&format!("{host}:0|{qport}|{pw}"), "steam_change");
}

/// Suppresses the one stock `FOnlineAsyncEventSteamInviteAccepted::Finalize` produced by
/// `CheckPendingSessionInvite` when our DLL already took over `+connect` on startup.
pub(super) unsafe extern "system" fn invite_finalize_hook(this: *mut c_void) {
    if SUPPRESS_STARTUP_STEAM_CONNECT.swap(false, Relaxed) {
        crate::log("steamjoin: suppressed stock CheckPendingSessionInvite Finalize (handled by JonsPatch)");
        return;
    }
    if let Some(orig) = ORIG_INVITE_FINALIZE.get() {
        unsafe { orig(this) };
    }
}


pub(crate) fn has_pending_ipc_join() -> bool {
    IPC_JOIN_PENDING.load(Acquire)
}

pub(super) fn parse_ipc_join_line(raw: &str) -> Option<(&str, u16, &str)> {
    let line = raw.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return None;
    }
    let mut parts = line.splitn(3, '|');
    let addr = parts.next()?.trim();
    if addr.is_empty() {
        return None;
    }
    let qport = parts.next().and_then(|s| s.trim().parse::<u16>().ok()).unwrap_or(27015);
    let pw = parts.next().unwrap_or("");
    Some((addr, qport, pw))
}

pub(super) fn accept_ipc_join_line(trimmed: &str, source: &str) {
    let Some((addr, qport, pw)) = parse_ipc_join_line(trimmed) else {
        return;
    };
    let pw_len = pw.len();
    let join_src = match source {
        "steam_change" => ark_contracts::join::JoinSource::SteamConnect,
        "reconnect" => ark_contracts::join::JoinSource::HandoverReconnect,
        "agent" => ark_contracts::join::JoinSource::AgentPipe,
        _ => ark_contracts::join::JoinSource::AppButton,
    };
    JOIN_PAYLOAD_EPOCH.fetch_add(1, Release);
    crate::join::on_querying_server(addr, join_src, None);
    crate::log(&format!(
        "arkjoin: received {source} join -> {addr} (qport {qport}, pw={pw_len} chars)"
    ));
    crate::diag::event(
        "arkjoin_ipc_received",
        &format!("{addr} ({source})"),
        &format!("\"qport\":{qport}"),
    );
    IPC_QPORT.store(qport, Relaxed);
    // A fresh A2S/OWNINGID lookup, off-frame; a handover reconnect must never reuse the
    // old server process's Steam ID, whereas a website click starts on the last answer.
    if source == "reconnect" {
        *STEAM_JOIN_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let old = crate::modsync::last_good(addr, qport)
            .and_then(|s| s.owning_id)
            .or_else(|| addr.parse::<std::net::SocketAddrV4>().ok().and_then(crate::modsync::owner_of));
        *RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner()) = old.map(|o| (o, Instant::now()));
        crate::modsync::forget(addr, qport);
    }
    crate::modsync::refresh(addr, qport);
    // A website join replaces a pending launch auto-join; a bench script keeps running so
    // its later steps (wait-pawn) see the join land.
    if !is_bench_mode() {
        AUTOJOIN_DONE.store(true, Relaxed);
    }
    if let Ok(mut run) = RUN.try_lock() {
        if run.as_ref().is_some_and(|r| r.auto_join) {
            *run = None;
        }
    }
    *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(trimmed.to_string());
    IPC_JOIN_PENDING.store(true, Release);
}

/// Shared manual-reset Win32 event signaled on `on_deactivate()` to wake background
/// watcher threads (`ipc_join_watcher`, `probe::watch`) without sleep polling.
static DEACTIVATE_EVENT: OnceLock<usize> = OnceLock::new();

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(sec: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn SetEvent(h: *mut c_void) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const *mut c_void, wait_all: i32, ms: u32) -> u32;
}

pub(super) fn deactivate_event() -> *mut c_void {
    *DEACTIVATE_EVENT.get_or_init(|| {
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if !ev.is_null() && crate::host::is_deactivated() {
            unsafe { SetEvent(ev) };
        }
        ev as usize
    }) as *mut c_void
}

/// Saves any in-flight join target into loader RAM and stops any active sampler/watcher
/// threads before a between-frames hot-swap so the newly activated payload resumes cleanly.
pub(crate) fn on_deactivate() {
    let ev = deactivate_event();
    if !ev.is_null() {
        unsafe { SetEvent(ev) };
    }
    let mut carried = false;
    if let Ok(mut g) = PENDING_JOIN.lock() {
        if let Some(line) = g.take() {
            crate::host::set_carryover_join(&line);
            carried = true;
        }
    }
    IPC_JOIN_PENDING.store(false, Release);
    if let Ok(mut run) = RUN.lock() {
        if let Some(mut r) = run.take() {
            if !carried && r.auto_join {
                if let Some(Step::Join(url)) = r.steps.get(r.next) {
                    let (clean, pw) = split_join_password(url);
                    let qport = match IPC_QPORT.load(Relaxed) {
                        0 => switch_value("-arkqport=").and_then(|s| s.parse::<u16>().ok()).unwrap_or(27015),
                        q => q,
                    };
                    let line = format!("{clean}|{qport}|{}", pw.as_deref().unwrap_or(""));
                    crate::host::set_carryover_join(&line);
                }
            }
            // Drop any active 1 kHz bench sampler so old payload threads terminate immediately.
            r.sampler = None;
        }
    }
}

pub(super) static JOIN_PAYLOAD_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Checks if the server we are about to join wants a newer signed payload (either via
/// A2S_RULES `ARKPAYLOAD_i` or because it is our cluster host `147.135.6.166`).
/// Returns `false` while an update check/download/hot-swap is still in flight (bounded
/// at 10 s so offline/failure never blocks joining).
pub(super) fn ensure_payload_for_join(s: &crate::modsync::Server) -> bool {
    static CHECK: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    let our_host = s.game.ip().octets() == crate::ue::win::DEFAULT_CLUSTER_OCTETS;
    let wanted = s.wanted_payload.unwrap_or(0);
    let cur = crate::host::payload_version();
    if wanted == 0 && !our_host {
        return true;
    }
    if !our_host && wanted > 0 && cur >= wanted {
        return true;
    }
    // For our own cluster, always check latest (wanted=0) even if A2S_RULES was cached at `cur`,
    // so a payload published while ARK stayed open hot-swaps right before `open`.
    let req_ver = if wanted > cur { wanted } else { 0 };
    let epoch = JOIN_PAYLOAD_EPOCH.load(Acquire);
    let key = format!("{}|v{req_ver}|cur{cur}|e{epoch}", s.game);
    let mut g = CHECK.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((k, t0)) if *k == key => {
            let st = crate::host::poll_update();
            if (st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING) && t0.elapsed() < Duration::from_secs(10) {
                crate::join::on_updating_payload();
                return false;
            }
            true
        }
        _ => {
            crate::log(&format!(
                "loader: checking signed payload before joining {} (running v{cur}, server wants v{req_ver})",
                s.game
            ));
            let st = crate::host::request_update(req_ver);
            *g = Some((key, Instant::now()));
            let busy = st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING;
            if busy {
                crate::join::on_updating_payload();
            }
            !busy
        }
    }
}

/// A handover reconnect leaves the server with this Steam ID: an answer still carrying it came
/// from the retiring process, so the join asks again until the new process answers. After
/// [`RECONNECT_AWAY_LIMIT`] (the server resumed: handover cancelled) the old ID is fine again.
static RECONNECT_AWAY_FROM: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
static LAST_AWAY_ASK: Mutex<Option<Instant>> = Mutex::new(None);
const RECONNECT_AWAY_LIMIT: Duration =Duration::from_secs(ark_contracts::handover::FREEZE_LIMIT_SECS + 5);

/// True when `oid` is the retiring server's Steam ID and the handover may still be running.
fn still_the_old_server(oid: Option<u64>) -> bool {
    let mut g = RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner());
    match *g {
        Some((old, at)) if at.elapsed() < RECONNECT_AWAY_LIMIT => oid == Some(old),
        Some(_) => {
            *g = None;
            false
        }
        None => false,
    }
}

pub(crate) fn queue_reconnect(line: &str) {
    crate::loadfix::keep_world::arm_for_handover();
    accept_ipc_join_line(line.trim_end_matches(['\r', '\n']), "reconnect");
}

pub(super) fn ipc_join_disabled() -> bool {
    is_bench_mode() && !crate::has_switch("-arkipc")
}

pub(super) fn check_ipc_join_file() {
    if ipc_join_disabled() {
        return;
    }
    let ipc = crate::exe_dir().join("ark-join-now.txt");
    let Ok(raw) = std::fs::read_to_string(&ipc) else {
        return;
    };
    if raw.trim().is_empty() {
        // File was just created before the writer flushed; leave it for the next dir notification.
        return;
    }
    let _ = std::fs::remove_file(&ipc);
    accept_ipc_join_line(raw.trim_end_matches(['\r', '\n']), "ipc_bg");
}

/// Off-frame watcher thread for `Win64\ark-join-now.txt`. Blocks cleanly on
/// `WaitForMultipleObjects([dir_change_handle, deactivate_event])` with zero sleep polling,
/// waking immediately on file change or payload hot-swap deactivation.
pub(super) fn ipc_join_watcher() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

    const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
    const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x0000_0010;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;

    let dir = crate::exe_dir();
    let dir_w: Vec<u16> = dir.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        FindFirstChangeNotificationW(
            dir_w.as_ptr(),
            0,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
        )
    };
    check_ipc_join_file();
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        crate::log("arkjoin: FindFirstChangeNotificationW failed; IPC file watcher exiting");
        return;
    }
    let stop_ev = deactivate_event();
    if stop_ev.is_null() {
        unsafe { FindCloseChangeNotification(handle) };
        crate::log("arkjoin: deactivate event unavailable; IPC file watcher exiting");
        return;
    }
    let handles = [handle, stop_ev];
    loop {
        if crate::host::is_deactivated() {
            break;
        }
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        if wait != WAIT_OBJECT_0 || crate::host::is_deactivated() {
            break;
        }
        check_ipc_join_file();
        if unsafe { FindNextChangeNotification(handle) } == 0 {
            crate::log("arkjoin: FindNextChangeNotification failed; IPC file watcher exiting");
            break;
        }
    }
    unsafe { FindCloseChangeNotification(handle) };
}

pub(super) fn ensure_ipc_watcher_started() {
    if ipc_join_disabled() || IPC_WATCHER_STARTED.swap(true, AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("ark-ipc-join".into())
        .spawn(ipc_join_watcher)
        .is_err()
    {
        IPC_WATCHER_STARTED.store(false, Release);
    }
}

pub(super) fn poll_ipc_join(e: &Engine) {
    if e.exe != Exe::Client {
        return;
    }
    ensure_ipc_watcher_started();
    // The engine stopped our last join to wait on a mod Steam won't deliver: cancel that
    // travel and queue the join again, so modsync fetches the mod before `open`.
    if let Some(line) = crate::modsync::rejoin::take_retry() {
        if let Some(pc) = any_controller(e) {
            let _ = console(e, pc, "cancel");
        }
        accept_ipc_join_line(&line, "mod_retry");
    }
    if !IPC_JOIN_PENDING.load(Acquire) {
        return;
    }
    let Some(line) = PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        IPC_JOIN_PENDING.store(false, Release);
        return;
    };
    let line = line.as_str();
    let Some((addr, qport, pw)) = parse_ipc_join_line(line) else {
        *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        IPC_JOIN_PENDING.store(false, Release);
        return;
    };
    IPC_QPORT.store(qport, Relaxed);
    let loading = unsafe { *(e.async_loading as *const bool) };
    let Some(pc) = any_controller(e).filter(|_| !loading) else {
        // Still booting or loading a map; keep PENDING_JOIN until a controller is ready.
        return;
    };
    crate::browserfix::stop_search_for_join();
    let found = match crate::modsync::lookup(addr, qport) {
        // A server that answered before joins on that answer at once; the ticket reads the
        // fresh Steam ID when the engine asks for it.
        crate::modsync::Lookup::Pending => match crate::modsync::last_good(addr, qport) {
            Some(s) => crate::modsync::Lookup::Ready(s),
            None => return,
        },
        other => other,
    };
    let resolved = match found {
        crate::modsync::Lookup::Pending => {
            crate::join::on_querying_server(addr, ark_contracts::join::JoinSource::AppButton, None);
            return;
        }
        crate::modsync::Lookup::Unreachable => {
            if addr.ends_with(":0") || addr.contains(":0?") {
                crate::log(&format!("steamjoin: {addr} (qport {qport}) unreachable via A2S; cannot resolve game port"));
                crate::join::on_join_failed(
                    ark_contracts::join::FailureKind::ServerUnreachable,
                    "Server unreachable via A2S",
                    "Check that the server is online and its query port is reachable",
                );
                *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
                IPC_JOIN_PENDING.store(false, Release);
                return;
            }
            // No Steam ID means no login ticket, and the server refuses that join outright;
            // the next tick asks again.
            return;
        }
        crate::modsync::Lookup::Ready(s) => {
            if still_the_old_server(s.owning_id) {
                crate::join::on_handover_waiting(addr);
                let mut last = LAST_AWAY_ASK.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                    *last = Some(Instant::now());
                    crate::modsync::forget(addr, qport);
                    crate::modsync::refresh(addr, qport);
                }
                return;
            }
            *RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if !ensure_payload_for_join(&s) {
                return;
            }
            if !crate::modsync::ready(&s) {
                return;
            }
            if let Some(oid) = s.owning_id {
                *STEAM_JOIN_TARGET.lock().unwrap() = Some((oid, u32::from_be_bytes(s.game.ip().octets()), s.game.port()));
                crate::log(&format!("arkjoin: {} -> OWNINGID={oid}", s.game));
            }
            crate::modsync::rejoin::on_open(s.game, line);
            s.resolved
        }
    };
    *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    IPC_JOIN_PENDING.store(false, Release);
    let ok = set_local_player_password(e, pc, pw);
    if pw.is_empty() {
        crate::log(&format!("arkjoin: cleared PasswordToEnter (ok={ok})"));
    } else {
        crate::log(&format!("arkjoin: set PasswordToEnter ({} chars, ok={ok})", pw.len()));
    }
    crate::join::on_connect_open_sent(&resolved, ark_contracts::join::JoinSource::AppButton);
    crate::log(&format!("arkjoin: switching to {resolved} (qport {qport})"));
    crate::diag::event("arkjoin_ipc", &format!("open {resolved}"), &format!("\"qport\":{qport}"));
    let _ = console(e, pc, &format!("open {resolved}"));
}

pub(super) static LAST_CTX_POLL_MS: AtomicU64 = AtomicU64::new(0);
pub(super) static LAST_CTX_SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::parse_ipc_join_line;

    #[test]
    fn parse_ipc_join_line_preserves_password_spaces_and_pipes() {
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|  my pass  "),
            Some(("1.2.3.4:7777", 27015, "  my pass  "))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|   "),
            Some(("1.2.3.4:7777", 27015, "   "))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|a|b|c"),
            Some(("1.2.3.4:7777", 27015, "a|b|c"))
        );
    }

    #[test]
    fn parse_ipc_join_line_strips_line_endings_and_handles_empty_password() {
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|pw\r\n"),
            Some(("1.2.3.4:7777", 27015, "pw"))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|pw\n"),
            Some(("1.2.3.4:7777", 27015, "pw"))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015|"),
            Some(("1.2.3.4:7777", 27015, ""))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|27015"),
            Some(("1.2.3.4:7777", 27015, ""))
        );
        assert_eq!(
            parse_ipc_join_line("1.2.3.4:7777|notaport|pw"),
            Some(("1.2.3.4:7777", 27015, "pw"))
        );
    }

    #[test]
    fn parse_ipc_join_line_rejects_empty_lines() {
        assert_eq!(parse_ipc_join_line(""), None);
        assert_eq!(parse_ipc_join_line("   "), None);
        assert_eq!(parse_ipc_join_line(" \r\n\t"), None);
        assert_eq!(parse_ipc_join_line("|27015|pw"), None);
        assert_eq!(parse_ipc_join_line("   |27015|pw"), None);
    }
}

