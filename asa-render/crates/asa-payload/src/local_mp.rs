// local_mp.rs — Opt-in (`ASA_ALLOW_LOCAL_MP=1`) local direct-IP multiplayer compatibility & handshake telemetry.
//
// Enables ARK `98.15` slim client <-> `98.28` Wave 9 dedicated server direct LAN/loopback join while
// logging exact `NMT_*` control messages, `FNetworkVersion::IsNetworkCompatible` version hashes,
// `AShooterGameMode::PreLogin` errors, and `PostLogin` player join / spawn telemetry.
// Disabled by default (zero patches unless `ASA_ALLOW_LOCAL_MP=1`).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use asa_abi::{funcs, hooks, HostApi};
use asa_sdk::classes::{PrimitiveComponent, ShooterCharacter, ShooterPlayerController};
use asa_sdk::FVector;

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(ShooterPlayerController::PAWN == 0x04D8);
const _: () = assert!(ShooterCharacter::ROOT_COMPONENT == 0x03A8);
const _: () = assert!(PrimitiveComponent::RELATIVE_LOCATION == 0x0180);
const _: () = assert!(std::mem::size_of::<FVector>() == 24);

use crate::mem_fixes::is_range_readable;
use crate::{host, log};

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);

static ORIG_NOTIFY_CTRL: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRELOGIN: AtomicUsize = AtomicUsize::new(0);
static ORIG_POSTLOGIN: AtomicUsize = AtomicUsize::new(0);

static STAT_COMPAT_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_COMPAT_MISMATCHES: AtomicU64 = AtomicU64::new(0);
static STAT_CTRL_MSGS: AtomicU64 = AtomicU64::new(0);
static STAT_PRELOGINS: AtomicU64 = AtomicU64::new(0);
static STAT_POSTLOGINS: AtomicU64 = AtomicU64::new(0);
static LAST_PLAYER_CONTROLLER: AtomicUsize = AtomicUsize::new(0);
static LAST_FLUSH_TICKS: AtomicU64 = AtomicU64::new(0);
static LAST_FLUSH_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn is_local_mp_enabled(env_val: Option<&str>) -> bool {
    matches!(env_val, Some("1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Pure classifier mapping UE 5.8 `NMT_*` control channel message IDs to human-readable names.
pub fn nmt_message_name(msg_type: u8) -> &'static str {
    match msg_type {
        0 => "NMT_Hello",
        1 => "NMT_Welcome",
        2 => "NMT_Upgrade",
        3 => "NMT_Challenge",
        4 => "NMT_Netspeed",
        5 => "NMT_Login",
        6 => "NMT_Failure",
        9 => "NMT_Join",
        10 => "NMT_JoinSplit",
        12 => "NMT_Skip",
        13 => "NMT_Abort",
        15 => "NMT_PCSwap",
        16 => "NMT_ActorChannelFailure",
        17 => "NMT_DebugText",
        18 => "NMT_NetGUIDAssign",
        19 => "NMT_SecurityViolation",
        20 => "NMT_GameSpecific",
        21 => "NMT_EncryptionAck",
        22 => "NMT_DestructionInfo",
        23 => "NMT_BeaconJoin",
        24 => "NMT_BeaconAssignGUID",
        25 => "NMT_BeaconNetGUIDAck",
        26 => "NMT_BeaconNetGUIDAckNoExport",
        27 => "NMT_BeaconWelcome",
        28 => "NMT_BeaconFailure",
        29 => "NMT_JoinNoPawn",
        30 => "NMT_JoinNoPawnSplit",
        _ => "NMT_Unknown",
    }
}

/// Pure decision helper for `FNetworkVersion::IsNetworkCompatible`.
#[inline]
pub fn eval_compat_override(local_ver: u32, remote_ver: u32, allow_local_mp: bool) -> (bool, bool) {
    let exact_match = local_ver == remote_ver;
    (exact_match || allow_local_mp, exact_match)
}

/// Build the full-length patch for `EOS_IP_CONN_SKIP_CLOSE` (`75 08` -> `EB 08`, preserving trailing bytes).
pub fn eos_close_patch_bytes() -> [u8; 10] {
    let mut out = [0u8; 10];
    out.copy_from_slice(hooks::EOS_IP_CONN_SKIP_CLOSE.expected_bytes);
    out[0] = 0xEB;
    out[1] = 0x08;
    out
}

/// Build the full-length patch for `EOS_AUTH_SKIP_MISSING_UID` (`75 0B` -> `90 90`, preserving trailing bytes).
pub fn eos_auth_patch_bytes() -> [u8; 11] {
    let mut out = [0u8; 11];
    out.copy_from_slice(hooks::EOS_AUTH_SKIP_MISSING_UID.expected_bytes);
    out[0] = 0x90;
    out[1] = 0x90;
    out
}

/// Build the 6-byte `mov eax, <minor>; ret` machine-code patch for `GetMinorVersion` (`0x0146D2D0`).
pub fn minor_version_patch_bytes(target_minor: u32) -> [u8; 6] {
    let le = target_minor.to_le_bytes();
    [0xB8, le[0], le[1], le[2], le[3], 0xC3]
}

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

/// Safely read a UE `FString` (`TArray<u16>`: `{ ptr: *const u16, num: i32, max: i32 }`).
unsafe fn read_fstring_lossy(fstr_ptr: usize) -> String {
    if !valid_ptr(fstr_ptr) || !is_range_readable(fstr_ptr, 16) {
        return String::new();
    }
    let data = unsafe { *(fstr_ptr as *const usize) };
    let num = unsafe { *((fstr_ptr + 8) as *const i32) };
    if data == 0 || num <= 1 || num > 4096 {
        return String::new();
    }
    let chars = (num as usize).saturating_sub(1);
    if !is_range_readable(data, chars * 2) {
        return String::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(data as *const u16, chars) };
    String::from_utf16_lossy(slice)
}

type FnNotifyControlMessage =
    unsafe extern "C" fn(world_notify: usize, conn: usize, msg_type: u8, bunch: usize);
type FnPreLogin = unsafe extern "C" fn(
    gm: usize,
    options: usize,
    address: usize,
    unique_id: usize,
    error_msg: usize,
);
type FnPostLogin = unsafe extern "C" fn(gm: usize, new_player: usize);
type FnGetCustomListOwner = unsafe extern "C" fn(actor: usize) -> usize;
type FnGetNumCustomActors = unsafe extern "C" fn(owner: usize, list_type: u32) -> i32;

unsafe extern "C" fn hook_is_network_compatible(local_ver: u32, remote_ver: u32) -> u8 {
    let n = STAT_COMPAT_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    let (allowed, exact) = eval_compat_override(local_ver, remote_ver, true);
    if !exact {
        STAT_COMPAT_MISMATCHES.fetch_add(1, Ordering::Relaxed);
    }
    if n <= 32 || !exact {
        log(&format!(
            "LOCAL_MP IsNetworkCompatible #{n}: local=0x{local_ver:08X} remote=0x{remote_ver:08X} exact={exact} -> allow={allowed}"
        ));
    }
    u8::from(allowed)
}

unsafe extern "C" fn hook_notify_control_message(
    world_notify: usize,
    conn: usize,
    msg_type: u8,
    bunch: usize,
) {
    let n = STAT_CTRL_MSGS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 64 {
        let name = nmt_message_name(msg_type);
        log(&format!(
            "LOCAL_MP NotifyControlMessage #{n}: conn=0x{conn:X} msg={msg_type}({name})"
        ));
    }
    let orig: FnNotifyControlMessage =
        unsafe { std::mem::transmute(ORIG_NOTIFY_CTRL.load(Ordering::Acquire)) };
    unsafe { orig(world_notify, conn, msg_type, bunch) };
}

unsafe extern "C" fn hook_prelogin(
    gm: usize,
    options: usize,
    address: usize,
    unique_id: usize,
    error_msg: usize,
) {
    let n = STAT_PRELOGINS.fetch_add(1, Ordering::Relaxed) + 1;
    let addr_str = unsafe { read_fstring_lossy(address) };
    let opts_str = unsafe { read_fstring_lossy(options) };
    let orig: FnPreLogin = unsafe { std::mem::transmute(ORIG_PRELOGIN.load(Ordering::Acquire)) };
    unsafe { orig(gm, options, address, unique_id, error_msg) };
    let err_str = unsafe { read_fstring_lossy(error_msg) };
    let opts_preview: String = opts_str.chars().take(160).collect();
    log(&format!(
        "LOCAL_MP PreLogin #{n}: addr=\"{addr_str}\" err=\"{err_str}\" opts=\"{opts_preview}\""
    ));
}

unsafe extern "C" fn hook_postlogin(gm: usize, new_player: usize) {
    let n = STAT_POSTLOGINS.fetch_add(1, Ordering::Relaxed) + 1;
    let orig: FnPostLogin = unsafe { std::mem::transmute(ORIG_POSTLOGIN.load(Ordering::Acquire)) };
    unsafe { orig(gm, new_player) };
    if valid_ptr(new_player) {
        LAST_PLAYER_CONTROLLER.store(new_player, Ordering::Release);
    }

    let mut num_players = -1i32;
    let base = EXE_BASE.load(Ordering::Acquire);
    if base != 0 && valid_ptr(gm) {
        let get_owner: FnGetCustomListOwner =
            unsafe { std::mem::transmute(base + funcs::ACTOR_GET_CUSTOM_LIST_OWNER as usize) };
        let owner = unsafe { get_owner(gm) };
        if valid_ptr(owner) {
            let get_num: FnGetNumCustomActors =
                unsafe { std::mem::transmute(base + funcs::GET_NUM_CUSTOM_ACTORS as usize) };
            num_players = unsafe { get_num(owner, 8) };
        }
    }
    log(&format!(
        "LOCAL_MP PostLogin #{n}: new_player=0x{new_player:X} NumPlayers={num_players}"
    ));
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let env_val = std::env::var("ASA_ALLOW_LOCAL_MP").ok();
    if !is_local_mp_enabled(env_val.as_deref()) {
        ENABLED.store(false, Ordering::Release);
        return;
    }

    let compat_spec = hooks::IS_NETWORK_COMPATIBLE;
    let rc_compat = unsafe {
        (h.hook_replace)(
            h.exe_base + compat_spec.rva as usize,
            compat_spec.expected_bytes.as_ptr(),
            compat_spec.expected_bytes.len(),
            hook_is_network_compatible as *const () as usize,
        )
    };

    let ctrl_spec = hooks::WORLD_NOTIFY_CONTROL_MESSAGE;
    let rc_ctrl = unsafe {
        (h.hook_detour)(
            h.exe_base + ctrl_spec.rva as usize,
            ctrl_spec.expected_bytes.as_ptr(),
            ctrl_spec.expected_bytes.len(),
            hook_notify_control_message as *const () as usize,
            &ORIG_NOTIFY_CTRL,
        )
    };

    let pre_spec = hooks::SHOOTER_GAMEMODE_PRELOGIN;
    let rc_pre = unsafe {
        (h.hook_detour)(
            h.exe_base + pre_spec.rva as usize,
            pre_spec.expected_bytes.as_ptr(),
            pre_spec.expected_bytes.len(),
            hook_prelogin as *const () as usize,
            &ORIG_PRELOGIN,
        )
    };

    let post_spec = hooks::SHOOTER_GAMEMODE_POSTLOGIN;
    let rc_post = unsafe {
        (h.hook_detour)(
            h.exe_base + post_spec.rva as usize,
            post_spec.expected_bytes.as_ptr(),
            post_spec.expected_bytes.len(),
            hook_postlogin as *const () as usize,
            &ORIG_POSTLOGIN,
        )
    };

    let eos_close_spec = hooks::EOS_IP_CONN_SKIP_CLOSE;
    let eos_close_patch = eos_close_patch_bytes();
    let rc_eos_close = unsafe {
        (h.patch_bytes_once)(
            h.exe_base + eos_close_spec.rva as usize,
            eos_close_spec.expected_bytes.as_ptr(),
            eos_close_spec.expected_bytes.len(),
            eos_close_patch.as_ptr(),
            eos_close_patch.len(),
        )
    };

    let eos_auth_spec = hooks::EOS_AUTH_SKIP_MISSING_UID;
    let eos_auth_patch = eos_auth_patch_bytes();
    let rc_eos_auth = unsafe {
        (h.patch_bytes_once)(
            h.exe_base + eos_auth_spec.rva as usize,
            eos_auth_spec.expected_bytes.as_ptr(),
            eos_auth_spec.expected_bytes.len(),
            eos_auth_patch.as_ptr(),
            eos_auth_patch.len(),
        )
    };

    let mut rc_minor = 99;
    let mut minor_override = None;
    if let Ok(minor_str) = std::env::var("ASA_LOCAL_MP_MINOR") {
        if let Ok(minor_val) = minor_str.trim().parse::<u32>() {
            let patch = minor_version_patch_bytes(minor_val);
            let mspec = hooks::GET_MINOR_VERSION;
            rc_minor = unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + mspec.rva as usize,
                    mspec.expected_bytes.as_ptr(),
                    mspec.expected_bytes.len(),
                    patch.as_ptr(),
                    patch.len(),
                )
            };
            minor_override = Some(minor_val);
        }
    }

    ENABLED.store(rc_compat == 0, Ordering::Release);
    log(&format!(
        "local_mp installed (ASA_ALLOW_LOCAL_MP=1): IsCompat={rc_compat} NotifyCtrl={rc_ctrl} PreLogin={rc_pre} PostLogin={rc_post} EosClose={rc_eos_close} EosAuth={rc_eos_auth} MinorOverride={minor_override:?}(rc={rc_minor})"
    ));
}

/// Safely read live player Pawn world position `(X, Y, Z)` in cm via compile-checked `asa-sdk` accessors:
/// `ShooterPlayerController::pawn` -> `ShooterCharacter::root_component` -> `PrimitiveComponent::relative_location`.
unsafe fn read_player_pos(pc: usize) -> Option<(usize, f64, f64, f64)> {
    if !valid_ptr(pc) || !is_range_readable(pc + ShooterPlayerController::PAWN, 8) {
        return None;
    }
    let pawn = unsafe { ShooterPlayerController::pawn(pc as *const u8)? } as usize;
    if !valid_ptr(pawn) || !is_range_readable(pawn + ShooterCharacter::ROOT_COMPONENT, 8) {
        return None;
    }
    let root = unsafe { ShooterCharacter::root_component(pawn as *const u8)? } as usize;
    if !valid_ptr(root)
        || !is_range_readable(
            root + PrimitiveComponent::RELATIVE_LOCATION,
            std::mem::size_of::<FVector>(),
        )
    {
        return None;
    }
    let loc = unsafe { PrimitiveComponent::relative_location(root as *const u8)? };
    if loc.x.is_finite() && loc.y.is_finite() && loc.z.is_finite() {
        Some((pawn, loc.x, loc.y, loc.z))
    } else {
        None
    }
}

const PERSIST_KEY_LOCAL_MP_SESSION: &str = "local_mp::session_state_v1";

pub fn save_persistent_state() {
    let pc = LAST_PLAYER_CONTROLLER.load(Ordering::Acquire) as u64;
    if pc != 0 {
        let _ = crate::persist::save_bytes(PERSIST_KEY_LOCAL_MP_SESSION, &pc.to_le_bytes());
    }
}

pub fn restore_persistent_state() -> usize {
    let Some(blob) = crate::persist::load_bytes(PERSIST_KEY_LOCAL_MP_SESSION) else {
        return 0;
    };
    if blob.len() < 8 {
        return 0;
    }
    let pc = u64::from_le_bytes(blob[..8].try_into().unwrap()) as usize;
    if pc != 0 {
        LAST_PLAYER_CONTROLLER.store(pc, Ordering::Release);
    }
    pc
}

pub fn flush_stats() {
    save_persistent_state();
    if host().is_none() || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let ticks = crate::boot_fixes::gm_tick_total();
    let prev_ms = LAST_FLUSH_MS.swap(now, Ordering::Relaxed);
    let prev_ticks = LAST_FLUSH_TICKS.swap(ticks, Ordering::Relaxed);
    let fps_str = if prev_ms > 0 && now > prev_ms {
        let fps = (ticks.saturating_sub(prev_ticks) as f64) * 1000.0 / ((now - prev_ms) as f64);
        format!("{fps:.2}")
    } else {
        "n/a".to_string()
    };
    let pc = LAST_PLAYER_CONTROLLER.load(Ordering::Acquire);
    let pos_str = match unsafe { read_player_pos(pc) } {
        Some((pawn, x, y, z)) => format!(" pawn=0x{pawn:X} pos=({x:.1},{y:.1},{z:.1})"),
        None if pc != 0 => " pawn=none".to_string(),
        None => String::new(),
    };
    log(&format!(
        "LOCAL_MP_STATS compat_calls={} compat_mismatches={} ctrl_msgs={} prelogins={} postlogins={} srv_fps={fps_str} gm_ticks={ticks}{pos_str}",
        STAT_COMPAT_CALLS.load(Ordering::Relaxed),
        STAT_COMPAT_MISMATCHES.load(Ordering::Relaxed),
        STAT_CTRL_MSGS.load(Ordering::Relaxed),
        STAT_PRELOGINS.load(Ordering::Relaxed),
        STAT_POSTLOGINS.load(Ordering::Relaxed),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_gate_defaults_off_and_accepts_truthy_env() {
        assert!(!is_local_mp_enabled(None));
        assert!(!is_local_mp_enabled(Some("0")));
        assert!(!is_local_mp_enabled(Some("false")));
        assert!(is_local_mp_enabled(Some("1")));
        assert!(is_local_mp_enabled(Some("true")));
        assert!(is_local_mp_enabled(Some("YES")));
    }

    #[test]
    fn compat_override_preserves_exact_match_and_allows_local_mp_mismatch() {
        assert_eq!(eval_compat_override(0x1111, 0x1111, false), (true, true));
        assert_eq!(eval_compat_override(0x1111, 0x2222, false), (false, false));
        assert_eq!(eval_compat_override(0x1111, 0x2222, true), (true, false));
    }

    #[test]
    fn minor_version_patch_encodes_mov_eax_imm32_ret() {
        assert_eq!(minor_version_patch_bytes(15), [0xB8, 0x0F, 0x00, 0x00, 0x00, 0xC3]);
        assert_eq!(minor_version_patch_bytes(28), [0xB8, 0x1C, 0x00, 0x00, 0x00, 0xC3]);
    }

    #[test]
    fn eos_local_mp_patches_match_expected_byte_lengths() {
        let c = eos_close_patch_bytes();
        assert_eq!(c.len(), hooks::EOS_IP_CONN_SKIP_CLOSE.expected_bytes.len());
        assert_eq!(&c[..2], &[0xEB, 0x08]);
        assert_eq!(&c[2..], &hooks::EOS_IP_CONN_SKIP_CLOSE.expected_bytes[2..]);

        let a = eos_auth_patch_bytes();
        assert_eq!(a.len(), hooks::EOS_AUTH_SKIP_MISSING_UID.expected_bytes.len());
        assert_eq!(&a[..2], &[0x90, 0x90]);
        assert_eq!(&a[2..], &hooks::EOS_AUTH_SKIP_MISSING_UID.expected_bytes[2..]);
    }

    #[test]
    fn nmt_message_names_cover_core_handshake() {
        assert_eq!(nmt_message_name(0), "NMT_Hello");
        assert_eq!(nmt_message_name(1), "NMT_Welcome");
        assert_eq!(nmt_message_name(2), "NMT_Upgrade");
        assert_eq!(nmt_message_name(5), "NMT_Login");
        assert_eq!(nmt_message_name(6), "NMT_Failure");
        assert_eq!(nmt_message_name(9), "NMT_Join");
        assert_eq!(nmt_message_name(255), "NMT_Unknown");
    }

    #[test]
    fn read_player_pos_reads_sdk_pawn_root_and_fvector_roundtrip() {
        let mut root_buf = vec![0u64; (PrimitiveComponent::SIZE + 7) / 8];
        let mut pawn_buf = vec![0u64; (ShooterCharacter::SIZE + 7) / 8];
        let mut pc_buf = vec![0u64; (ShooterPlayerController::SIZE + 7) / 8];
        let root_ptr = root_buf.as_mut_ptr() as *mut u8;
        let pawn_ptr = pawn_buf.as_mut_ptr() as *mut u8;
        let pc_ptr = pc_buf.as_mut_ptr() as *mut u8;

        let expected = FVector {
            x: -12_345.5,
            y: 67_890.25,
            z: 420.0,
        };
        unsafe {
            assert!(PrimitiveComponent::set_relative_location(root_ptr, expected));
            assert!(ShooterCharacter::set_root_component(pawn_ptr, root_ptr));
            assert!(ShooterPlayerController::set_pawn(pc_ptr, pawn_ptr));
            let got = read_player_pos(pc_ptr as usize);
            assert_eq!(got, Some((pawn_ptr as usize, expected.x, expected.y, expected.z)));
        }
    }
}
