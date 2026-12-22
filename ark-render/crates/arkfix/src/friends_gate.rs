//! Steam-verified cluster friends whitelist gate in `libarkfix.so`.
//!
//! Architecture:
//! 1. `AShooterGameSession::ApproveLogin` (`0xec2a50`):
//!    Only intercepts when `GUseInlineLoginAuthentication != 0`, `ServerPassword` is non-empty,
//!    and this is a prod map (or `ARKFIX_FRIENDS_FILE` is set). Temporarily masks
//!    `CurrentSessionParams.ServerPassword.Num = 0` via RAII `TempMaskSessionPassword` ONLY across
//!    the synchronous call to stock `ApproveLogin`, so stock still enforces `Server full.`,
//!    `-exclusivejoin`, and hands the Steam auth ticket to Steamworks (`InlineCheckAuthToken`).
//!    If stock rejects immediately, the pending record is never stored.
//! 2. `FOnlineSessionSteam::OnClientApprove` / `OnClientDeny` (via `taps::steam_auth_tap`):
//!    Records Steam-attested `m_SteamID` approvals (120 s TTL, single-use) and immediately
//!    invalidates on `OnClientDeny`.
//! 3. `UWorld::WelcomePlayer` (`0x29878e0`, called by `AShooterGameMode::Tick` only after
//!    `bAuthCheck_Result == true`):
//!    Consumes the pending login for `conn` and the single-use `OnClientApprove` confirmation for
//!    `conn`'s SteamID64, then runs `ark_contracts::friends::evaluate_and_commit_join`:
//!    - `Allow` -> invokes original `UWorld::WelcomePlayer(world, conn)`.
//!    - `Reject(msg)` -> sends `NMT_Failure(msg)`, flushes, and closes `conn`.
//!
//! Security & privacy invariants:
//! - Never bypasses password unless `OnClientApprove` confirmed the exact `conn` SteamID64.
//! - Zeroizes submitted/server password buffers immediately on drop.
//! - Never logs passwords, player display names, or SteamIDs.
//! - If `GUseInlineLoginAuthentication == 0` (e.g. `-UseOldAuthenticaionTiming` / `offpc`),
//!   does nothing and lets stock `ApproveLogin` run untouched.
//! - Cleanly clears in-memory state in `deactivate()` on hot-swap.

use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use game_toolkit::call::{fn_addr, transmute_addr};
use ark_contracts::friends::{
    ENV_FRIENDS_FILE, JoinAttempt, JoinDecision, extract_options_player_name, is_valid_steam64,
    resolve_friends_path, split_client_response_password,
};
use ark_contracts::kv::now_unix_s;
use ark_contracts::paths::{is_prod_map, map_name, resolve_state_dir};
use ark_server_abi::login_gate::{
    SHOOTER_SESSION_APPROVE_LOGIN, SHOOTER_SESSION_APPROVE_LOGIN_PROLOGUE,
    TempMaskSessionPassword, WORLD_WELCOME_PLAYER, WORLD_WELCOME_PLAYER_PROLOGUE,
    is_inline_login_auth_enabled, read_conn_steam_id, read_fstring_checked,
    read_session_server_password, send_net_failure_and_close,
};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const APPROVAL_TTL: Duration = Duration::from_secs(120);
const PENDING_TTL: Duration = Duration::from_secs(180);

static APPROVE_LOGIN_ORIG: AtomicUsize = AtomicUsize::new(0);
static WELCOME_PLAYER_ORIG: AtomicUsize = AtomicUsize::new(0);

struct PendingLogin {
    claimed_steam_id: u64,
    player_name: String,
    submitted_password: String,
    server_password: String,
    inserted_at: Instant,
}

impl Drop for PendingLogin {
    fn drop(&mut self) {
        wipe_string(&mut self.submitted_password);
        wipe_string(&mut self.server_password);
    }
}

fn wipe_string(s: &mut String) {
    // SAFETY: writing zeroes to existing Vec<u8> backing storage before clearing preserves UTF-8.
    let bytes = unsafe { s.as_bytes_mut() };
    for b in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    s.clear();
}

#[derive(Default)]
struct GateState {
    approved: HashMap<u64, Instant>,
    pending: HashMap<usize, PendingLogin>,
}

impl GateState {
    fn prune(&mut self, now: Instant) {
        self.approved
            .retain(|_, t| now.saturating_duration_since(*t) <= APPROVAL_TTL);
        self.pending
            .retain(|_, p| now.saturating_duration_since(p.inserted_at) <= PENDING_TTL);
    }

    fn record_steam_approve(&mut self, steam_id: u64, now: Instant) {
        if !is_valid_steam64(steam_id) {
            return;
        }
        self.prune(now);
        self.approved.insert(steam_id, now);
    }

    fn record_steam_deny(&mut self, steam_id: u64) {
        self.approved.remove(&steam_id);
    }

    /// Consumes a single-use Steam approval if fresh within `APPROVAL_TTL`.
    fn take_steam_approved(&mut self, steam_id: u64, now: Instant) -> bool {
        self.prune(now);
        self.approved
            .remove(&steam_id)
            .is_some_and(|t| now.saturating_duration_since(t) <= APPROVAL_TTL)
    }

    fn insert_pending(&mut self, conn: usize, pending: PendingLogin) {
        self.prune(pending.inserted_at);
        self.pending.insert(conn, pending);
    }

    fn take_pending(&mut self, conn: usize, now: Instant) -> Option<PendingLogin> {
        self.prune(now);
        self.pending.remove(&conn)
    }

    fn remove_conn(&mut self, conn: usize) {
        self.pending.remove(&conn);
    }

    fn clear(&mut self) {
        self.approved.clear();
        self.pending.clear();
    }
}

static STATE: Mutex<Option<GateState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut GateState) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(GateState::default);
    f(st)
}

/// Called from `taps::steam_auth_tap` when Steamworks delivers `GSClientApprove_t`.
pub(crate) fn on_steam_approve(steam_id: u64) {
    if is_valid_steam64(steam_id) {
        with_state(|st| st.record_steam_approve(steam_id, Instant::now()));
    }
}

/// Called from `taps::steam_auth_tap` when Steamworks delivers `GSClientDeny_t`.
pub(crate) fn on_steam_deny(steam_id: u64) {
    if steam_id != 0 {
        with_state(|st| st.record_steam_deny(steam_id));
    }
}

/// Called from `taps::net_close_tap` when `UNetConnection::Close` runs.
pub(crate) fn on_conn_close(conn: usize) {
    if conn != 0 {
        with_state(|st| st.remove_conn(conn));
    }
}

fn gate_configured_for_this_map() -> bool {
    if std::env::var(ENV_FRIENDS_FILE)
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    let dir = resolve_state_dir();
    is_prod_map(dir.as_deref())
}

fn parse_claimed_id_from_token(auth_token: &str) -> u64 {
    auth_token
        .split_once('|')
        .map_or(auth_token, |(id, _)| id)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&v| is_valid_steam64(v))
        .unwrap_or(0)
}

/// Hook for `AShooterGameSession::ApproveLogin(FString* sret, this, Options, ClientResponse, Conn)`.
extern "C" fn hook_approve_login(
    sret: usize,
    session: usize,
    options: usize,
    client_response: usize,
    conn: usize,
) -> usize {
    let orig: extern "C" fn(usize, usize, usize, usize, usize) -> usize =
        unsafe { transmute_addr(APPROVE_LOGIN_ORIG.load(Ordering::Relaxed)) };

    // Never intercept on non-inline-auth processes (e.g. offpc / stage-theisland) or unconfigured testmaps.
    if conn == 0 || !gate_configured_for_this_map() || !unsafe { is_inline_login_auth_enabled() } {
        return orig(sret, session, options, client_response, conn);
    }

    let mut server_password = unsafe { read_session_server_password(session) };
    if server_password.is_empty() {
        return orig(sret, session, options, client_response, conn);
    }

    let options_str = unsafe { read_fstring_checked(options) };
    let player_name = extract_options_player_name(&options_str);

    let mut response_str = unsafe { read_fstring_checked(client_response) };
    let (auth_token, pw_slice) = split_client_response_password(&response_str);
    let submitted_password = pw_slice.to_string();
    let conn_id = unsafe { read_conn_steam_id(conn) };
    let claimed_steam_id = if conn_id != 0 {
        conn_id
    } else {
        parse_claimed_id_from_token(auth_token)
    };
    wipe_string(&mut response_str);

    // Mask ServerPassword.Num ONLY across stock ApproveLogin so stock still checks capacity,
    // exclusivejoin, and initiates real Steamworks InlineCheckAuthToken.
    let ret = {
        let _mask = unsafe { TempMaskSessionPassword::new(session) };
        orig(sret, session, options, client_response, conn)
    };

    // If stock ApproveLogin returned an error (Server full, exclusivejoin, invalid token),
    // do not enqueue a pending login — stock already rejected this connection.
    let stock_err = unsafe { read_fstring_checked(ret) };
    if !stock_err.is_empty() {
        wipe_string(&mut server_password);
        let mut pw = submitted_password;
        wipe_string(&mut pw);
        return ret;
    }

    with_state(|st| {
        st.insert_pending(
            conn,
            PendingLogin {
                claimed_steam_id,
                player_name,
                submitted_password,
                server_password,
                inserted_at: Instant::now(),
            },
        );
    });

    ret
}

/// Hook for `UWorld::WelcomePlayer(UWorld* this, UNetConnection* Conn)`.
extern "C" fn hook_welcome_player(world: usize, conn: usize) {
    let orig: extern "C" fn(usize, usize) =
        unsafe { transmute_addr(WELCOME_PLAYER_ORIG.load(Ordering::Relaxed)) };

    let now = Instant::now();
    let Some(pending) = with_state(|st| st.take_pending(conn, now)) else {
        orig(world, conn);
        return;
    };

    let conn_steam_id = unsafe { read_conn_steam_id(conn) };
    let id_matches = is_valid_steam64(conn_steam_id)
        && (pending.claimed_steam_id == 0 || conn_steam_id == pending.claimed_steam_id);
    let steam_verified =
        id_matches && with_state(|st| st.take_steam_approved(conn_steam_id, now));

    let dir = resolve_state_dir();
    let map = map_name(dir.as_deref());
    let path = resolve_friends_path();
    let attempt = JoinAttempt {
        steam_id: conn_steam_id,
        steam_verified,
        player_name: &pending.player_name,
        submitted_password: &pending.submitted_password,
        server_password: &pending.server_password,
        map: &map,
        now_unix: now_unix_s(),
        // Stock ApproveLogin already enforced ServerFull / JoinNoCheck before Steam auth.
        server_full: false,
        is_join_no_check: false,
    };

    let decision = ark_contracts::friends::evaluate_and_commit_join(&path, &attempt);
    drop(pending);

    match decision {
        JoinDecision::Allow { kind, .. } => {
            eprintln!("arkfix: friends_gate: allowed ({kind:?})");
            orig(world, conn);
        }
        JoinDecision::Reject { kind, message } => {
            eprintln!("arkfix: friends_gate: rejected ({kind:?})");
            unsafe { send_net_failure_and_close(conn, message) };
        }
    }
}

pub(crate) fn install() -> u32 {
    let mut ok = 0u32;
    match unsafe {
        attach_hook(
            SHOOTER_SESSION_APPROVE_LOGIN,
            &Prologue(SHOOTER_SESSION_APPROVE_LOGIN_PROLOGUE),
            fn_addr(hook_approve_login as extern "C" fn(usize, usize, usize, usize, usize) -> usize),
            &APPROVE_LOGIN_ORIG,
        )
    } {
        Ok(()) => {
            ok += 1;
            eprintln!("arkfix: AShooterGameSession::ApproveLogin defers password check until Steam verifies identity");
        }
        Err(e) => eprintln!("arkfix: skipped friends_gate ApproveLogin: {e}"),
    }
    match unsafe {
        attach_hook(
            WORLD_WELCOME_PLAYER,
            &Prologue(WORLD_WELCOME_PLAYER_PROLOGUE),
            fn_addr(hook_welcome_player as extern "C" fn(usize, usize)),
            &WELCOME_PLAYER_ORIG,
        )
    } {
        Ok(()) => {
            ok += 1;
            eprintln!("arkfix: UWorld::WelcomePlayer enforces Steam-verified cluster friends list");
        }
        Err(e) => eprintln!("arkfix: skipped friends_gate WelcomePlayer: {e}"),
    }
    ok
}

pub(crate) fn deactivate() {
    with_state(GateState::clear);
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: u64 = 76561198000000101;
    const BOB: u64 = 76561198000000202;

    #[test]
    fn steam_approval_is_single_use_and_revoked_by_deny_or_expiry() {
        let mut st = GateState::default();
        let t0 = Instant::now();

        // Missing approval -> rejected.
        assert!(!st.take_steam_approved(ALICE, t0));

        // Approved -> single use only (blocks ticket replay).
        st.record_steam_approve(ALICE, t0);
        assert!(st.take_steam_approved(ALICE, t0 + Duration::from_secs(1)));
        assert!(!st.take_steam_approved(ALICE, t0 + Duration::from_secs(2)));

        // Deny cancels an approval before WelcomePlayer runs.
        st.record_steam_approve(BOB, t0);
        st.record_steam_deny(BOB);
        assert!(!st.take_steam_approved(BOB, t0 + Duration::from_secs(1)));

        // Expired approval (> 120s) is rejected.
        st.record_steam_approve(ALICE, t0);
        assert!(!st.take_steam_approved(ALICE, t0 + APPROVAL_TTL + Duration::from_secs(1)));

        // Invalid SteamID64 is never accepted.
        st.record_steam_approve(12345, t0);
        assert!(!st.take_steam_approved(12345, t0));
    }

    #[test]
    fn pending_login_lifecycle_and_password_wipe() {
        let mut st = GateState::default();
        let t0 = Instant::now();

        st.insert_pending(
            0x1000,
            PendingLogin {
                claimed_steam_id: ALICE,
                player_name: "Alice".into(),
                submitted_password: "secret".into(),
                server_password: "secret".into(),
                inserted_at: t0,
            },
        );
        // Disconnect removes pending login immediately.
        st.remove_conn(0x1000);
        assert!(st.take_pending(0x1000, t0).is_none());

        // Wipe clears string content.
        let mut s = String::from("cluster-pw");
        wipe_string(&mut s);
        assert!(s.is_empty());
    }

    #[test]
    fn parses_claimed_id_from_auth_token_only_if_valid_steam64() {
        assert_eq!(parse_claimed_id_from_token("76561198000000101|deadbeef"), ALICE);
        assert_eq!(parse_claimed_id_from_token("12345|deadbeef"), 0);
        assert_eq!(parse_claimed_id_from_token("not-a-steam-id"), 0);
    }
}
