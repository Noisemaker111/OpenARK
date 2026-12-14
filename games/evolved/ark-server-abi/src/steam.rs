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
}
