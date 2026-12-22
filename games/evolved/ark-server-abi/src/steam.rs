//! The server's Steam game-server interface (`libsteam_api.so`, `ISteamGameServer012`): its
//! Steam ID once logged on, and A2S_RULES key values. The online subsystem's own thread pumps
//! Steam callbacks; the logon itself starts from `RegisterServer` (see [`crate::core_ticker`]).
#[cfg(target_os = "linux")]
use std::ffi::{CString, c_char, c_void};

/// `ISteamGameServer012::BLoggedOn` vtable slot.
#[cfg(target_os = "linux")]
const B_LOGGED_ON_SLOT: usize = 8;
/// `ISteamGameServer012::GetSteamID` vtable slot.
#[cfg(target_os = "linux")]
const GET_STEAM_ID_SLOT: usize = 10;
/// `ISteamGameServer012::SetKeyValue` vtable slot (`+0xa0`).
#[cfg(target_os = "linux")]
const SET_KEY_VALUE_SLOT: usize = 0xA0 / 8;

/// A Steam game-server ID: universe 1..=4, account type 3 (GameServer) or 4 (AnonGameServer),
/// non-zero account.
pub fn is_valid_server_id(id: u64) -> bool {
    let universe = (id >> 56) & 0xff;
    let acct_type = (id >> 52) & 0xf;
    let acct_id = id & 0xffff_ffff;
    (1..=4).contains(&universe) && matches!(acct_type, 3 | 4) && acct_id != 0
}

#[cfg(target_os = "linux")]
fn sym(name: &std::ffi::CStr) -> usize {
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as usize }
}

/// `SteamGameServer()`: the interface, once `SteamGameServer_Init` ran.
#[cfg(target_os = "linux")]
fn game_server() -> Option<*mut c_void> {
    let f = sym(c"SteamGameServer");
    if f == 0 {
        return None;
    }
    let get: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(f) };
    let gs = unsafe { get() };
    (!gs.is_null()).then_some(gs)
}

#[cfg(target_os = "linux")]
fn slot(gs: *mut c_void, index: usize) -> Option<usize> {
    let vt = unsafe { *(gs as *const *const usize) };
    if vt.is_null() {
        return None;
    }
    let f = unsafe { *vt.add(index) };
    (f != 0).then_some(f)
}

/// The server's Steam ID, once it is logged on.
#[cfg(target_os = "linux")]
pub fn steam_id() -> Option<u64> {
    let gs = game_server()?;
    let flat = sym(c"SteamAPI_ISteamGameServer_GetSteamID");
    let id = if flat != 0 {
        let get: unsafe extern "C" fn(*mut c_void) -> u64 = unsafe { std::mem::transmute(flat) };
        unsafe { get(gs) }
    } else {
        let logged_on: unsafe extern "C" fn(*mut c_void) -> bool = unsafe { std::mem::transmute(slot(gs, B_LOGGED_ON_SLOT)?) };
        if !unsafe { logged_on(gs) } {
            return None;
        }
        let get: unsafe extern "C" fn(*mut c_void) -> u64 = unsafe { std::mem::transmute(slot(gs, GET_STEAM_ID_SLOT)?) };
        unsafe { get(gs) }
    };
    is_valid_server_id(id).then_some(id)
}

/// What the logon looks like right now, for the standby's wait log: whether the interface is
/// there, `BLoggedOn`, and the raw `GetSteamID` value.
#[cfg(target_os = "linux")]
pub fn logon_state() -> String {
    let Some(gs) = game_server() else { return "no SteamGameServer interface".into() };
    let logged_on = slot(gs, B_LOGGED_ON_SLOT).map(|f| {
        let f: unsafe extern "C" fn(*mut c_void) -> bool = unsafe { std::mem::transmute(f) };
        unsafe { f(gs) }
    });
    let raw = slot(gs, GET_STEAM_ID_SLOT).map(|f| {
        let f: unsafe extern "C" fn(*mut c_void) -> u64 = unsafe { std::mem::transmute(f) };
        unsafe { f(gs) }
    });
    format!("logged_on={logged_on:?} raw_id={raw:?} pump={}", sym(c"SteamGameServer_RunCallbacks") != 0)
}

/// `ISteamGameServer::SetKeyValue(key, val)` (A2S_RULES).
#[cfg(target_os = "linux")]
pub fn set_key_value(key: &str, val: &str) -> bool {
    let Some(gs) = game_server() else { return false };
    let Some(f) = slot(gs, SET_KEY_VALUE_SLOT) else { return false };
    let set: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) = unsafe { std::mem::transmute(f) };
    let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) else { return false };
    unsafe { set(gs, k.as_ptr(), v.as_ptr()) };
    true
}

/// `FOnlineSessionSteam::OnClientApprove(GSClientApprove_t*)`: Steam accepted a joining player's
/// ticket (`pdbscan linux` match of the Windows symbol, size 0x2b0).
pub const ON_CLIENT_APPROVE: usize = 0x350_a610;
/// `FOnlineSessionSteam::OnClientDeny(GSClientDeny_t*)`: Steam refused it; ARK then kicks the
/// player with "Invalid authentication token" (size 0x1e0).
pub const ON_CLIENT_DENY: usize = 0x350_a8c0;
/// Both start `push rbp; mov rbp,rsp; push r15; push r14; push r13; push r12; push rbx`.
pub const ON_CLIENT_AUTH_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];

/// Steamworks `EDenyReason`.
pub fn deny_reason_name(reason: u32) -> &'static str {
    match reason {
        1 => "InvalidVersion",
        2 => "Generic",
        3 => "NotLoggedOn",
        4 => "NoLicense",
        5 => "Cheater",
        6 => "LoggedInElseWhere",
        7 => "UnknownText",
        8 => "IncompatibleAnticheat",
        9 => "MemoryCorruption",
        10 => "IncompatibleSoftware",
        11 => "SteamConnectionLost",
        12 => "SteamConnectionError",
        13 => "SteamResponseTimedOut",
        14 => "SteamValidationStalled",
        15 => "SteamOwnerLeftGuestUser",
        _ => "Invalid",
    }
}

/// `GSClientDeny_t { CSteamID m_SteamID; EDenyReason m_eDenyReason; char m_rgchOptionalText[128]; }` as a log line.
#[cfg(target_os = "linux")]
pub fn describe_client_deny(msg: usize) -> String {
    if !crate::ue::is_canonical_ptr(msg) {
        return "no message".into();
    }
    let id = unsafe { *(msg as *const u64) };
    let reason = unsafe { *((msg + 8) as *const u32) };
    let text = unsafe { std::slice::from_raw_parts((msg + 12) as *const u8, 128) };
    let text = String::from_utf8_lossy(&text[..text.iter().position(|&b| b == 0).unwrap_or(128)]).into_owned();
    format!("steam id {id}: {} ({reason}){}", deny_reason_name(reason), if text.is_empty() { String::new() } else { format!(" \"{text}\"") })
}

/// `GSClientApprove_t { CSteamID m_SteamID; CSteamID m_OwnerSteamID; }` as a log line.
#[cfg(target_os = "linux")]
pub fn describe_client_approve(msg: usize) -> String {
    if !crate::ue::is_canonical_ptr(msg) {
        return "no message".into();
    }
    let (id, owner) = unsafe { (*(msg as *const u64), *((msg + 8) as *const u64)) };
    format!("steam id {id} (owner {owner})")
}

/// Reads `m_SteamID` from a Steamworks `GSClientApprove_t*` or `GSClientDeny_t*` callback payload.
#[cfg(target_os = "linux")]
pub fn read_client_auth_steam_id(msg: usize) -> u64 {
    if !crate::ue::is_canonical_ptr(msg) {
        return 0;
    }
    unsafe { *(msg as *const u64) }
}

/// `FOnlineSessionSteam::InlineCheckAuthToken(this, const FString& Token, const FUniqueNetId& Id,
/// bool& bFinished, bool& bResult)` (Linux; `pdbscan linux` match, size 0x950). ARK's first look
/// at a joining player's `<id>|<hex ticket>` token: it fails at once, before Steam sees the
/// ticket, when the server has no online session, the token has no `|`, or its ID is not the
/// player's; otherwise it hands the ticket to Steam (bFinished stays false until Steam answers).
pub const INLINE_CHECK_AUTH_TOKEN: usize = 0x350_b4d0;
pub const INLINE_CHECK_AUTH_TOKEN_PROLOGUE: &[u8] = ON_CLIENT_AUTH_PROLOGUE;
/// The original (trampoline), published by the hook install.
pub static ORIG_INLINE_CHECK_AUTH_TOKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `<id>|<n hex chars>` for a token, never the ticket itself.
pub fn token_shape(token: &str) -> String {
    match token.split_once('|') {
        Some((id, hex)) => format!("id {id:?} + {} hex chars", hex.len()),
        None => format!("no '|' ({} chars, starts {:?})", token.len(), token.chars().take(12).collect::<String>()),
    }
}

/// Hook replacement: runs the check and logs a token ARK refused on the spot.
#[cfg(target_os = "linux")]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // the hook ARK calls in place of its own: the pointers are ARK's out-params
pub extern "C" fn inline_check_auth_token_hook(this: usize, token: usize, id: usize, finished: *mut bool, result: *mut bool) {
    let orig = ORIG_INLINE_CHECK_AUTH_TOKEN.load(std::sync::atomic::Ordering::Acquire);
    if orig == 0 {
        return;
    }
    let f: extern "C" fn(usize, usize, usize, *mut bool, *mut bool) = unsafe { std::mem::transmute(orig) };
    f(this, token, id, finished, result);
    let (done, ok) = unsafe { (*finished, *result) };
    let shape = token_shape(&read_fstring(token));
    match (done, ok) {
        (true, false) => eprintln!(
            "ark-server-abi: refused a joining player's auth token before Steam saw it ({shape}): no online session, or the token's ID is not the player's"
        ),
        (true, true) => eprintln!("ark-server-abi: joining player's auth token accepted at once ({shape})"),
        (false, _) => eprintln!("ark-server-abi: joining player's auth token handed to Steam ({shape})"),
    }
}

/// An `FString` (`{ TCHAR* data; i32 num; i32 max }`; TCHAR is a 4-byte `wchar_t` on Linux).
#[cfg(target_os = "linux")]
fn read_fstring(fs: usize) -> String {
    if !crate::ue::is_canonical_ptr(fs) {
        return String::new();
    }
    let (data, num) = unsafe { (*(fs as *const usize), *((fs + 8) as *const i32)) };
    if data == 0 || num <= 1 || num > 8192 {
        return String::new();
    }
    let units = unsafe { std::slice::from_raw_parts(data as *const u32, num as usize - 1) };
    units.iter().map(|&c| char::from_u32(c).unwrap_or('?')).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn accepts_only_game_server_ids() {
        // Anonymous game server IDs as live maps print them (OWNINGID, Dec 14 2026).
        assert!(super::is_valid_server_id(90_299_624_870_338_567));
        assert!(super::is_valid_server_id(90_299_626_618_552_327));
        // An individual account (type 1) and zero are not.
        assert!(!super::is_valid_server_id(76_561_197_960_287_930));
        assert!(!super::is_valid_server_id(0));
    }

    #[test]
    fn token_shape_never_prints_the_ticket() {
        assert_eq!(super::token_shape("76561198090749127|0a0b0c"), "id \"76561198090749127\" + 6 hex chars");
        assert_eq!(super::token_shape("14000000abcdef"), "no '|' (14 chars, starts \"14000000abcd\")");
    }
}
