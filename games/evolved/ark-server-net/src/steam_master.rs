//! Valve Steam Master Server registration (`SteamGameServer012` via `libsteam_api.so`) for the
//! pure-Rust `ark-server`, so cluster maps appear natively in ARK's in-game Steam server browser
//! exactly like stock `ShooterGameServer`.
//!
//! # ABI verification (no guessing — measured on the game host, 2026-12-16)
//!
//! Every vtable slot below was verified three independent ways against the shipped binaries in
//! `/srv/ark/server/ShooterGame/Binaries/Linux/` (`libsteam_api.so`, `steamclient.so`,
//! `ShooterGameServer`):
//! 1. `ShooterGameServer` call sites (stock UE online-subsystem code): the logon function at
//!    `0x3500160` (`SetModDir`/`SetProduct`/`SetGameDescription`/`SetDedicatedServer`/
//!    `BLoggedOn`/`LogOnAnonymous`/`SetHeartbeatInterval(-1)`/`EnableHeartbeats(1)`/
//!    `ForceHeartbeat`), `FOnlineSessionSteam::UpdatePublishedSettings` at `0x34fd7e0`
//!    (`SetServerName`, `SetMaxPlayerCount`=public+private connections, `SetRegion("")`,
//!    `SetPasswordProtected` from the `SERVERPASSWORD` setting, `SetMapName` from `MAPNAME`,
//!    `SetBotPlayerCount` from `NUMBOTS`, then `ClearAllKeyValues` + `SetKeyValue` loop at
//!    `0x34ff13f`/`0x34ff187`), and the cancel function at `0x3501190` (`EnableHeartbeats(0)`
//!    then `LogOff`).
//! 2. `libsteam_api.so` flat wrappers: `SteamGameServer_GetSteamID` calls vslot `0x50`,
//!    `SteamGameServer_BSecure` calls `0x48`, `SteamGameServer_Shutdown` calls `0x40`
//!    (`BLoggedOn`) then `0x38` (`LogOff`) when logged on.
//! 3. `steamclient.so` runtime vtable dump: the live `SteamGameServer012` interface thunks
//!    (file VA `0x4f36ee..`) forward to the inner `CSteamGameServer` vtable (slot *N* → inner
//!    *N+1*, except `BLoggedOn`→inner 10 and `GetSteamID`→inner 9); each inner implementation
//!    references its own method-name string (`SetProduct`, `SetGameData`, ...), pinning every
//!    slot in the table below.
//!
//! | slot | offset | method | evidence |
//! |---|---|---|---|
//! | 1 | `0x08` | `SetProduct(const char*)` | Shooter `0x350019e` passes `"ark_survival_evolved"`; inner 2 = `SetProduct` |
//! | 2 | `0x10` | `SetGameDescription(const char*)` | Shooter passes `"ARK: Survival Evolved"`; inner 3 |
//! | 3 | `0x18` | `SetModDir(const char*)` | Shooter passes `"ark_survival_evolved"`; inner 4 |
//! | 4 | `0x20` | `SetDedicatedServer(bool)` | inner 5; thunk truncates arg to `u8` |
//! | 6 | `0x30` | `LogOnAnonymous()` | inner 7; called when `!BLoggedOn` in logon fn |
//! | 7 | `0x38` | `LogOff()` | inner 8; libsteam `Shutdown` wrapper + cancel fn |
//! | 8 | `0x40` | `BLoggedOn() -> bool` | inner 10; repo `ark-server-abi/src/steam.rs` |
//! | 9 | `0x48` | `BSecure() -> bool` | inner 11; libsteam `SteamGameServer_BSecure` wrapper |
//! | 10 | `0x50` | `GetSteamID() -> u64` | inner 9; libsteam `SteamGameServer_GetSteamID` wrapper |
//! | 12 | `0x60` | `SetMaxPlayerCount(i32)` | inner 13; `UpdatePublishedSettings` arg = public+private connections |
//! | 13 | `0x68` | `SetBotPlayerCount(i32)` | inner 14; arg from `NUMBOTS` setting |
//! | 14 | `0x70` | `SetServerName(const char*)` | inner 15 |
//! | 15 | `0x78` | `SetMapName(const char*)` | inner 16; arg from `MAPNAME` setting |
//! | 16 | `0x80` | `SetPasswordProtected(bool)` | inner 17; arg from `SERVERPASSWORD` setting; thunk truncates to `u8` |
//! | 19 | `0x98` | `ClearAllKeyValues()` | inner 20; repo `ark-server-abi/src/offsets.rs` (`STEAM_CLEAR_ALL_KEY_VALUES_SLOT`) |
//! | 20 | `0xa0` | `SetKeyValue(const char*, const char*)` | inner 21; repo `ark-server-abi/src/steam.rs` |
//! | 21 | `0xa8` | `SetGameTags(const char*)` | inner 22 (stock UE never calls it; verified but unused) |
//! | 22 | `0xb0` | `SetGameData(const char*)` | inner 23 |
//! | 39 | `0x138` | `EnableHeartbeats(bool)` | inner 40; `1` on logon, `0` on cancel |
//! | 40 | `0x140` | `SetHeartbeatInterval(i32)` | inner 41; stock passes `-1` |
//! | 41 | `0x148` | `ForceHeartbeat()` | inner 42 |
//!
//! Note: stock passes `"ark_survival_evolved"` (not `"346110"`) to both `SetProduct` and
//! `SetModDir` — the AppID goes to `SteamGameServer_Init`'s environment (`SteamAppId=346110`)
//! instead. This module mirrors stock exactly.
//!
//! # Loader caveat (measured)
//!
//! `libsteam_api.so` internally does `dlopen("steamclient.so")` by bare name. glibc resolves
//! that from the startup-cached `LD_LIBRARY_PATH` (runtime `setenv` has no effect — verified
//! on the game host) or a transitive `DT_RPATH` on the main executable (how stock
//! `ShooterGameServer` works via `${ORIGIN}`). Our binary has neither by default, so
//! [`ensure_loader_path_reexec`] re-execs the process once with `LD_LIBRARY_PATH` prepended
//! (guarded by `OPENARK_STEAM_REEXEC=1`). If `SteamGameServer_Init` still fails (offline rig,
//! CI, missing library), [`SteamMasterHandle::start`] returns `None` and the caller keeps the
//! pure-Rust [`crate::a2s::A2sUdpServer`] responder — offline/local/rig/CI behavior is
//! unchanged.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::a2s::A2sState;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// ARK: Survival Evolved Steam AppID.
pub const STEAM_APP_ID: u32 = 346110;
/// Interface version string inside `libsteam_api.so` (verified with `strings`).
pub const INTERFACE_VERSION: &str = "SteamGameServer012";
/// `SetProduct` argument, mirroring stock `ShooterGameServer` (`0x350019e`).
pub const PRODUCT: &str = "ark_survival_evolved";
/// `SetModDir` argument, mirroring stock (`0x3500190`).
pub const MOD_DIR: &str = "ark_survival_evolved";
/// `SetGameDescription` argument, mirroring stock (`0x35001ac`).
pub const GAME_DESCRIPTION: &str = "ARK: Survival Evolved";
/// Version string passed to `SteamGameServer_Init` (matches stock A2S version field).
pub const SERVER_VERSION_STRING: &str = "1.0.0.0";
/// `eServerMode` for `SteamGameServer_Init`: AuthenticationAndSecure (stock secure branch).
const AUTH_AND_SECURE: u32 = 3;
/// Stock `SetHeartbeatInterval` argument in the logon function (`0x35002a3`: `esi = -1`).
const STOCK_HEARTBEAT_INTERVAL: i32 = -1;
/// Callback pump period for the dedicated Steam thread.
const PUMP_INTERVAL_MS: u64 = 50;

// Verified `ISteamGameServer012` vtable slots (see module docs for the evidence table).
const SLOT_SET_PRODUCT: usize = 1;
const SLOT_SET_GAME_DESCRIPTION: usize = 2;
const SLOT_SET_MOD_DIR: usize = 3;
const SLOT_SET_DEDICATED_SERVER: usize = 4;
const SLOT_LOG_ON_ANONYMOUS: usize = 6;
const SLOT_LOG_OFF: usize = 7;
const SLOT_B_LOGGED_ON: usize = 8;
const SLOT_B_SECURE: usize = 9;
const SLOT_GET_STEAM_ID: usize = 10;
const SLOT_SET_MAX_PLAYER_COUNT: usize = 12;
const SLOT_SET_BOT_PLAYER_COUNT: usize = 13;
const SLOT_SET_SERVER_NAME: usize = 14;
const SLOT_SET_MAP_NAME: usize = 15;
const SLOT_SET_PASSWORD_PROTECTED: usize = 16;
const SLOT_CLEAR_ALL_KEY_VALUES: usize = 19;
const SLOT_SET_KEY_VALUE: usize = 20;
const SLOT_SET_GAME_TAGS: usize = 21;
const SLOT_SET_GAME_DATA: usize = 22;
const SLOT_ENABLE_HEARTBEATS: usize = 39;
const SLOT_SET_HEARTBEAT_INTERVAL: usize = 40;
const SLOT_FORCE_HEARTBEAT: usize = 41;
// Auth-session entries, verified against stock UE call sites in
// `ShooterGameServer.pdb` (decompile `FOnlineSessionSteam`):
// - `SendUserConnectAndAuthenticate` wrapper (`0x32aaea0`) calls
//   `SteamGameServer()` vtable `+0xc0` (slot 24) with the decoded ticket blob,
//   its length and the claimed SteamID, and treats a false return as deny-now.
// - `InlineCheckAuthToken` (`0x32ab060`) calls vtable `+0xd0` (slot 26) with
//   only the SteamID before stashing a fresh pending result: `EndAuthSession`.
const SLOT_SEND_USER_CONNECT_AND_AUTHENTICATE: usize = 24;
const SLOT_END_AUTH_SESSION: usize = 26;

/// Default search location on the game/dev boxes.
const DEFAULT_LIB_PATH: &str = "/srv/ark/server/ShooterGame/Binaries/Linux/libsteam_api.so";

/// Finds `libsteam_api.so`: `$STEAM_API_LIB` (file or its directory) wins when set (and must
/// exist — no fall-through, so tests/ops get deterministic behavior), then
/// `<content_dir>/../Binaries/Linux/libsteam_api.so`, then the default game-box path.
pub fn find_libsteam_api(content_dir: Option<&Path>) -> Option<PathBuf> {
    if let Ok(v) = std::env::var("STEAM_API_LIB")
        && !v.trim().is_empty() {
            let p = PathBuf::from(&v);
            let cand = if p.extension().is_some_and(|e| e == "so") {
                p
            } else {
                p.join("libsteam_api.so")
            };
            return cand.is_file().then_some(cand);
        }
    if let Some(cd) = content_dir {
        let cand = cd.join("../Binaries/Linux/libsteam_api.so");
        if cand.is_file() {
            return Some(cand);
        }
    }
    let cand = PathBuf::from(DEFAULT_LIB_PATH);
    cand.is_file().then_some(cand)
}

/// Ensures `SteamAppId=346110` is visible to `steamclient.so` before `SteamGameServer_Init`
/// (stock reads it from the `steam_appid.txt` beside the binary or the environment; the env
/// wins and works regardless of the process's working directory).
#[cfg(target_os = "linux")]
fn ensure_steam_app_id_env() {
    if std::env::var_os("SteamAppId").is_none() {
        let key = std::ffi::CString::new("SteamAppId").expect("static key");
        let val = std::ffi::CString::new(STEAM_APP_ID.to_string()).expect("static value");
        unsafe {
            libc::setenv(key.as_ptr(), val.as_ptr(), 0);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn ensure_steam_app_id_env() {}

/// Builds the `SetGameData` string in exactly the format `A2sState::encode_info` uses for its
/// EDF keywords field (`a2s.rs`), with `steam_id` (the real Valve-assigned ID once logged on,
/// or the state's placeholder ID before that) substituted for every ID slot.
pub fn build_game_data(state: &A2sState, steam_id: u64) -> String {
    let id = if steam_id != 0 { steam_id } else { state.server_steam_id };
    let open = state
        .max_players
        .saturating_sub(state.players.len().min(255) as u8);
    format!(
        ",OWNINGID:{id},OWNINGNAME:{id},NUMOPENPUBCONN:{open},P2PADDR:{id},P2PPORT:{},LEGACY_i:{}",
        state.game_port,
        u8::from(state.legacy),
    )
}

/// Rule table to publish: `A2sState::build_rules()` with the real Steam ID substituted into
/// `OWNINGID`/`OWNINGNAME`/`P2PADDR` once Valve has assigned one.
fn desired_rules(state: &A2sState, steam_id: u64) -> Vec<(String, String)> {
    let mut rules = state.build_rules();
    if steam_id != 0 {
        let id = steam_id.to_string();
        for (k, v) in rules.iter_mut() {
            if k.eq_ignore_ascii_case("OWNINGID")
                || k.eq_ignore_ascii_case("OWNINGNAME")
                || k.eq_ignore_ascii_case("P2PADDR")
            {
                *v = id.clone();
            }
        }
    }
    rules
}

/// Stock rejection text for every auth-token failure path
/// (`AShooterGameSession::ApproveLogin`, decompile `AShooterGameSession.c`:
/// the localized `InvalidAuthToken` / `NetworkErrors` string
/// `"Invalid authentication token."`).
pub const INVALID_AUTH_TOKEN: &str = "Invalid authentication token.";
/// Stock `PreLogin` rejection when the login carried no UniqueNetId at all
/// (`AShooterGameMode::PreLogin`: `"A valid login was not provided."`).
pub const VALID_LOGIN_NOT_PROVIDED: &str = "A valid login was not provided.";
/// Stock GameMode-Tick pending-auth timeout text
/// (`AShooterGameMode::Tick`: `LoadStringCacheProperty(L"Timed Out Authenticating", …)`,
/// no trailing period in stock).
pub const TIMED_OUT_AUTHENTICATING: &str = "Timed Out Authenticating";
/// Seconds a parked inline-auth login may pend before GameMode Tick kicks it
/// (`120.0 < WorldTime - TimeStarted` in `AShooterGameMode::Tick`).
pub const AUTH_PENDING_TIMEOUT_SECS: f64 = 120.0;
/// Stock `InlineCheckAuthToken` decodes the hex ticket into a fixed
/// `0x800`-byte `AuthBlob` buffer (`TArray::SetNumUninitialized(&AuthBlob, 0x800)`
/// then `HexToBytes`). Longer hex is rejected fail-closed here instead of
/// stock's silent truncation.
pub const MAX_AUTH_TICKET_BYTES: usize = 0x800;

/// SteamID64 validity, ported branch-for-branch from the validity block in
/// stock `FOnlineSessionSteam::InlineCheckAuthToken` / `CheckAuthToken`
/// (decompile `FOnlineSessionSteam.c`, the `uVar16` universe/type checks):
/// universe (bits 52..55) in 1..=10, type (bits 56..59) in 1..=4, and the
/// per-universe account/instance conditions stock applies.
pub fn is_valid_steam_id(id: u64) -> bool {
    let account_id = (id & 0xffff_ffff) as u32;
    let instance = ((id >> 32) & 0xf_ffff) as u32;
    let universe = ((id >> 52) & 0xf) as u32;
    let account_type = ((id >> 56) & 0xf) as u32;
    if universe.wrapping_sub(1) >= 10 {
        return false;
    }
    if account_type.wrapping_sub(1) >= 4 {
        return false;
    }
    if universe == 1 && !(account_id != 0 && instance < 5) {
        return false;
    }
    if universe == 7 && !(account_id != 0 && instance == 0) {
        return false;
    }
    if universe == 3 && account_id == 0 {
        return false;
    }
    true
}

/// Why a presented Steam auth ticket was rejected before any Steam backend
/// call. Every variant maps to the single stock wire text
/// [`INVALID_AUTH_TOKEN`] (`ApproveLogin` returns it for both the
/// finished-inline-false and the sync `CheckAuthToken`-false paths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteamTicketError {
    /// No `|` separator: stock `Find('|') == -1` in `InlineCheckAuthToken`.
    MissingSeparator,
    /// Left of `|` did not parse as a SteamID (`FUniqueNetIdSteamOrEOS::FromString`
    /// leaves `bIsSteam == false`).
    IdNotSteam,
    /// Left of `|` parsed but is not the claimed connection UniqueNetId
    /// (stock case-insensitive `ToString` compare in `InlineCheckAuthToken`).
    IdMismatch { token_id: u64, claimed_id: u64 },
    /// Left of `|` parsed and matched, but fails the stock SteamID validity block.
    InvalidSteamId(u64),
    /// Right of `|` is not even-length hex.
    MalformedHex,
    /// Decoded ticket exceeds the stock `0x800`-byte `AuthBlob` capacity.
    TicketTooLong,
}

impl SteamTicketError {
    /// Stable rejection reason sent to the client as `NMT_Failure`.
    pub fn reason(&self) -> &'static str {
        INVALID_AUTH_TOKEN
    }
}

/// Splits an `NMT_Login` `ClientResponse` the way stock
/// `AShooterGameSession::ApproveLogin` does: `FString::Split` on `"|||"`
/// (from-start), then repeatedly strips one leading `|` from the right part
/// while it starts with `|` and has length ≥ 1 char. Returns
/// `(auth_token, password_tail)`. When no `"|||"` is present the whole string
/// is the token and the tail is empty.
pub fn split_login_client_response(response: &str) -> (&str, &str) {
    match response.split_once("|||") {
        Some((token, rest)) => (token, rest.trim_start_matches('|')),
        None => (response, ""),
    }
}

/// Parses the inline auth token `ApproveLogin` hands to
/// `FOnlineSessionSteam::InlineCheckAuthToken` (its `param_1` is the
/// `ClientResponse` after `UWorld::NotifyControlMessage` rewrites it to
/// `"<PlayerId.ToString()>|<original ClientResponse>"`, then split at
/// `"|||"`): `<steamid>|<hex ticket>`.
///
/// Mirrors stock branch-for-branch: `|` required; left side must parse as a
/// SteamID (`FromString` sets `bIsSteam`) and string-equal the claimed
/// connection UniqueNetId; the SteamID must pass [`is_valid_steam_id`]; the
/// right side hex-decodes (`HexToBytes`) into at most
/// [`MAX_AUTH_TICKET_BYTES`] bytes. An empty ticket decodes to an empty blob
/// (stock then fails it at the Steam submission step, i.e. the verifier).
pub fn parse_auth_token(token: &str, claimed_id: u64) -> Result<(u64, Vec<u8>), SteamTicketError> {
    let Some((left, hex)) = token.split_once('|') else {
        return Err(SteamTicketError::MissingSeparator);
    };
    let token_id: u64 = left.trim().parse().map_err(|_| SteamTicketError::IdNotSteam)?;
    if token_id != claimed_id {
        return Err(SteamTicketError::IdMismatch {
            token_id,
            claimed_id,
        });
    }
    if !is_valid_steam_id(token_id) {
        return Err(SteamTicketError::InvalidSteamId(token_id));
    }
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SteamTicketError::MalformedHex);
    }
    if hex.len() / 2 > MAX_AUTH_TICKET_BYTES {
        return Err(SteamTicketError::TicketTooLong);
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    let mut i = 0;
    while i + 1 < raw.len() {
        let hi = (raw[i] as char).to_digit(16).ok_or(SteamTicketError::MalformedHex)?;
        let lo = (raw[i + 1] as char).to_digit(16).ok_or(SteamTicketError::MalformedHex)?;
        bytes.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Ok((token_id, bytes))
}

/// Verdict of a Steam ticket verification attempt, mirroring stock's
/// `InlineCheckAuthToken` out-params `(bFinished, bPassed)` plus the
/// no-backend case:
/// - `Approved`: inline finished-passed (or a cached `GSClientApprove_t`).
/// - `Denied`: finished-failed; login rejects with [`INVALID_AUTH_TOKEN`].
/// - `Pending`: submitted to Steam, awaiting the
///   `GSClientApprove_t`/`GSClientDeny_t` callback (stock parks the login in
///   `CurrentUsersTryingToAuthAndGetLoginLock` until GameMode Tick completes
///   it or the 120 s timeout fires).
/// - `Unavailable`: no Steam gameserver backend (headless/Windows/no
///   `libsteam_api`); fail-closed deny.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteamTicketVerdict {
    Approved,
    Denied,
    Pending,
    Unavailable,
}

/// Backend that decides whether a parsed Steam auth ticket admits the login.
/// Production wiring injects [`SteamMasterHandle`] on Linux (stock
/// `SendUserConnectAndAuthenticate` + callback completion); headless/tests
/// inject a static double. Implementations must be fail-closed: a ticket
/// shape alone never admits.
pub trait SteamTicketVerifier: Send + Sync + std::fmt::Debug {
    fn verify(&self, steam_id: u64, ticket: &[u8]) -> SteamTicketVerdict;
    /// Takes a completed async verdict for a previously `Pending` ticket
    /// (`Some(true)` approve / `Some(false)` deny), mirroring stock's
    /// `OnClientApprove`/`OnClientDeny` writing `bResult` into
    /// `PendingCheckAuthResults`. Default: never completes (pending logins
    /// then die by the stock 120 s Tick timeout).
    fn take_verdict(&self, _steam_id: u64) -> Option<bool> {
        None
    }
}

/// Fail-closed verifier used when no Steam backend is loaded.
#[derive(Clone, Debug, Default)]
pub struct UnavailableSteamTicketVerifier;

impl SteamTicketVerifier for UnavailableSteamTicketVerifier {
    fn verify(&self, _steam_id: u64, _ticket: &[u8]) -> SteamTicketVerdict {
        SteamTicketVerdict::Unavailable
    }
}

/// Shared live snapshot pushed by the server tick loop (`NetworkRuntime::sync_a2s`).
struct Shared {
    state: A2sState,
}

/// Cloneable handle owning the Steam master registration. The last clone's `Drop` stops the
/// callback thread, which runs the stock shutdown sequence (`EnableHeartbeats(false)`,
/// `LogOff` when logged on, `SteamGameServer_Shutdown`).
#[derive(Clone)]
pub struct SteamMasterHandle {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SteamMasterHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteamMasterHandle")
            .field("steam_id", &self.steam_id())
            .field("logged_on", &self.logged_on())
            .finish()
    }
}

struct Inner {
    shared: Arc<Mutex<Shared>>,
    steam_id: Arc<AtomicU64>,
    logged_on: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// `ISteamGameServer012` interface pointer (Linux only, `0` until
    /// `SteamGameServer_Init` succeeds). Kept so the ticket verifier can
    /// submit `SendUserConnectAndAuthenticate` from any thread after start.
    #[cfg(target_os = "linux")]
    gs_addr: std::sync::atomic::AtomicUsize,
    /// Pending async ticket verdicts by SteamID (`None` = submitted, awaiting
    /// the stock `GSClientApprove`/`Deny` callback; `Some(passed)` completed).
    auth_pending: Arc<Mutex<HashMap<u64, Option<bool>>>>,
    #[cfg(target_os = "linux")]
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}


impl Inner {
    fn new(state: &A2sState) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared { state: state.clone() })),
            steam_id: Arc::new(AtomicU64::new(0)),
            logged_on: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "linux")]
            gs_addr: std::sync::atomic::AtomicUsize::new(0),
            auth_pending: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(target_os = "linux")]
            thread: Mutex::new(None),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Inner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.thread.lock()
            && let Some(h) = slot.take() {
                let _ = h.join();
            }
    }
}

impl SteamMasterHandle {
    /// Starts Steam master registration for `state` on `query_port`.
    ///
    /// Returns `None` (clean fallback to the pure-Rust A2S responder) when: `query_port == 0`,
    /// `libsteam_api.so` is not found, `dlopen`/`dlsym` fails, or `SteamGameServer_Init`
    /// fails. **Callers must only call this after the standby handover gate has released** —
    /// a standby server must never steal the query port from the active server.
    #[cfg(target_os = "linux")]
    pub fn start(state: &A2sState, query_port: u16, content_dir: Option<&Path>) -> Option<Self> {
        use std::ffi::{CString, c_char, c_void};

        if query_port == 0 {
            return None;
        }
        let lib = find_libsteam_api(content_dir)?;
        let lib_dir = lib.parent()?.to_path_buf();
        ensure_steam_app_id_env();

        type FnInit = unsafe extern "C" fn(u32, u16, u16, u16, u32, *const c_char) -> bool;
        type FnGetGs = unsafe extern "C" fn() -> *mut c_void;
        type FnVoid = unsafe extern "C" fn();

        unsafe {
            // Preload `steamclient.so` (best effort) so the client library is resident; the
            // bare-name `dlopen("steamclient.so")` inside `libsteam_api` still needs
            // `LD_LIBRARY_PATH` at process start (see module docs / re-exec helper).
            if lib_dir.join("steamclient.so").is_file()
                && let Ok(p) = CString::new(lib_dir.join("steamclient.so").to_string_lossy().into_owned()) {
                    let _ = libc::dlopen(p.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
                }
            let lib_c = CString::new(lib.to_string_lossy().into_owned()).ok()?;
            let api = libc::dlopen(lib_c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
            if api.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| {
                let p = libc::dlsym(api, name.as_ptr());
                if p.is_null() { None } else { Some(p as usize) }
            };
            let init_addr = sym(c"SteamGameServer_Init")?;
            let get_gs_addr = sym(c"SteamGameServer")?;
            let run_addr = sym(c"SteamGameServer_RunCallbacks")?;
            let shutdown_addr = sym(c"SteamGameServer_Shutdown")?;

            let init: FnInit = std::mem::transmute(init_addr);
            let get_gs: FnGetGs = std::mem::transmute(get_gs_addr);
            let version = CString::new(SERVER_VERSION_STRING).ok()?;
            if !init(0, 0, state.game_port, query_port, AUTH_AND_SECURE, version.as_ptr()) {
                return None;
            }
            let gs = get_gs();
            if gs.is_null() {
                let shutdown: FnVoid = std::mem::transmute(shutdown_addr);
                shutdown();
                return None;
            }

            let inner = Inner::new(state);
            inner.gs_addr.store(gs as usize, Ordering::Release);

            // Stock pre-logon sequence (logon fn @0x3500160): ModDir, Product,
            // GameDescription, DedicatedServer, ServerName, LogOnAnonymous when not logged
            // on, SetHeartbeatInterval(-1), EnableHeartbeats(true), ForceHeartbeat().
            call_set_str(gs, SLOT_SET_MOD_DIR, MOD_DIR);
            call_set_str(gs, SLOT_SET_PRODUCT, PRODUCT);
            call_set_str(gs, SLOT_SET_GAME_DESCRIPTION, GAME_DESCRIPTION);
            call_set_bool(gs, SLOT_SET_DEDICATED_SERVER, true);
            call_set_str(gs, SLOT_SET_SERVER_NAME, &state.server_name);
            if !call_bool(gs, SLOT_B_LOGGED_ON) {
                call0(gs, SLOT_LOG_ON_ANONYMOUS);
            }
            call_set_i32(gs, SLOT_SET_HEARTBEAT_INTERVAL, STOCK_HEARTBEAT_INTERVAL);
            call_set_bool(gs, SLOT_ENABLE_HEARTBEATS, true);
            call0(gs, SLOT_FORCE_HEARTBEAT);

            let run_callbacks: usize = run_addr;
            let shutdown_fn: usize = shutdown_addr;
            let shared = Arc::clone(&inner.shared);
            let steam_id = Arc::clone(&inner.steam_id);
            let logged_on = Arc::clone(&inner.logged_on);
            let stop = Arc::clone(&inner.stop);
            let gs_addr = gs as usize;
            let handle = std::thread::spawn(move || {
                pump_loop(gs_addr, run_callbacks, shutdown_fn, shared, steam_id, logged_on, stop);
            });
            if let Ok(mut slot) = inner.thread.lock() {
                *slot = Some(handle);
            }
            Some(Self { inner: Arc::new(inner) })
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn start(_state: &A2sState, _query_port: u16, _content_dir: Option<&Path>) -> Option<Self> {
        None
    }

    /// `true` while this handle owns the query port (always true for a live handle:
    /// `start` only returns `Some` after `SteamGameServer_Init` succeeded on that port).
    pub fn owns_query_port(&self) -> bool {
        true
    }

    /// The real Valve-assigned gameserver Steam ID, or `0` until `BLoggedOn()` first reports
    /// true with a non-zero ID from `GetSteamID()`.
    pub fn steam_id(&self) -> u64 {
        self.inner.steam_id.load(Ordering::Acquire)
    }

    /// Whether Steam currently reports `BLoggedOn()`.
    pub fn logged_on(&self) -> bool {
        self.inner.logged_on.load(Ordering::Acquire)
    }

    /// Pushes the latest live snapshot (player count, rules, day time, mods). The pump
    /// thread re-publishes only when the effective rule table/metadata actually changed.
    pub fn update(&self, state: &A2sState) {
        if let Ok(mut guard) = self.inner.shared.lock() {
            guard.state = state.clone();
        }
    }
}

/// Production ticket verifier backed by the live `ISteamGameServer012`
/// interface (Linux), mirroring stock's two-step submission:
/// `InlineCheckAuthToken` first calls `EndAuthSession(steamID)` (slot 26,
/// discarding any prior pending result for that ID), stashes the decoded
/// ticket in `PendingCheckAuthResults`, and `FOnlineSessionSteam::Tick`
/// later calls `SendUserConnectAndAuthenticate(ticket, len, steamID)`
/// (slot 24) whose false return denies inline. A true return parks the
/// login until the `GSClientApprove_t`/`GSClientDeny_t` callbacks complete
/// it — those callbacks are registered by stock as C++ `CCallback` objects;
/// this Rust port has no callback registration yet, so submitted tickets
/// stay `Pending` and die by the stock 120 s GameMode-Tick timeout
/// (fail-closed, never admitted on shape alone). On non-Linux hosts there
/// is no gameserver backend: always `Unavailable`.
#[cfg(target_os = "linux")]
impl SteamTicketVerifier for SteamMasterHandle {
    fn verify(&self, steam_id: u64, ticket: &[u8]) -> SteamTicketVerdict {
        use std::ffi::c_void;
        if ticket.is_empty() {
            return SteamTicketVerdict::Denied;
        }
        let gs_addr = self.inner.gs_addr.load(Ordering::Acquire);
        if gs_addr == 0 {
            return SteamTicketVerdict::Unavailable;
        }
        if let Ok(mut pending) = self.inner.auth_pending.lock() {
            pending.insert(steam_id, None);
        }
        let gs = gs_addr as *mut c_void;
        unsafe {
            // Stock `InlineCheckAuthToken`: EndAuthSession(claimed SteamID)
            // before the new pending result is stashed.
            vcall::call_u64_arg(gs, SLOT_END_AUTH_SESSION, steam_id);
            let submitted = vcall::call_send_user_connect_and_authenticate(gs, ticket, steam_id);
            if !submitted {
                if let Ok(mut pending) = self.inner.auth_pending.lock() {
                    // Stock Tick: a failed submission completes the pending
                    // entry with `bResult = false` and triggers delegates.
                    pending.insert(steam_id, Some(false));
                }
                SteamTicketVerdict::Denied
            } else {
                SteamTicketVerdict::Pending
            }
        }
    }

    fn take_verdict(&self, steam_id: u64) -> Option<bool> {
        let mut pending = self.inner.auth_pending.lock().ok()?;
        match pending.get(&steam_id) {
            Some(Some(passed)) => {
                let passed = *passed;
                pending.remove(&steam_id);
                Some(passed)
            }
            _ => None,
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl SteamTicketVerifier for SteamMasterHandle {
    fn verify(&self, _steam_id: u64, _ticket: &[u8]) -> SteamTicketVerdict {
        SteamTicketVerdict::Unavailable
    }
}

#[cfg(target_os = "linux")]
mod vcall {
    use super::{SLOT_SEND_USER_CONNECT_AND_AUTHENTICATE, SLOT_SET_KEY_VALUE};
    use std::ffi::{CString, c_char, c_void};

    pub unsafe fn vfn<T>(gs: *mut c_void, slot: usize) -> Option<T> {
        unsafe {
            let vt = *(gs as *const *const usize);
            if vt.is_null() {
                return None;
            }
            let f = *vt.add(slot);
            (f != 0).then(|| std::mem::transmute_copy::<usize, T>(&f))
        }
    }

    pub unsafe fn call0(gs: *mut c_void, slot: usize) {
        unsafe {
            if let Some(f) = vfn::<unsafe extern "C" fn(*mut c_void)>(gs, slot) {
                f(gs);
            }
        }
    }

    pub unsafe fn call_bool(gs: *mut c_void, slot: usize) -> bool {
        unsafe {
            match vfn::<unsafe extern "C" fn(*mut c_void) -> bool>(gs, slot) {
                Some(f) => f(gs),
                None => false,
            }
        }
    }

    pub unsafe fn call_u64(gs: *mut c_void, slot: usize) -> u64 {
        unsafe {
            match vfn::<unsafe extern "C" fn(*mut c_void) -> u64>(gs, slot) {
                Some(f) => f(gs),
                None => 0,
            }
        }
    }

    /// `EndAuthSession(CSteamID)` — one `u64` SteamID64 argument, as called
    /// by stock `InlineCheckAuthToken` before stashing a fresh pending result.
    pub unsafe fn call_u64_arg(gs: *mut c_void, slot: usize, arg: u64) {
        unsafe {
            if let Some(f) = vfn::<unsafe extern "C" fn(*mut c_void, u64)>(gs, slot) {
                f(gs, arg);
            }
        }
    }

    /// `SendUserConnectAndAuthenticate(const void *pvTicket, int cbTicket,
    /// CSteamID steamIDUser) -> bool` — as called by stock's wrapper of the
    /// same name from `FOnlineSessionSteam::Tick` with the decoded
    /// `AuthBlob`, its length and the claimed SteamID; false denies inline.
    pub unsafe fn call_send_user_connect_and_authenticate(
        gs: *mut c_void,
        ticket: &[u8],
        steam_id: u64,
    ) -> bool {
        unsafe {
            match vfn::<unsafe extern "C" fn(*mut c_void, *const u8, i32, u64) -> bool>(
                gs,
                SLOT_SEND_USER_CONNECT_AND_AUTHENTICATE,
            ) {
                // `ticket` is non-empty here (caller denies empty first), so
                // the data pointer is valid for the call duration.
                Some(f) => f(gs, ticket.as_ptr(), ticket.len() as i32, steam_id),
                None => false,
            }
        }
    }

    pub unsafe fn call_set_str(gs: *mut c_void, slot: usize, value: &str) {
        unsafe {
            let clean: String = value.chars().filter(|&c| c != '\0').collect();
            if let (Some(f), Ok(c)) = (
                vfn::<unsafe extern "C" fn(*mut c_void, *const c_char)>(gs, slot),
                CString::new(clean),
            ) {
                f(gs, c.as_ptr());
            }
        }
    }

    pub unsafe fn call_set_bool(gs: *mut c_void, slot: usize, value: bool) {
        unsafe {
            if let Some(f) = vfn::<unsafe extern "C" fn(*mut c_void, bool)>(gs, slot) {
                f(gs, value);
            }
        }
    }

    pub unsafe fn call_set_i32(gs: *mut c_void, slot: usize, value: i32) {
        unsafe {
            if let Some(f) = vfn::<unsafe extern "C" fn(*mut c_void, i32)>(gs, slot) {
                f(gs, value);
            }
        }
    }

    pub unsafe fn call_set_key_value(gs: *mut c_void, key: &str, value: &str) {
        unsafe {
            let clean = |s: &str| s.chars().filter(|&c| c != '\0').collect::<String>();
            if let (Some(f), Ok(k), Ok(v)) = (
                vfn::<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char)>(gs, SLOT_SET_KEY_VALUE),
                CString::new(clean(key)),
                CString::new(clean(value)),
            ) {
                f(gs, k.as_ptr(), v.as_ptr());
            }
        }
    }
}

#[cfg(target_os = "linux")]
use vcall::{call0, call_bool, call_set_bool, call_set_i32, call_set_str, call_u64};

/// Publishes one full snapshot the way stock `UpdatePublishedSettings` does: scalars first,
/// then `SetGameData`, then `ClearAllKeyValues` + one `SetKeyValue` per rule.
#[cfg(target_os = "linux")]
unsafe fn apply_state(gs: *mut std::ffi::c_void, state: &A2sState, steam_id: u64) {
    unsafe {
        let display_name = match &state.ark_version {
            Some(v) if !v.is_empty() && !state.server_name.contains("(v") => {
                format!("{} - (v{v})", state.server_name)
            }
            _ => state.server_name.clone(),
        };
        let game_data = build_game_data(state, steam_id);
        call_set_i32(gs, SLOT_SET_MAX_PLAYER_COUNT, i32::from(state.max_players));
        call_set_i32(gs, SLOT_SET_BOT_PLAYER_COUNT, i32::from(state.bots));
        call_set_str(gs, SLOT_SET_SERVER_NAME, &display_name);
        call_set_str(gs, SLOT_SET_MAP_NAME, &state.map_name);
        call_set_bool(gs, SLOT_SET_PASSWORD_PROTECTED, state.password_protected);
        call_set_str(gs, SLOT_SET_GAME_TAGS, &game_data);
        call_set_str(gs, SLOT_SET_GAME_DATA, &game_data);
        call0(gs, SLOT_CLEAR_ALL_KEY_VALUES);
        for (k, v) in desired_rules(state, steam_id) {
            vcall::call_set_key_value(gs, &k, &v);
        }
    }
}

/// Effective publish signature: anything that changes what the master should show.
#[cfg(target_os = "linux")]
type PublishSig = (i32, i32, bool, String, String, u16, Vec<(String, String)>);
#[cfg(target_os = "linux")]
fn publish_signature(state: &A2sState, steam_id: u64) -> PublishSig {
    (
        i32::from(state.max_players),
        i32::from(state.bots),
        state.password_protected,
        state.server_name.clone(),
        state.map_name.clone(),
        state.game_port,
        desired_rules(state, steam_id),
    )
}

/// Dedicated callback thread: pumps `SteamGameServer_RunCallbacks()` every 50 ms, adopts the
/// real Steam ID once logged on, re-publishes changed snapshots, and runs the stock shutdown
/// sequence on exit.
#[cfg(target_os = "linux")]
fn pump_loop(
    gs_addr: usize,
    run_callbacks_addr: usize,
    shutdown_addr: usize,
    shared: Arc<Mutex<Shared>>,
    steam_id: Arc<AtomicU64>,
    logged_on: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    use std::ffi::c_void;
    let gs = gs_addr as *mut c_void;
    let run_callbacks: unsafe extern "C" fn() = unsafe { std::mem::transmute(run_callbacks_addr) };
    let mut last: Option<PublishSig> = None;
    let mut last_paused = false;
    while !stop.load(Ordering::Relaxed) {
        unsafe {
            run_callbacks();
            let on = call_bool(gs, SLOT_B_LOGGED_ON);
            logged_on.store(on, Ordering::Release);
            if on {
                // `BSecure` (slot 9, verified in libsteam_api's flat wrapper) reflects the
                // AuthenticationAndSecure mode passed to Init; read it so the slot stays
                // exercised on the live interface.
                let _secure = call_bool(gs, SLOT_B_SECURE);
                let id = call_u64(gs, SLOT_GET_STEAM_ID);
                if id != 0 && id != steam_id.load(Ordering::Acquire) {
                    steam_id.store(id, Ordering::Release);
                    last = None; // force re-publish with the real OWNINGID
                }
            }
            let snapshot = match shared.lock() {
                Ok(g) => g.state.clone(),
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(PUMP_INTERVAL_MS));
                    continue;
                }
            };
            // Pause Steam master heartbeats while handover hides the server. Note: Steam's
            // own direct UDP A2S socket on `query_port` stays bound until shutdown.
            if snapshot.paused != last_paused {
                call_set_bool(gs, SLOT_ENABLE_HEARTBEATS, !snapshot.paused);
                if !snapshot.paused {
                    call0(gs, SLOT_FORCE_HEARTBEAT);
                }
                last_paused = snapshot.paused;
            }
            let sid = steam_id.load(Ordering::Acquire);
            let sig = publish_signature(&snapshot, sid);
            if last.as_ref() != Some(&sig) {
                apply_state(gs, &snapshot, sid);
                last = Some(sig);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(PUMP_INTERVAL_MS));
    }
    // Stock shutdown sequence (cancel fn @0x3501190 + libsteam `SteamGameServer_Shutdown`):
    // heartbeats off, LogOff when logged on, then the flat-API shutdown.
    unsafe {
        call_set_bool(gs, SLOT_ENABLE_HEARTBEATS, false);
        if call_bool(gs, SLOT_B_LOGGED_ON) {
            call0(gs, SLOT_LOG_OFF);
        }
        let shutdown: unsafe extern "C" fn() = std::mem::transmute(shutdown_addr);
        shutdown();
    }
}

/// Re-execs the current process once with `LD_LIBRARY_PATH` prepended by `lib`'s directory so
/// `libsteam_api.so`'s internal bare-name `dlopen("steamclient.so")` succeeds (measured on
/// the game host: runtime `setenv` alone does not affect glibc's startup-cached search path, and
/// `steamclient.so` has no SONAME for a full-path preload to match). Guarded by
/// `OPENARK_STEAM_REEXEC=1`; a no-op when the directory is already on `LD_LIBRARY_PATH`.
/// Returns `true` only if `execve` returned (failure) — on success the process image is
/// replaced and this never returns to the caller.
#[cfg(target_os = "linux")]
pub fn ensure_loader_path_reexec(lib: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if std::env::var_os("OPENARK_STEAM_REEXEC").is_some() {
        return false;
    }
    let Some(dir) = lib.parent() else {
        return false;
    };
    let dir_s = dir.to_string_lossy().into_owned();
    let current = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
    if current.split(':').any(|p| p == dir_s) {
        return false;
    }
    let exe = match std::fs::read_link("/proc/self/exe") {
        Ok(p) => p,
        Err(_) => return false,
    };
    let exe_c = match CString::new(exe.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let argv_os: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let mut argv: Vec<*const std::ffi::c_char> = Vec::with_capacity(argv_os.len() + 1);
    let argv_storage: Vec<CString> = argv_os
        .iter()
        .map(|a| CString::new(a.as_os_str().as_bytes()).unwrap_or_default())
        .collect();
    for a in &argv_storage {
        argv.push(a.as_ptr());
    }
    argv.push(std::ptr::null());
    let new_ld = if current.is_empty() {
        dir_s.clone()
    } else {
        format!("{dir_s}:{current}")
    };
    let mut env_storage: Vec<CString> = Vec::new();
    let mut seen_ld = false;
    for (k, v) in std::env::vars_os() {
        if k == "LD_LIBRARY_PATH" {
            seen_ld = true;
            if let Ok(c) = CString::new(format!("LD_LIBRARY_PATH={new_ld}")) {
                env_storage.push(c);
            }
        } else if k != "OPENARK_STEAM_REEXEC" {
            let mut line = k.as_os_str().as_bytes().to_vec();
            line.push(b'=');
            line.extend_from_slice(v.as_os_str().as_bytes());
            if let Ok(c) = CString::new(line) {
                env_storage.push(c);
            }
        }
    }
    if !seen_ld
        && let Ok(c) = CString::new(format!("LD_LIBRARY_PATH={new_ld}")) {
            env_storage.push(c);
        }
    if let Ok(c) = CString::new("OPENARK_STEAM_REEXEC=1") {
        env_storage.push(c);
    }
    let mut envp: Vec<*const std::ffi::c_char> = env_storage.iter().map(|c| c.as_ptr()).collect();
    envp.push(std::ptr::null());
    unsafe {
        libc::execve(exe_c.as_ptr(), argv.as_ptr(), envp.as_ptr());
    }
    true
}

#[cfg(not(target_os = "linux"))]
pub fn ensure_loader_path_reexec(_lib: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2s::parse_a2s_info;

    #[test]
    fn vtable_slots_match_verified_offsets() {
        // Every offset below is the byte offset measured in ShooterGameServer call sites,
        // libsteam_api.so wrappers, and the steamclient.so runtime vtable dump (module docs).
        assert_eq!(SLOT_SET_PRODUCT * 8, 0x08);
        assert_eq!(SLOT_SET_GAME_DESCRIPTION * 8, 0x10);
        assert_eq!(SLOT_SET_MOD_DIR * 8, 0x18);
        assert_eq!(SLOT_SET_DEDICATED_SERVER * 8, 0x20);
        assert_eq!(SLOT_LOG_ON_ANONYMOUS * 8, 0x30);
        assert_eq!(SLOT_LOG_OFF * 8, 0x38);
        assert_eq!(SLOT_B_LOGGED_ON * 8, 0x40);
        assert_eq!(SLOT_B_SECURE * 8, 0x48);
        assert_eq!(SLOT_GET_STEAM_ID * 8, 0x50);
        assert_eq!(SLOT_SET_MAX_PLAYER_COUNT * 8, 0x60);
        assert_eq!(SLOT_SET_BOT_PLAYER_COUNT * 8, 0x68);
        assert_eq!(SLOT_SET_SERVER_NAME * 8, 0x70);
        assert_eq!(SLOT_SET_MAP_NAME * 8, 0x78);
        assert_eq!(SLOT_SET_PASSWORD_PROTECTED * 8, 0x80);
        assert_eq!(SLOT_CLEAR_ALL_KEY_VALUES * 8, 0x98);
        assert_eq!(SLOT_SET_KEY_VALUE * 8, 0xa0);
        assert_eq!(SLOT_SET_GAME_DATA * 8, 0xb0);
        assert_eq!(SLOT_ENABLE_HEARTBEATS * 8, 0x138);
        assert_eq!(SLOT_SET_HEARTBEAT_INTERVAL * 8, 0x140);
        assert_eq!(SLOT_FORCE_HEARTBEAT * 8, 0x148);
        // Cross-check against the repo's previously verified constants.
        assert_eq!(SLOT_B_LOGGED_ON, 8); // ark-server-abi B_LOGGED_ON_SLOT
        assert_eq!(SLOT_GET_STEAM_ID, 10); // ark-server-abi GET_STEAM_ID_SLOT
        assert_eq!(SLOT_CLEAR_ALL_KEY_VALUES, 19); // offsets.rs STEAM_CLEAR_ALL_KEY_VALUES_SLOT
        assert_eq!(SLOT_SET_KEY_VALUE, 20); // offsets.rs STEAM_SET_KEY_VALUE_SLOT
    }

    #[test]
    fn fallback_when_query_port_zero() {
        // Deterministic on every host (even the game host, where the lib exists): no query port,
        // no registration — the A2S responder keeps working unchanged.
        let state = A2sState::default();
        assert!(SteamMasterHandle::start(&state, 0, None).is_none());
    }

    #[test]
    fn fallback_when_lib_missing_via_env() {
        // `$STEAM_API_LIB` set-but-missing must fail closed (no fall-through to the default
        // path that exists on the game host).
        let prev = std::env::var_os("STEAM_API_LIB");
        let state = A2sState::default();
        unsafe {
            std::env::set_var("STEAM_API_LIB", "/nonexistent-openark-dir/libsteam_api.so");
        }
        let found = find_libsteam_api(None);
        let started = SteamMasterHandle::start(&state, 27093, None);
        match prev {
            Some(v) => unsafe { std::env::set_var("STEAM_API_LIB", v) },
            None => unsafe { std::env::remove_var("STEAM_API_LIB") },
        }
        assert!(found.is_none());
        assert!(started.is_none());
    }

    #[test]
    fn find_libsteam_api_missing_content_dir_falls_back_only_if_default_exists() {
        // With a bogus content dir and no env override, the result is whatever the host has
        // at the default path — on CI (no /srv/ark) that is `None`.
        if let Some(found) = find_libsteam_api(Some(Path::new("/nonexistent-openark-content"))) {
            assert!(found.is_file());
        }
    }

    #[test]
    fn build_game_data_matches_a2s_keywords_format() {
        let mut state = A2sState::stock_ark("My Server", "TheIsland", 7777, 111);
        state.players = vec![
            crate::a2s::A2sPlayer { name: "a".into(), score: 0, duration_secs: 1.0 },
            crate::a2s::A2sPlayer { name: "b".into(), score: 0, duration_secs: 2.0 },
        ];
        // Placeholder ID path (steam_id == 0 -> state.server_steam_id).
        assert_eq!(
            build_game_data(&state, 0),
            ",OWNINGID:111,OWNINGNAME:111,NUMOPENPUBCONN:68,P2PADDR:111,P2PPORT:7777,LEGACY_i:0"
        );
        // Real Valve ID path overrides every ID slot.
        assert_eq!(
            build_game_data(&state, 90_299_628_800_000_001),
            ",OWNINGID:90299628800000001,OWNINGNAME:90299628800000001,NUMOPENPUBCONN:68,P2PADDR:90299628800000001,P2PPORT:7777,LEGACY_i:0"
        );
        // Parity with the A2S_INFO EDF keywords `encode_info` emits for the same state.
        let info = parse_a2s_info(&state.encode_info()).expect("A2S_INFO parses");
        assert_eq!(info.keywords.as_deref(), Some(build_game_data(&state, 0).as_str()));
    }

    #[test]
    fn desired_rules_substitute_real_steam_id() {
        let state = A2sState::stock_ark("S", "TheIsland", 7777, 111);
        let rules = desired_rules(&state, 222);
        let get = |k: &str| rules.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.clone());
        assert_eq!(get("OWNINGID").as_deref(), Some("222"));
        assert_eq!(get("OWNINGNAME").as_deref(), Some("222"));
        assert_eq!(get("P2PADDR").as_deref(), Some("222"));
        // Placeholder path keeps build_rules' own IDs.
        let rules0 = desired_rules(&state, 0);
        assert_eq!(
            rules0.iter().find(|(k, _)| k == "OWNINGID").map(|(_, v)| v.as_str()),
            Some("111")
        );
        // And the full table still equals build_rules apart from the ID substitution.
        assert_eq!(rules.len(), state.build_rules().len());
    }

    #[test]
    fn auth_token_parsing_matches_stock_inline_check() {
        // Real individual-account SteamID64 shape: universe=1, type=1,
        // instance=1, account != 0.
        let claimed: u64 = 76561198000000101;
        assert!(is_valid_steam_id(claimed));
        let ticket_hex = "ab".repeat(64);

        // Stock token shape `<steamid>|<hex>` parses and decodes.
        let (id, bytes) = parse_auth_token(&format!("{claimed}|{ticket_hex}"), claimed).unwrap();
        assert_eq!(id, claimed);
        assert_eq!(bytes.len(), 64);
        assert!(bytes.iter().all(|&b| b == 0xab));

        // Stock `Find('|') == -1` and bare-hex shapes reject (no separator).
        assert_eq!(
            parse_auth_token(&ticket_hex, claimed),
            Err(SteamTicketError::MissingSeparator)
        );
        assert_eq!(parse_auth_token("", claimed), Err(SteamTicketError::MissingSeparator));
        assert_eq!(parse_auth_token("OK", claimed), Err(SteamTicketError::MissingSeparator));

        // `FromString` failure (`bIsSteam == false`) rejects.
        assert_eq!(
            parse_auth_token(&format!("notanumber|{ticket_hex}"), claimed),
            Err(SteamTicketError::IdNotSteam)
        );

        // Left-of-`|` ID must equal the claimed connection UniqueNetId
        // (stock case-insensitive ToString compare).
        assert_eq!(
            parse_auth_token(&format!("76561198000000999|{ticket_hex}"), claimed),
            Err(SteamTicketError::IdMismatch {
                token_id: 76561198000000999,
                claimed_id: claimed,
            })
        );

        // SteamID validity block: universe 0 / type 0 / account 0 reject even
        // when the ID matches the claim.
        for bad in [0u64, 12345, claimed & !(0xf_u64 << 52), claimed & !0xffff_ffffu64] {
            assert!(
                matches!(parse_auth_token(&format!("{bad}|{ticket_hex}"), bad), Err(SteamTicketError::InvalidSteamId(_))),
                "id {bad} must fail the validity block"
            );
        }

        // Non-hex / odd-length ticket segments reject; every parse error
        // carries the single stock wire text.
        assert_eq!(
            parse_auth_token(&format!("{claimed}|{}", "zz".repeat(64)), claimed),
            Err(SteamTicketError::MalformedHex)
        );
        assert_eq!(
            parse_auth_token(&format!("{claimed}|abc"), claimed),
            Err(SteamTicketError::MalformedHex)
        );
        assert_eq!(SteamTicketError::MissingSeparator.reason(), INVALID_AUTH_TOKEN);

        // Empty ticket decodes to an empty blob (verifier denies it later,
        // exactly like stock's failed submission).
        assert_eq!(parse_auth_token(&format!("{claimed}|"), claimed), Ok((claimed, Vec::new())));

        // ApproveLogin split: token at "|||", password tail with leading
        // '|'s stripped (stock while-loop).
        let rewritten = format!("{claimed}|{ticket_hex}|||secretpw");
        let (token, pw) = split_login_client_response(&rewritten);
        assert_eq!(token, format!("{claimed}|{ticket_hex}"));
        assert_eq!(pw, "secretpw");
        assert_eq!(split_login_client_response("tok||||pw"), ("tok", "pw"));
        assert_eq!(split_login_client_response("tok"), ("tok", ""));
        assert_eq!(split_login_client_response("tok|||"), ("tok", ""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn steam_app_id_env_is_set_when_absent() {
        let prev = std::env::var_os("SteamAppId");
        unsafe {
            std::env::remove_var("SteamAppId");
        }
        ensure_steam_app_id_env();
        let got = std::env::var("SteamAppId").expect("SteamAppId set");
        match prev {
            Some(v) => unsafe { std::env::set_var("SteamAppId", v) },
            None => unsafe { std::env::remove_var("SteamAppId") },
        }
        assert_eq!(got, "346110");
    }

    /// LIVE PROOF (manual, game host only): registers on scratch ports `7893/27093`, waits for
    /// `BLoggedOn()` + a real `GetSteamID()`, verifies direct UDP A2S_INFO/A2S_RULES on
    /// `127.0.0.1:27093`, polls Valve's `GetServersAtAddress` until listed, then shuts down
    /// cleanly and proves the query port is bindable again.
    ///
    /// Run with the loader path set at exec time (required — see module docs):
    /// `OPENARK_LIVE_PUBLIC_IP=<this-host-ipv4> LD_LIBRARY_PATH=/srv/ark/server/ShooterGame/Binaries/Linux cargo test -p ark-server-net live_steam_master_registers_on_scratch_port -- --ignored --nocapture`
    #[test]
    #[ignore = "live Steam master registration on scratch ports; run manually on the game host"]
    fn live_steam_master_registers_on_scratch_port() {
        use crate::a2s::{parse_a2s_rules, SINGLE_HEADER};
        use std::net::UdpSocket;
        use std::time::{Duration, Instant};

        let state = A2sState::stock_ark("OpenARK Live Proof", "TheIsland", 7893, 1);
        let handle = SteamMasterHandle::start(&state, 27093, None)
            .expect("SteamMasterHandle::start on scratch ports (needs LD_LIBRARY_PATH, see doc comment)");
        assert!(handle.owns_query_port());

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && handle.steam_id() == 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        let real_id = handle.steam_id();
        println!("live: logged_on={} steam_id={real_id}", handle.logged_on());
        assert!(handle.logged_on(), "BLoggedOn() must become true within 20s");
        assert_ne!(real_id, 0, "GetSteamID() must be non-zero once logged on");

        // Direct UDP A2S_INFO on the Steam-owned query port.
        let sock = UdpSocket::bind("127.0.0.1:0").expect("client socket");
        sock.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut req = Vec::new();
        req.extend_from_slice(&SINGLE_HEADER);
        req.extend_from_slice(b"TSource Engine Query\0");
        sock.send_to(&req, "127.0.0.1:27093").expect("send A2S_INFO");
        let mut buf = [0u8; 4096];
        let (n, _) = sock.recv_from(&mut buf).expect("recv A2S_INFO reply on 27093");
        let info = parse_a2s_info(&buf[..n]).expect("parse A2S_INFO reply");
        println!("live: A2S_INFO name={:?} map={:?} players={}/{} steam_id={:?}", info.server_name, info.map_name, info.players, info.max_players, info.server_steam_id);
        assert_eq!(info.map_name, "TheIsland");
        assert!(info.server_name.contains("OpenARK Live Proof"), "name: {}", info.server_name);

        // Direct UDP A2S_RULES (challenge flow), OWNINGID must be the real Valve ID.
        sock.send_to(&[0xff, 0xff, 0xff, 0xff, b'V', 0xff, 0xff, 0xff, 0xff], "127.0.0.1:27093")
            .expect("send A2S_RULES");
        let (mut n, _) = sock.recv_from(&mut buf).expect("recv A2S_RULES reply/challenge");
        // Steam's own responder answers A2S_RULES directly ('E') without a challenge round
        // trip (measured live); accept the challenge flow too for robustness.
        if buf[4] == b'A' {
            let token = i32::from_le_bytes(buf[5..9].try_into().expect("token"));
            let mut req = Vec::new();
            req.extend_from_slice(&SINGLE_HEADER);
            req.push(b'V');
            req.extend_from_slice(&token.to_le_bytes());
            sock.send_to(&req, "127.0.0.1:27093").expect("send A2S_RULES with token");
            (n, _) = sock.recv_from(&mut buf).expect("recv A2S_RULES reply");
        }
        assert_eq!(buf[4], b'E', "expected A2S_RULES reply");
        let rules = parse_a2s_rules(&buf[..n]).expect("parse A2S_RULES reply");
        let owning = rules.iter().find(|(k, _)| k == "OWNINGID").map(|(_, v)| v.clone());
        println!("live: A2S_RULES count={} OWNINGID={owning:?}", rules.len());
        assert_eq!(owning.as_deref(), Some(real_id.to_string().as_str()));

        // Valve master listing (poll: propagation can lag logon by tens of seconds). Uses
        // the host `curl` for TLS (this crate has no TLS dependency).
        let ip = std::env::var("OPENARK_LIVE_PUBLIC_IP").expect("set OPENARK_LIVE_PUBLIC_IP to this host's public IPv4");
        let addr = format!("{ip}:27093");
        let url = format!("https://api.steampowered.com/ISteamApps/GetServersAtAddress/v1/?addr={addr}");
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut listed = false;
        loop {
            match std::process::Command::new("curl").args(["-sk", "-m", "10", &url]).output() {
                Ok(out) => {
                    let body = String::from_utf8_lossy(&out.stdout).into_owned();
                    if body.contains(&format!("\"addr\":\"{addr}\"")) {
                        listed = true;
                        println!("live: GetServersAtAddress listed=true body_snippet={}", &body[..body.len().min(300)]);
                        break;
                    }
                    println!("live: GetServersAtAddress not listed yet (curl exit {:?}, body {} bytes)", out.status.code(), body.len());
                }
                Err(e) => println!("live: curl failed: {e}"),
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        assert!(listed, "Valve master must list {addr} within 90s of logon");

        drop(handle);
        // Clean shutdown: the Steam-owned query socket must be released.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match UdpSocket::bind("127.0.0.1:27093") {
                Ok(_) => break,
                Err(e) if Instant::now() < deadline => {
                    println!("live: query port still held ({e}), retrying");
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => panic!("query port 27093 not released after shutdown: {e}"),
            }
        }
        println!("live: clean shutdown ok, query port 27093 bindable again");
    }
}
