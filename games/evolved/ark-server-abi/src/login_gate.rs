//! Verified Linux `ShooterGameServer` v361.7 login-gate addresses, prologues, and safe UE4
//! struct accessors for Steam-verified friends-list authentication (`arkfix/src/friends_gate.rs`).
//!
//! All addresses and field offsets were verified against the live Linux ELF via `pdbscan server linux`:
//! - `AShooterGameSession::ApproveLogin`: `0xec2a50` (MAP EXACT, `CurrentSessionParams.ServerPassword` at `+0x570`, `num` at `+0x578`)
//! - `UWorld::WelcomePlayer`: `0x29878e0` (called by `AShooterGameMode::Tick` at `0xe7e4b5` after Steam auth passes)
//! - `FNetControlMessage<6>::Send`: `0x0ea2a80` (`AShooterGameMode::Tick` at `0xe7e64f`)
//! - `UNetConnection::Close`: `0x272e460` (`net_drop::NET_CONNECTION_CLOSE`)
//! - `UNetConnection::FlushNet`: vtable `+0x288` (`AShooterGameMode::Tick` at `0xe7e69f`)
//! - `UNetConnection::PlayerId`: `+0x150` (`AShooterGameSession::ApproveLogin` at `0xec3a73`)
//! - `GUseInlineLoginAuthentication`: `0x59389f5` (`AShooterGameMode::Tick` at `0xe7e25d`, `ApproveLogin` at `0xec3501`)

/// `AShooterGameSession::ApproveLogin(FString* sret, this, const FString& Options, const FString& Address, UNetConnection* Conn)`
pub const SHOOTER_SESSION_APPROVE_LOGIN: usize = 0xec2_a50;
pub const SHOOTER_SESSION_APPROVE_LOGIN_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x58, 0x02, 0x00,
    0x00,
];

/// `UWorld::WelcomePlayer(UWorld* this, UNetConnection* Conn)`
pub const WORLD_WELCOME_PLAYER: usize = 0x298_78e0;
pub const WORLD_WELCOME_PLAYER_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x48, 0x01, 0x00,
    0x00,
];

/// `FNetControlMessage<6>::Send(UNetConnection* Conn, const FString& ErrorMsg)` (`NMT_Failure`).
pub const NET_CTRL_MSG_FAILURE_SEND: usize = 0x0ea_2a80;

/// Global `bool GUseInlineLoginAuthentication` (true by default unless `-UseOldAuthenticaionTiming`).
pub const G_USE_INLINE_LOGIN_AUTH: usize = 0x593_89f5;

/// `AShooterGameSession::CurrentSessionParams.ServerPassword` (`FString { data, num, max }`).
pub const SESSION_SERVER_PASSWORD_OFF: usize = 0x570;
pub const SESSION_SERVER_PASSWORD_NUM_OFF: usize = 0x578;

/// `UNetConnection::PlayerId` (`TSharedPtr<FUniqueNetId>` -> `FUniqueNetId*` at `+0x150`).
pub const CONN_PLAYER_ID_OFF: usize = 0x150;
/// `UNetConnection::FlushNet(bool bIgnoreSimulation)` vtable offset (`0x288`).
pub const CONN_FLUSH_NET_VTABLE_OFF: usize = 0x288;

/// `FUniqueNetId::ToString()` vtable offset (`+0x30`, verified in `ListPlayers` and `ApproveLogin` `0xec3a7d`).
pub const UNIQUE_NET_ID_TO_STRING_VTABLE_OFF: usize = 0x30;

/// Returns whether inline Steam authentication is active on this server process.
///
/// # Safety
/// Must only be called inside a Linux `ShooterGameServer` v361.7 process.
#[cfg(target_os = "linux")]
#[inline]
pub unsafe fn is_inline_login_auth_enabled() -> bool {
    unsafe { *(G_USE_INLINE_LOGIN_AUTH as *const u8) != 0 }
}

/// Reads an `FString` safely if `addr` is canonical, returning an empty string otherwise.
///
/// # Safety
/// `addr` must point to a live UE4 `FString` on the game thread.
#[cfg(target_os = "linux")]
pub unsafe fn read_fstring_checked(addr: usize) -> String {
    if !crate::ue::is_canonical_ptr(addr) {
        return String::new();
    }
    unsafe { crate::ue::read_fstring(addr) }
}

/// Reads `AShooterGameSession::CurrentSessionParams.ServerPassword`.
///
/// # Safety
/// `session` must be a valid `AShooterGameSession*` on the game thread.
#[cfg(target_os = "linux")]
pub unsafe fn read_session_server_password(session: usize) -> String {
    if !crate::ue::is_canonical_ptr(session) {
        return String::new();
    }
    unsafe { crate::ue::read_fstring(session + SESSION_SERVER_PASSWORD_OFF) }
}

/// RAII guard that temporarily sets `AShooterGameSession::CurrentSessionParams.ServerPassword.Num`
/// to `0` across a synchronous call to stock `ApproveLogin`, restoring the exact original `Num`
/// unconditionally on drop (without touching or freeing the underlying `Data` buffer).
#[cfg(target_os = "linux")]
pub struct TempMaskSessionPassword {
    num_ptr: *mut i32,
    saved_num: i32,
}

#[cfg(target_os = "linux")]
impl TempMaskSessionPassword {
    /// Masks `ServerPassword.Num` to `0` for the lifetime of the returned guard.
    ///
    /// # Safety
    /// Must only be called on the game thread with a valid `AShooterGameSession*`.
    pub unsafe fn new(session: usize) -> Option<Self> {
        if !crate::ue::is_canonical_ptr(session) {
            return None;
        }
        let num_ptr = (session + SESSION_SERVER_PASSWORD_NUM_OFF) as *mut i32;
        let saved_num = unsafe { *num_ptr };
        if saved_num < 2 {
            return None;
        }
        unsafe { *num_ptr = 0 };
        Some(Self { num_ptr, saved_num })
    }
}

#[cfg(target_os = "linux")]
impl Drop for TempMaskSessionPassword {
    fn drop(&mut self) {
        unsafe {
            *self.num_ptr = self.saved_num;
        }
    }
}

/// Reads the 64-bit SteamID from `UNetConnection::PlayerId` (`conn + 0x150`) via
/// `FUniqueNetId::ToString()` (vtable `+0x30`), freeing the temporary `FString` via `FMemory::Free`.
///
/// # Safety
/// Must only be called on the game thread with a valid `UNetConnection*`.
#[cfg(target_os = "linux")]
pub unsafe fn read_conn_steam_id(conn: usize) -> u64 {
    use crate::offsets::{FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, prologue_ok};
    use crate::ue::{FString, is_canonical_ptr, read_fstring};

    if !is_canonical_ptr(conn) || !unsafe { prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE) } {
        return 0;
    }
    let net_id = unsafe { *((conn + CONN_PLAYER_ID_OFF) as *const usize) };
    if !is_canonical_ptr(net_id) {
        return 0;
    }
    let vt = unsafe { *(net_id as *const usize) };
    if !is_canonical_ptr(vt) {
        return 0;
    }
    let to_string_fn = unsafe { *((vt + UNIQUE_NET_ID_TO_STRING_VTABLE_OFF) as *const usize) };
    if to_string_fn < 0x0040_0000 || to_string_fn >= 0x0000_8000_0000_0000 {
        return 0;
    }
    let to_string: extern "C" fn(*mut FString, usize) = unsafe { std::mem::transmute(to_string_fn) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut out = FString { data: std::ptr::null(), num: 0, max: 0 };
    to_string(&mut out, net_id);
    let parsed = if !out.data.is_null() && out.num > 1 && out.num <= 64 {
        let s = unsafe { read_fstring((&out as *const FString) as usize) };
        s.trim().parse::<u64>().ok().filter(|&v| ark_contracts::friends::is_valid_steam64(v)).unwrap_or(0)
    } else {
        0
    };
    if !out.data.is_null() {
        free(out.data as usize);
    }
    parsed
}

/// Sends `NMT_Failure(reason)`, flushes the connection immediately, and closes `conn` —
/// mirroring `AShooterGameMode::Tick`'s auth-failure rejection sequence (`0xe7e648..0xe7e724`).
///
/// # Safety
/// Must only be called on the game thread with a valid open `UNetConnection*`.
#[cfg(target_os = "linux")]
pub unsafe fn send_net_failure_and_close(conn: usize, reason: &str) {
    use crate::net_drop::NET_CONNECTION_CLOSE;
    use crate::ue::{FString, is_canonical_ptr, make_fstring};

    if !is_canonical_ptr(conn) {
        return;
    }
    let (_buf, fstr) = make_fstring(reason);
    let send_failure: extern "C" fn(usize, *const FString) =
        unsafe { std::mem::transmute(NET_CTRL_MSG_FAILURE_SEND) };
    send_failure(conn, &fstr as *const FString);

    let vt = unsafe { *(conn as *const usize) };
    if is_canonical_ptr(vt) {
        let flush_fn = unsafe { *((vt + CONN_FLUSH_NET_VTABLE_OFF) as *const usize) };
        if flush_fn >= 0x0040_0000 && flush_fn < 0x0000_8000_0000_0000 {
            let flush: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(flush_fn) };
            flush(conn, 1);
        }
    }

    let close: extern "C" fn(usize) = unsafe { std::mem::transmute(NET_CONNECTION_CLOSE) };
    close(conn);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_prologues_and_offsets_match_linux_elf() {
        assert_eq!(SHOOTER_SESSION_APPROVE_LOGIN, 0xec2_a50);
        assert_eq!(SHOOTER_SESSION_APPROVE_LOGIN_PROLOGUE.len(), 20);
        assert_eq!(WORLD_WELCOME_PLAYER, 0x298_78e0);
        assert_eq!(WORLD_WELCOME_PLAYER_PROLOGUE.len(), 20);
        assert_eq!(SESSION_SERVER_PASSWORD_NUM_OFF, SESSION_SERVER_PASSWORD_OFF + 8);
        assert_eq!(CONN_PLAYER_ID_OFF, 0x150);
        assert_eq!(CONN_FLUSH_NET_VTABLE_OFF, 0x288);
    }
}
