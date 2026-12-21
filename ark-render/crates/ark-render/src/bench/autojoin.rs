//! Unified join intake: typed `openark-join-request.json`, Agent pipe, Steam `+connect`,
//! handover reconnect, hot-swap carryover, payload-version gate, and one-release legacy
//! `-arkjoin=` / `ark-join-now.txt` shims (Stage 115.4).
use super::*;
use ark_contracts::join::{JOIN_REQUEST_FILE, JOIN_STATE_SCHEMA, JoinRequest, JoinSource};
use std::path::Path;

/// One-release legacy join file name read only when `openark-join-request.json` is absent.
const LEGACY_JOIN_FILE: &str = "ark-join-now.txt";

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

/// True when any startup join handoff exists (`openark-join-request.json`, legacy
/// `ark-join-now.txt`, legacy `-arkjoin=`, or Steam `+connect`). Pure peek (never consumes).
pub(super) fn has_startup_join_request() -> bool {
    let dir = crate::exe_dir();
    dir.join(JOIN_REQUEST_FILE).is_file()
        || dir.join(LEGACY_JOIN_FILE).is_file()
        || switch_value("-arkjoin=").is_some()
        || ark_loader_abi::shared::parse_plus_switch_in(&crate::command_line(), "+connect").is_some()
}

/// Overwrites `path` with NUL bytes (best-effort) and immediately unlinks it so a server
/// password never lingers on disk or inside a still-open `DELETE_ON_CLOSE` handle.
pub(crate) fn scrub_and_remove_file(path: &Path, byte_len: usize) {
    if byte_len > 0 {
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(path) {
            use std::io::{Seek, SeekFrom, Write};
            let _ = f.seek(SeekFrom::Start(0));
            let zeros = vec![0u8; byte_len];
            let _ = f.write_all(&zeros);
            let _ = f.flush();
        }
    }
    let _ = std::fs::remove_file(path);
}

/// Reads `<dir>/openark-join-request.json`, scrubs and unlinks it immediately, and zeroes the
/// raw read buffer in memory. Returns `None` if absent or not yet flushed.
pub(crate) fn read_and_scrub_join_request_file(dir: &Path) -> Option<JoinRequest> {
    let path = dir.join(JOIN_REQUEST_FILE);
    let mut raw = std::fs::read(&path).ok()?;
    if raw.iter().all(|b| b.is_ascii_whitespace() || *b == 0) {
        // File was just created before the writer flushed; leave it for the next dir notification.
        return None;
    }
    let len = raw.len();
    let parsed = serde_json::from_slice::<JoinRequest>(&raw).ok();
    raw.fill(0);
    scrub_and_remove_file(&path, len);
    let mut req = parsed?;
    if req.address.trim().is_empty() {
        req.scrub_password();
        return None;
    }
    if req.query_port == 0 {
        req.query_port = 27015;
    }
    if req.schema == 0 {
        req.schema = JOIN_STATE_SCHEMA;
    }
    Some(req)
}

/// One-release legacy shim reading `<dir>/ark-join-now.txt` (`addr|qport|password`).
fn read_legacy_join_file(dir: &Path) -> Option<JoinRequest> {
    let path = dir.join(LEGACY_JOIN_FILE);
    let mut raw = std::fs::read(&path).ok()?;
    if raw.iter().all(|b| b.is_ascii_whitespace() || *b == 0) {
        return None;
    }
    let len = raw.len();
    let parsed = std::str::from_utf8(&raw)
        .ok()
        .and_then(|s| legacy_line_to_request(s, JoinSource::AppButton));
    raw.fill(0);
    scrub_and_remove_file(&path, len);
    parsed
}

/// Consumes any startup join request in priority order:
/// 1. Typed `<win64>/openark-join-request.json`
/// 2. Legacy `<win64>/ark-join-now.txt` shim
/// 3. Legacy `-arkjoin=` / `-arkqport=` / `-arkpw=` argv shim
/// 4. Steam `+connect` / `+password`
pub(super) fn take_startup_join_request() -> Option<(JoinRequest, &'static str)> {
    let dir = crate::exe_dir();
    if let Some(req) = read_and_scrub_join_request_file(&dir) {
        return Some((req, "request_file"));
    }
    if let Some(req) = read_legacy_join_file(&dir) {
        return Some((req, "legacy_ipc"));
    }
    if let Some(addr_raw) = switch_value("-arkjoin=") {
        let (clean, url_pw) = split_join_password(&addr_raw);
        let pw = switch_value("-arkpw=").or(url_pw).filter(|p| !p.is_empty());
        let qport = switch_value("-arkqport=")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(27015);
        return Some((
            JoinRequest {
                schema: JOIN_STATE_SCHEMA,
                join_id: String::new(),
                source: JoinSource::AppButton,
                server_label: clean.clone(),
                address: clean,
                query_port: qport,
                expected_map: None,
                password: pw,
                started_unix_ms: crate::join::now_unix_ms(),
            },
            "legacy_argv",
        ));
    }
    let cmd = crate::command_line();
    let connect = ark_loader_abi::shared::parse_plus_switch_in(&cmd, "+connect")?;
    let (host, qport) = parse_host_qport(&connect)?;
    IPC_QPORT.store(qport, Relaxed);
    SUPPRESS_STARTUP_STEAM_CONNECT.store(true, Relaxed);
    let pw = ark_loader_abi::shared::parse_plus_switch_in(&cmd, "+password").filter(|p| !p.is_empty());
    let addr = format!("{host}:0");
    Some((
        JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: String::new(),
            source: JoinSource::SteamConnect,
            server_label: host,
            address: addr,
            query_port: qport,
            expected_map: None,
            password: pw,
            started_unix_ms: crate::join::now_unix_ms(),
        },
        "steam_connect",
    ))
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
    accept_join_request(
        JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: String::new(),
            source: JoinSource::SteamConnect,
            server_label: host.clone(),
            address: format!("{host}:0"),
            query_port: qport,
            expected_map: None,
            password: (!pw.is_empty()).then_some(pw),
            started_unix_ms: crate::join::now_unix_ms(),
        },
        "steam_change",
    );
}

/// Suppresses the one stock `FOnlineAsyncEventSteamInviteAccepted::Finalize` produced by
/// `CheckPendingSessionInvite` when our DLL already took over `+connect` on startup.
pub(super) unsafe extern "system" fn invite_finalize_hook(this: *mut c_void) {
    if SUPPRESS_STARTUP_STEAM_CONNECT.swap(false, Relaxed) {
        crate::log("steamjoin: suppressed stock CheckPendingSessionInvite Finalize (handled by OpenARK)");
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

pub(super) fn legacy_line_to_request(raw: &str, source: JoinSource) -> Option<JoinRequest> {
    let (addr, qport, pw) = parse_ipc_join_line(raw)?;
    Some(JoinRequest {
        schema: JOIN_STATE_SCHEMA,
        join_id: String::new(),
        source,
        server_label: addr.to_string(),
        address: addr.to_string(),
        query_port: if qport > 0 { qport } else { 27015 },
        expected_map: None,
        password: (!pw.is_empty()).then(|| pw.to_string()),
        started_unix_ms: crate::join::now_unix_ms(),
    })
}

pub(super) fn encode_carryover_join(req: &JoinRequest) -> Option<String> {
    serde_json::to_string(req).ok()
}

pub(super) fn parse_carryover_join(raw: &str, fallback_source: JoinSource) -> Option<JoinRequest> {
    if let Ok(mut req) = serde_json::from_str::<JoinRequest>(raw) {
        if !req.address.trim().is_empty() {
            if req.query_port == 0 {
                req.query_port = 27015;
            }
            if req.schema == 0 {
                req.schema = JOIN_STATE_SCHEMA;
            }
            return Some(req);
        }
        req.scrub_password();
    }
    legacy_line_to_request(raw, fallback_source)
}

/// Single join intake for the payload: adopts `req` into [`crate::join::JoinCoordinator`],
/// kicks off A2S lookup, and queues `req` for [`poll_ipc_join`]. Never logs passwords.
pub(super) fn accept_join_request(mut req: JoinRequest, label: &str) {
    let addr = req.address.trim().to_string();
    if addr.is_empty() {
        req.scrub_password();
        return;
    }
    req.address = addr;
    if req.query_port == 0 {
        req.query_port = 27015;
    }
    if req.schema == 0 {
        req.schema = JOIN_STATE_SCHEMA;
    }
    let pw_len = req.password.as_deref().map_or(0, str::len);
    let qport = req.query_port;
    JOIN_PAYLOAD_EPOCH.fetch_add(1, Release);
    crate::join::on_join_request(&req);
    let active_id = crate::join::snapshot().join_id;
    if req.join_id.trim().is_empty() && !active_id.is_empty() {
        req.join_id = active_id;
    }
    crate::log(&format!(
        "arkjoin: received {label} join -> {} (qport {qport}, join_id={}, pw={pw_len} chars)",
        req.address,
        req.join_id,
    ));
    crate::diag::event(
        "arkjoin_ipc_received",
        &format!("{} ({label})", req.address),
        &format!("\"qport\":{qport},\"join_id\":\"{}\"", crate::diag::json_escape(&req.join_id)),
    );
    IPC_QPORT.store(qport, Relaxed);
    // A fresh A2S/OWNINGID lookup, off-frame; a handover reconnect must never reuse the
    // old server process's Steam ID, whereas a normal join starts on the last answer.
    if req.source == JoinSource::HandoverReconnect {
        *STEAM_JOIN_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let old = crate::modsync::last_good(&req.address, qport)
            .and_then(|s| s.owning_id)
            .or_else(|| req.address.parse::<std::net::SocketAddrV4>().ok().and_then(crate::modsync::owner_of));
        *RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner()) = old.map(|o| (o, Instant::now()));
        crate::modsync::forget(&req.address, qport);
    } else {
        *RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    crate::modsync::refresh(&req.address, qport);
    if let Ok(mut slot) = PENDING_JOIN.lock() {
        if let Some(mut prev) = slot.take() {
            prev.scrub_password();
        }
        *slot = Some(req);
    }
    IPC_JOIN_PENDING.store(true, Release);
}

/// Restores an in-flight join carried over across a payload hot-swap without resetting the
/// coordinator's adopted `join_id` or `started_unix_ms`.
pub(super) fn restore_carryover_join(raw: &str) {
    let Some(req) = parse_carryover_join(raw, JoinSource::AppButton) else {
        return;
    };
    IPC_QPORT.store(req.query_port, Relaxed);
    crate::modsync::refresh(&req.address, req.query_port);
    if let Ok(mut slot) = PENDING_JOIN.lock() {
        *slot = Some(req);
    }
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
    if let Ok(mut g) = PENDING_JOIN.lock() {
        if let Some(mut req) = g.take() {
            if let Some(mut encoded) = encode_carryover_join(&req) {
                crate::host::set_carryover_join(&encoded);
                unsafe { encoded.as_bytes_mut().fill(0) };
            }
            req.scrub_password();
        }
    }
    IPC_JOIN_PENDING.store(false, Release);
    if let Ok(mut run) = RUN.lock() {
        if let Some(mut r) = run.take() {
            // Drop any active 1 kHz bench sampler so old payload threads terminate immediately.
            r.sampler = None;
        }
    }
}

pub(super) static JOIN_PAYLOAD_EPOCH: AtomicU64 = AtomicU64::new(0);

/// How long a binding payload update may run before the join is blocked loudly (Stage 131).
const PAYLOAD_GATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Verdict of the binding `ARKPAYLOAD_i` gate for one (wanted, current, update-state) triple.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PayloadGate {
    /// `cur >= wanted` (or no version advertised): joining is allowed.
    Proceed,
    /// An update check/download/hot-swap is still in flight: wait, do not join yet.
    Wait,
    /// The server wants a newer payload and no update landed: refuse to join mismatched.
    Blocked,
}

/// Pure binding gate (Stage 131): when the server advertises `wanted > cur`, only a landed
/// update may proceed — a failed/timed-out check, or a stale `UPDATE_READY` the version
/// numbers contradict, blocks instead of silently joining on the stale payload.
pub(super) fn payload_gate(wanted: u64, cur: u64, update_state: i32, busy_timed_out: bool) -> PayloadGate {
    if wanted == 0 || cur >= wanted {
        return PayloadGate::Proceed;
    }
    match update_state {
        crate::host::UPDATE_CHECKING | crate::host::UPDATE_SWAPPING => {
            if busy_timed_out { PayloadGate::Blocked } else { PayloadGate::Wait }
        }
        // Ready/Failed/Idle while `cur < wanted`: the update did not land a satisfying
        // payload (offline loaders now answer UPDATE_FAILED instead of faking READY).
        _ => PayloadGate::Blocked,
    }
}

/// The loud, persistent HUD wording for a blocked binding mismatch (Stage 131).
pub(super) fn payload_mismatch_message(wanted: u64, cur: u64) -> String {
    format!("Server requires OpenARK payload v{wanted} (you have v{cur}) — update in OpenARK app before joining")
}

fn block_join_on_payload_mismatch(wanted: u64, cur: u64) {
    let msg = payload_mismatch_message(wanted, cur);
    crate::log(&format!("[ERROR] arkjoin: {msg}"));
    crate::diag::event(
        "payload_mismatch_blocked",
        &msg,
        &format!("\"wanted\":{wanted},\"current\":{cur}"),
    );
    crate::hud::activity::push_local(
        crate::hud::activity::ActivityKind::Payload,
        crate::hud::activity::ActivityState::Warn,
        60_000,
        &msg,
    );
    crate::join::on_join_failed(
        ark_contracts::join::FailureKind::OutdatedClient,
        &msg,
        "Update OpenARK in the app, then join again",
    );
}

/// Checks if the server we are about to join wants a newer signed payload (either via
/// A2S_RULES `ARKPAYLOAD_i` or because it is our own cluster host, `DEFAULT_CLUSTER_HOST`).
///
/// Binding case (`wanted > cur`, Stage 131): requests the update via the host ABI (and the
/// payload-side self-updater), waits while it is in flight (bounded at
/// [`PAYLOAD_GATE_TIMEOUT`]), and if it fails or times out while still behind, blocks the
/// join loudly instead of proceeding on the stale payload. Returns `false` while waiting
/// or blocked (the drive loop retries next tick; a landed live swap bumps `cur` past
/// `wanted` and the same pending join then proceeds). For our own cluster with no
/// advertised version (`wanted == 0`) the pre-join latest check stays best-effort: bounded
/// wait while busy, then proceed — there is no version to be behind.
pub(super) fn ensure_payload_for_join(s: &crate::modsync::Server) -> bool {
    static CHECK: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    let our_host = s.game.ip().octets() == crate::ue::win::DEFAULT_CLUSTER_OCTETS;
    let wanted = s.wanted_payload.unwrap_or(0);
    let cur = crate::host::payload_version();
    if wanted == 0 && !our_host {
        return true;
    }
    if wanted > 0 && cur >= wanted {
        return true;
    }
    let epoch = JOIN_PAYLOAD_EPOCH.load(Acquire);

    if wanted > cur {
        // Binding gate: the server named a newer payload than the one running.
        let key = format!("{}|bind-v{wanted}|cur{cur}|e{epoch}", s.game);
        let mut g = CHECK.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((k, t0)) if *k == key => {
                let st = crate::host::poll_update();
                match payload_gate(wanted, cur, st, t0.elapsed() >= PAYLOAD_GATE_TIMEOUT) {
                    PayloadGate::Wait => {
                        crate::join::on_updating_payload();
                        false
                    }
                    PayloadGate::Blocked => {
                        block_join_on_payload_mismatch(wanted, cur);
                        false
                    }
                    PayloadGate::Proceed => true,
                }
            }
            _ => {
                crate::log(&format!(
                    "loader: checking signed payload before joining {} (running v{cur}, server wants v{wanted})",
                    s.game
                ));
                crate::self_update::on_server_wants(wanted, cur);
                let st = crate::host::request_update(wanted);
                *g = Some((key, Instant::now()));
                // Re-read `cur`: an inline completed swap may already satisfy the gate.
                let now = crate::host::payload_version();
                match payload_gate(wanted, now, st, false) {
                    PayloadGate::Wait => {
                        crate::join::on_updating_payload();
                        false
                    }
                    PayloadGate::Blocked => {
                        block_join_on_payload_mismatch(wanted, now);
                        false
                    }
                    PayloadGate::Proceed => true,
                }
            }
        }
    } else {
        // Our own cluster, no advertised version: always check latest (wanted=0) even if
        // A2S_RULES was cached at `cur`, so a payload published while ARK stayed open
        // hot-swaps right before `open`. Best-effort: never blocks past the bound.
        let key = format!("{}|v0|cur{cur}|e{epoch}", s.game);
        let mut g = CHECK.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((k, t0)) if *k == key => {
                let st = crate::host::poll_update();
                let busy = st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING;
                if busy && t0.elapsed() < PAYLOAD_GATE_TIMEOUT {
                    crate::join::on_updating_payload();
                    return false;
                }
                true
            }
            _ => {
                crate::log(&format!(
                    "loader: checking signed payload before joining {} (running v{cur}, server wants latest)",
                    s.game
                ));
                let st = crate::host::request_update(0);
                *g = Some((key, Instant::now()));
                let busy = st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING;
                if busy {
                    crate::join::on_updating_payload();
                }
                !busy
            }
        }
    }
}

/// A handover reconnect leaves the server with this Steam ID: an answer still carrying it came
/// from the retiring process, so the join asks again until the new process answers. After
/// [`RECONNECT_AWAY_LIMIT`] (the server resumed: handover cancelled) the old ID is fine again.
static RECONNECT_AWAY_FROM: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
static LAST_AWAY_ASK: Mutex<Option<Instant>> = Mutex::new(None);
const RECONNECT_AWAY_LIMIT: Duration = Duration::from_secs(ark_contracts::handover::FREEZE_LIMIT_SECS + 5);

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
    if let Some(req) = parse_carryover_join(line.trim_end_matches(['\r', '\n']), JoinSource::HandoverReconnect) {
        let mut req = req;
        req.source = JoinSource::HandoverReconnect;
        accept_join_request(req, "reconnect");
    }
}

pub(super) fn ipc_join_disabled() -> bool {
    is_bench_mode() && !crate::has_switch("-arkipc")
}

pub(super) fn check_ipc_join_file() {
    if ipc_join_disabled() {
        return;
    }
    let dir = crate::exe_dir();
    if let Some(req) = read_and_scrub_join_request_file(&dir) {
        accept_join_request(req, "request_file");
        return;
    }
    if let Some(req) = read_legacy_join_file(&dir) {
        accept_join_request(req, "legacy_ipc");
    }
}

/// Off-frame watcher thread for `Win64\openark-join-request.json` (and legacy `ark-join-now.txt`).
/// Blocks cleanly on `WaitForMultipleObjects([dir_change_handle, deactivate_event])` with zero
/// sleep polling, waking immediately on file change or payload hot-swap deactivation.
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

/// Outcome of one game-thread tick driving a [`JoinRequest`] through A2S -> payload gate ->
/// mod sync -> Steam ticket -> `open <resolved>`.
pub(super) enum DriveOutcome {
    Pending,
    Opened { resolved: String },
    Unreachable,
}

/// Single shared join driver used by both player joins (`poll_ipc_join`) and scripted bench
/// `Step::Join`. Performs A2S lookup, handover new-owner wait, payload version check, mod sync,
/// Steam ticket setup, password handoff, and `open <resolved>`.
pub(super) fn drive_join_request(
    e: &Engine,
    pc: *mut c_void,
    req: &JoinRequest,
    ready_to_open: bool,
) -> DriveOutcome {
    let addr = req.address.as_str();
    let qport = if req.query_port > 0 { req.query_port } else { 27015 };
    IPC_QPORT.store(qport, Relaxed);
    crate::browserfix::stop_search_for_join();
    let found = match crate::modsync::lookup(addr, qport) {
        // A server that answered before joins on that answer at once; the ticket reads the
        // fresh Steam ID when the engine asks for it.
        crate::modsync::Lookup::Pending => match crate::modsync::last_good(addr, qport) {
            Some(s) => crate::modsync::Lookup::Ready(s),
            None => crate::modsync::Lookup::Pending,
        },
        other => other,
    };
    let resolved = match found {
        crate::modsync::Lookup::Pending => {
            crate::join::on_join_request(req);
            return DriveOutcome::Pending;
        }
        crate::modsync::Lookup::Unreachable => {
            if addr.ends_with(":0") || addr.contains(":0?") {
                crate::log(&format!("steamjoin: {addr} (qport {qport}) unreachable via A2S; cannot resolve game port"));
                crate::join::on_join_failed(
                    ark_contracts::join::FailureKind::ServerUnreachable,
                    "Server unreachable via A2S",
                    "Check that the server is online and its query port is reachable",
                );
                return DriveOutcome::Unreachable;
            }
            // No Steam ID means no login ticket, and the server refuses that join outright;
            // the next tick asks again.
            return DriveOutcome::Pending;
        }
        crate::modsync::Lookup::Ready(s) => {
            if req.source == JoinSource::HandoverReconnect && still_the_old_server(s.owning_id) {
                crate::join::on_handover_waiting(addr);
                let mut last = LAST_AWAY_ASK.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                    *last = Some(Instant::now());
                    crate::modsync::forget(addr, qport);
                    crate::modsync::refresh(addr, qport);
                }
                return DriveOutcome::Pending;
            }
            if req.source == JoinSource::HandoverReconnect {
                *RECONNECT_AWAY_FROM.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            if !ensure_payload_for_join(&s) {
                return DriveOutcome::Pending;
            }
            if !crate::modsync::ready(&s) {
                return DriveOutcome::Pending;
            }
            if !ready_to_open {
                return DriveOutcome::Pending;
            }
            if let Some(oid) = s.owning_id {
                *STEAM_JOIN_TARGET.lock().unwrap() = Some((oid, u32::from_be_bytes(s.game.ip().octets()), s.game.port()));
                crate::log(&format!("arkjoin: {} -> OWNINGID={oid}", s.game));
            }
            if let Some(encoded) = encode_carryover_join(req) {
                crate::modsync::rejoin::on_open(s.game, &encoded);
            }
            s.resolved
        }
    };
    let pw = req.password.as_deref().unwrap_or("");
    let ok = set_local_player_password(e, pc, pw);
    if pw.is_empty() {
        crate::log(&format!("arkjoin: cleared PasswordToEnter (ok={ok})"));
    } else {
        crate::log(&format!("arkjoin: set PasswordToEnter ({} chars, ok={ok})", pw.len()));
    }
    let shown = resolved.split('?').next().unwrap_or("");
    crate::join::on_connect_open_sent(shown, req.source);
    crate::log(&format!("arkjoin: switching to {shown} (qport {qport}, join_id={})", req.join_id));
    crate::diag::event(
        "arkjoin_ipc",
        &format!("open {shown}"),
        &format!("\"qport\":{qport},\"join_id\":\"{}\"", crate::diag::json_escape(&req.join_id)),
    );
    let _ = console(e, pc, &format!("open {resolved}"));
    DriveOutcome::Opened { resolved }
}

fn clear_pending_join() {
    if let Ok(mut slot) = PENDING_JOIN.lock() {
        if let Some(mut req) = slot.take() {
            req.scrub_password();
        }
    }
    IPC_JOIN_PENDING.store(false, Release);
}

pub(super) fn poll_ipc_join(e: &Engine) {
    if e.exe != Exe::Client {
        return;
    }
    ensure_ipc_watcher_started();
    // The engine stopped our last join to wait on a mod Steam won't deliver: cancel that
    // travel and queue the join again, so modsync fetches the mod before `open`.
    if let Some(raw) = crate::modsync::rejoin::take_retry() {
        if let Some(pc) = any_controller(e) {
            let _ = console(e, pc, "cancel");
        }
        if let Some(req) = parse_carryover_join(&raw, JoinSource::AppButton) {
            accept_join_request(req, "mod_retry");
        }
    }
    if !IPC_JOIN_PENDING.load(Acquire) {
        return;
    }
    let Some(req) = PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        IPC_JOIN_PENDING.store(false, Release);
        return;
    };
    let loading = unsafe { *(e.async_loading as *const bool) };
    let Some(pc) = any_controller(e).filter(|_| !loading) else {
        // Still booting or loading a map; keep PENDING_JOIN until a controller is ready.
        return;
    };
    match drive_join_request(e, pc, &req, true) {
        DriveOutcome::Pending => {}
        DriveOutcome::Opened { .. } | DriveOutcome::Unreachable => clear_pending_join(),
    }
}

pub(super) static LAST_CTX_POLL_MS: AtomicU64 = AtomicU64::new(0);
pub(super) static LAST_CTX_SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_payload_gate_blocks_a_mismatch_instead_of_joining_stale() {
        // No advertised version, or already at/ahead of it: proceed.
        assert_eq!(payload_gate(0, 0, ark_loader_abi::UPDATE_FAILED, true), PayloadGate::Proceed);
        assert_eq!(payload_gate(1018, 1018, ark_loader_abi::UPDATE_FAILED, false), PayloadGate::Proceed);
        assert_eq!(payload_gate(1018, 1019, crate::host::UPDATE_IDLE, false), PayloadGate::Proceed);
        // Behind, update in flight: wait (until the bound, then blocked).
        assert_eq!(payload_gate(1018, 1015, crate::host::UPDATE_CHECKING, false), PayloadGate::Wait);
        assert_eq!(payload_gate(1018, 1015, crate::host::UPDATE_SWAPPING, false), PayloadGate::Wait);
        assert_eq!(payload_gate(1018, 1015, crate::host::UPDATE_CHECKING, true), PayloadGate::Blocked);
        // Behind and the update failed/timed out/idle: blocked — never a silent stale join.
        assert_eq!(payload_gate(1018, 1015, ark_loader_abi::UPDATE_FAILED, false), PayloadGate::Blocked);
        assert_eq!(payload_gate(1018, 1015, crate::host::UPDATE_IDLE, false), PayloadGate::Blocked);
        // A READY the version numbers contradict (the old fake-READY lie) blocks too.
        assert_eq!(payload_gate(1018, 1015, crate::host::UPDATE_READY, false), PayloadGate::Blocked);

        assert_eq!(
            payload_mismatch_message(1018, 1015),
            "Server requires OpenARK payload v1018 (you have v1015) — update in OpenARK app before joining"
        );
    }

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

    #[test]
    fn join_request_file_reads_passworded_and_blank_and_scrubs_immediately() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("openark-join-req-read-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Passworded JoinRequest: parsed with exact join_id, password preserved in-memory,
        //    file immediately scrubbed and removed from disk.
        let pw_req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-pw-1".into(),
            source: JoinSource::AppButton,
            server_label: "The Island".into(),
            address: "203.0.113.166:7777".into(),
            query_port: 27015,
            expected_map: Some("TheIsland".into()),
            password: Some("super-secret".into()),
            started_unix_ms: 1_700_000_000_000,
        };
        let path = dir.join(JOIN_REQUEST_FILE);
        std::fs::write(&path, serde_json::to_vec(&pw_req).unwrap()).unwrap();
        let got = read_and_scrub_join_request_file(&dir).expect("passworded request read");
        assert_eq!(got, pw_req);
        assert!(!path.exists(), "request file must be removed immediately after read");

        // 2. Blank-password JoinRequest: parsed with exact join_id and removed immediately.
        let open_req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-open-2".into(),
            source: JoinSource::CliJoin,
            server_label: "Ragnarok".into(),
            address: "203.0.113.166:7783".into(),
            query_port: 27018,
            expected_map: Some("Ragnarok".into()),
            password: None,
            started_unix_ms: 1_700_000_001_000,
        };
        std::fs::write(&path, serde_json::to_vec(&open_req).unwrap()).unwrap();
        let got2 = read_and_scrub_join_request_file(&dir).expect("blank-password request read");
        assert_eq!(got2, open_req);
        assert!(!path.exists(), "blank-password request file must be removed immediately after read");

        // 3. Carryover round-trips typed JSON and falls back to legacy pipe format.
        let encoded = encode_carryover_join(&pw_req).unwrap();
        assert_eq!(parse_carryover_join(&encoded, JoinSource::AppButton), Some(pw_req));
        let legacy = parse_carryover_join("1.2.3.4:7777|27018|legacy-pw", JoinSource::AppButton).unwrap();
        assert_eq!(legacy.address, "1.2.3.4:7777");
        assert_eq!(legacy.query_port, 27018);
        assert_eq!(legacy.password.as_deref(), Some("legacy-pw"));

        // 4. Legacy ark-join-now.txt shim still works when openark-join-request.json is absent.
        let legacy_path = dir.join(LEGACY_JOIN_FILE);
        std::fs::write(&legacy_path, "1.2.3.4:7777|27015|old-pw").unwrap();
        let got_legacy = read_legacy_join_file(&dir).expect("legacy shim reads ark-join-now.txt");
        assert_eq!(got_legacy.address, "1.2.3.4:7777");
        assert_eq!(got_legacy.query_port, 27015);
        assert_eq!(got_legacy.password.as_deref(), Some("old-pw"));
        assert!(!legacy_path.exists(), "legacy file must be removed after read");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scrub_and_remove_file_zeroes_bytes_even_while_delete_on_close_handle_is_open() {
        use std::io::{Read, Seek, SeekFrom, Write};
        use std::os::windows::fs::OpenOptionsExt;

        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("openark-join-req-doc-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(JOIN_REQUEST_FILE);

        let req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-doc-1".into(),
            source: JoinSource::AppButton,
            server_label: "The Island".into(),
            address: "203.0.113.166:7777".into(),
            query_port: 27015,
            expected_map: Some("TheIsland".into()),
            password: Some("never-linger".into()),
            started_unix_ms: 1_700_000_002_000,
        };
        let bytes = serde_json::to_vec(&req).unwrap();
        let mut writer = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&path)
            .unwrap();
        writer.write_all(&bytes).unwrap();
        writer.flush().unwrap();

        let got = read_and_scrub_join_request_file(&dir).expect("read while writer holds DELETE_ON_CLOSE");
        assert_eq!(got.join_id, "j-doc-1");
        assert_eq!(got.password.as_deref(), Some("never-linger"));

        // Even before the writer closes its DELETE_ON_CLOSE handle, the file bytes are zeroed
        // and the path is already unlinked/delete-pending.
        writer.seek(SeekFrom::Start(0)).unwrap();
        let mut on_disk = Vec::new();
        writer.read_to_end(&mut on_disk).unwrap();
        assert!(on_disk.iter().all(|&b| b == 0), "password bytes must be scrubbed on disk immediately");
        assert!(!path.exists(), "path must report absent once unlinked");

        drop(writer);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

