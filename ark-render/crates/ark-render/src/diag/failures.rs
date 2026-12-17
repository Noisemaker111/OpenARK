//! Engine network/travel/PreExit failure hooks and bench INT3 exit-stack probe.
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed};
use ark_contracts::join::FailureKind;
use crate::ue::{FString, function_name, read_fstring, redact_secrets};
use super::event;

static LAST_FAILURE: Mutex<Option<(String, FailureKind)>> = Mutex::new(None);
static EXIT_AT: AtomicUsize = AtomicUsize::new(0);
static EXIT_BYTE: AtomicU8 = AtomicU8::new(0);
pub(super) static ERROR_HIST: AtomicUsize = AtomicUsize::new(0);
pub(super) static ERROR_DESC: AtomicUsize = AtomicUsize::new(0);

pub fn take_last_failure() -> Option<(String, FailureKind)> {
    LAST_FAILURE.lock().ok().and_then(|mut g| g.take())
}

pub(super) type NetFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const FString);
pub(super) type TravelFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const FString);
pub(super) type PreExitFn = unsafe extern "system" fn(*mut c_void);
pub(super) type NetCloseFn = unsafe extern "system" fn(*mut c_void);
pub(super) type RecvBunchWrappedFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u8, *mut u8) -> u8;
pub(super) type RecvBunchOldFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, *mut u8) -> u8;

pub(super) static ORIG_NET_FAIL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) static ORIG_TRAVEL_FAIL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) static ORIG_PRE_EXIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) static ORIG_NET_CLOSE: game_toolkit::call::OrigSlot<NetCloseFn> = game_toolkit::call::OrigSlot::new();
pub(super) static ORIG_RECV_BUNCH_WRAPPED: game_toolkit::call::OrigSlot<RecvBunchWrappedFn> = game_toolkit::call::OrigSlot::new();
pub(super) static ORIG_RECV_BUNCH_OLD: game_toolkit::call::OrigSlot<RecvBunchOldFn> = game_toolkit::call::OrigSlot::new();

pub(super) const SYM_NET_CLOSE: &str = "?Close@UNetConnection@@QEAAXXZ";
/// Exact 15-byte prologue of `UNetConnection::Close` (`0x02bbb8b0`).
pub(super) const NET_CLOSE_PROLOGUE: [u8; 15] = [
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83, 0xec, 0x30,
];
pub(super) const SYM_RECV_BUNCH_WRAPPED: &str = "?ReceivedBunch_WrappedNet@FObjectReplicator@@QEAA_NAEAVFNetBitReader@@AEBUFReplicationFlags@@_NAEA_N@Z";
/// Exact 20-byte prologue of `FObjectReplicator::ReceivedBunch_WrappedNet` (`0x02a6a580`).
pub(super) const RECV_BUNCH_WRAPPED_PROLOGUE: [u8; 20] = [
    0x48, 0x89, 0x5c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
pub(super) const SYM_RECV_BUNCH_OLD: &str = "?ReceivedBunch_Old@FObjectReplicator@@QEAA_NAEAVFInBunch@@AEBUFReplicationFlags@@AEA_N@Z";
/// Exact 20-byte prologue of `FObjectReplicator::ReceivedBunch_Old` (`0x02a699a0`).
pub(super) const RECV_BUNCH_OLD_PROLOGUE: [u8; 20] = [
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];

#[repr(C)]
#[derive(Copy, Clone)]
struct ReplicatorHead {
    object_class: usize,
    object_net_guid: u32,
}

/// Exact `FBitReader` prefix from `ShooterGame.pdb` (`FArchive::ArIsError` @ `+0x3E`,
/// `TArray<uint8> Buffer` @ `+0x70`, `int64 Num` @ `+0x80`, `int64 Pos` @ `+0x88`).
#[repr(C)]
#[derive(Copy, Clone)]
struct BitReaderHead {
    _archive_head: [u8; 0x3E],
    ar_is_error: u8,
    _archive_tail: [u8; 0x31],
    buf_data: usize,
    buf_num: i32,
    buf_max: i32,
    num_bits: i64,
    pos_bits: i64,
}

fn format_bunch_diag(bunch: *mut c_void) -> String {
    let Some(br) = game_toolkit::ptr::GamePtr::<BitReaderHead>::new(bunch as usize)
        .and_then(|p| p.read_at::<BitReaderHead>(0))
    else {
        return String::new();
    };
    let mut hex = String::new();
    let take = (br.buf_num.clamp(0, 48)) as usize;
    if take > 0 && br.buf_data != 0 {
        if let Some(dp) = game_toolkit::ptr::GamePtr::<u8>::new(br.buf_data) {
            for i in 0..take {
                if let Some(b) = dp.read_at::<u8>(i) {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{b:02x}");
                }
            }
        }
    }
    format!(
        " num_bits={} pos_bits={} err={} len={} hex={}",
        br.num_bits,
        br.pos_bits,
        br.ar_is_error != 0,
        br.buf_num,
        hex
    )
}

fn log_failed_replicator(tag: &str, this: *mut c_void, bunch: *mut c_void, has_unmapped: *mut u8) {
    let (cls, guid) = game_toolkit::ptr::GamePtr::<ReplicatorHead>::new(this as usize)
        .and_then(|p| p.read_at::<ReplicatorHead>(0))
        .map(|h| (crate::agent::ui::uclass_name(h.object_class), h.object_net_guid))
        .unwrap_or_else(|| (String::from("<null>"), 0));
    let unmapped = game_toolkit::ptr::GamePtr::<u8>::new(has_unmapped as usize)
        .and_then(|p| p.read_at::<u8>(0))
        .unwrap_or(0) != 0;
    let binfo = format_bunch_diag(bunch);
    let msg = format!("FObjectReplicator::{tag} FAILED class={cls} net_guid={guid} unmapped={unmapped}{binfo}");
    crate::log(&format!("diag: {msg}"));
    event("rep_bunch_fail", &msg, "");
}

pub(super) unsafe extern "system" fn diag_recv_bunch_wrapped(
    this: *mut c_void,
    bunch: *mut c_void,
    flags: *const c_void,
    is_partial: u8,
    has_unmapped: *mut u8,
) -> u8 {
    let ok = ORIG_RECV_BUNCH_WRAPPED.load().map_or(1, |orig| unsafe {
        orig(this, bunch, flags, is_partial, has_unmapped)
    });
    if ok == 0 {
        log_failed_replicator("ReceivedBunch_WrappedNet", this, bunch, has_unmapped);
    }
    ok
}

pub(super) unsafe extern "system" fn diag_recv_bunch_old(
    this: *mut c_void,
    bunch: *mut c_void,
    flags: *const c_void,
    has_unmapped: *mut u8,
) -> u8 {
    let ok = ORIG_RECV_BUNCH_OLD.load().map_or(1, |orig| unsafe {
        orig(this, bunch, flags, has_unmapped)
    });
    if ok == 0 {
        log_failed_replicator("ReceivedBunch_Old", this, bunch, has_unmapped);
    }
    ok
}

fn capture_current_stack() -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, RtlCaptureContext};
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut ctx = Aligned(unsafe { std::mem::zeroed() });
    unsafe { RtlCaptureContext(&mut ctx.0) };
    stack_of(&ctx.0)
}

pub(super) unsafe extern "system" fn diag_net_close(this: *mut c_void) {
    let stack = capture_current_stack();
    let msg = format!("UNetConnection::Close({this:p}) stack={stack}");
    crate::log(&format!("diag: {msg}"));
    event("net_close", &msg, "");
    if let Some(orig) = ORIG_NET_CLOSE.load() {
        unsafe { orig(this) };
    }
}

const NET_FAIL_NAMES: [&str; 14] = [
    "NetDriverAlreadyExists", "NetDriverCreateFailure", "NetDriverListenFailure", "ConnectionLost",
    "ConnectionTimeout", "FailureReceived", "BuildIdMismatch", "OutdatedClient", "OutdatedServer",
    "PendingConnectionFailure", "TotalConversionIDMismatch", "ModMisMatch", "ModDLCNotInstalled",
    "PGTerrainMismatch",
];
const TRAVEL_FAIL_NAMES: [&str; 12] = [
    "NoLevel", "LoadMapFailure", "InvalidURL", "PackageMissing", "PackageVersion", "NoDownload",
    "TravelFailure", "CheatCommands", "PendingNetGameCreateFailure", "CloudSaveFailure",
    "ServerTravelFailure", "ClientTravelFailure",
];

fn record_failure(event_kind: &str, code: i32, kname: &str, error: *const FString) {
    let reason = redact_secrets(&read_fstring(error));
    let summary = format!("{kname}: {reason}");
    crate::log(&format!("diag: {} {summary}", event_kind.to_ascii_uppercase()));
    crate::report::record_error(&format!("{event_kind}: {summary}"));
    let failure = crate::join::classify_engine_failure(event_kind, code, kname, &reason);
    let failure_kind = failure.kind;
    let ctx = crate::join::on_failure(failure);
    let mut extra = format!(
        "\"code\":{code},\"type\":\"{kname}\",\"reason\":\"{}\",\"failure_kind\":\"{}\",\"stage\":\"{}\",\"elapsed_ms\":{},\"stage_ms\":{},\"bytes_read\":{},\"stream_wire_bytes\":{},\"stream_rate_bps\":{},\"mods_state\":\"{}\",\"mods_ready\":{},\"mods_total\":{},\"mods_mb\":{}",
        crate::diag::json_escape(&reason),
        failure_kind.as_str(),
        ctx.stage,
        ctx.elapsed_ms,
        ctx.stage_ms,
        ctx.bytes_read,
        ctx.stream_wire_bytes,
        ctx.stream_rate_bps,
        crate::diag::json_escape(&ctx.mods_state),
        ctx.mods_ready,
        ctx.mods_total,
        ctx.mods_mb,
    );
    if !ctx.map.is_empty() {
        extra.push_str(&format!(",\"map\":\"{}\"", crate::diag::json_escape(&ctx.map)));
    }
    if let Some(ms) = &ctx.milestones {
        extra.push_str(&format!(
            ",\"query_ms\":{},\"update_ms\":{},\"modsync_ms\":{},\"connect_ms\":{},\"steam_ticket_ms\":{},\"load_mods_ms\":{},\"load_map_ms\":{},\"spawn_ms\":{},\"total_ms\":{}",
            ms.query_ms, ms.update_ms, ms.modsync_ms, ms.connect_ms, ms.steam_ticket_ms,
            ms.load_mods_ms, ms.load_map_ms, ms.spawn_ms, ms.total_ms,
        ));
    }
    event(event_kind, &summary, &extra);
    if let Ok(mut g) = LAST_FAILURE.lock() {
        g.get_or_insert((summary, failure_kind));
    }
}

pub(super) unsafe extern "system" fn diag_net_failure(
    this: *mut c_void,
    world: *mut c_void,
    driver: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = NET_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownNetFailure");
    let stack = capture_current_stack();
    crate::log(&format!("diag: NET_FAILURE_STACK {kname} stack={stack}"));
    record_failure("net_failure", kind, kname, error);
    let orig = ORIG_NET_FAIL.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: NetFailFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, world, driver, kind, error) };
    }
}

pub(super) unsafe extern "system" fn diag_travel_failure(
    this: *mut c_void,
    world: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = TRAVEL_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownTravelFailure");
    record_failure("travel_failure", kind, kname, error);
    let orig = ORIG_TRAVEL_FAIL.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: TravelFailFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this, world, kind, error) };
    }
}

pub(super) unsafe extern "system" fn diag_pre_exit(this: *mut c_void) {
    // Stop any live profiler threads cleanly before ExitProcess/D3D11 shutdown.
    super::on_deactivate();
    crate::report::finalize("clean");
    let orig = ORIG_PRE_EXIT.load(std::sync::atomic::Ordering::Acquire);
    if orig != 0 {
        let f: PreExitFn = unsafe { std::mem::transmute(orig) };
        unsafe { f(this) };
    }
}

/// Stops the live PDB sampling profiler threads when this payload generation deactivates
/// for a between-frames hot-swap so old generations never keep suspending game/render threads.

pub(super) fn engine_text(at: usize) -> String {
    if at == 0 {
        return String::new();
    }
    let p = at as *const u16;
    let len = (0..4096).take_while(|&i| unsafe { *p.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }).trim().chars().take(600).collect()
}

pub(super) fn exit_probe(f: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let mut old = 0;
    if unsafe { VirtualProtect(f as *const c_void, 1, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return;
    }
    EXIT_BYTE.store(unsafe { *(f as *const u8) }, Relaxed);
    EXIT_AT.store(f, Relaxed);
    if unsafe { AddVectoredExceptionHandler(1, Some(on_exit_breakpoint)) }.is_null() {
        return;
    }
    unsafe { (f as *mut u8).write_volatile(0xcc) };
}

unsafe extern "system" fn on_exit_breakpoint(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    const EXCEPTION_BREAKPOINT: i32 = 0x8000_0003u32 as i32;
    let at = EXIT_AT.load(Relaxed);
    let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    // 1 is the engine's own fatal error (`FPlatformMisc::RaiseException(1)` after a
    // fatal log line or failed check).
    if (rec.ExceptionCode as u32 >= 0xC000_0000 && rec.ExceptionCode as u32 != 0xE06D_7363) || rec.ExceptionCode == 1 {
        // A crash ends the game through its own handler, which in a shipping build logs
        // nothing and then asks to quit from WinMain; so the fault itself is reported
        // here, first chance, where it happens (the first few only: some are handled).
        static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SEEN.fetch_add(1, Relaxed) < 3 {
            let msg = format!("exception {:#x} in {}", rec.ExceptionCode as u32, stack_of(ctx));
            event("exception", &msg, "");
        }
        return 0;
    }
    if at == 0 || rec.ExceptionCode != EXCEPTION_BREAKPOINT || rec.ExceptionAddress as usize != at {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    unsafe { (at as *mut u8).write_volatile(EXIT_BYTE.load(Relaxed)) };
    ctx.Rip = at as u64;
    let ret = unsafe { *(ctx.Rsp as *const u64) } as usize;
    let base = crate::exe_base();
    let caller = ret.checked_sub(base).map_or_else(|| format!("{ret:#x}"), |r| function_name(r as u32));
    let force = ctx.Rcx & 0xff != 0;
    let (hist, desc) = (engine_text(ERROR_HIST.load(Relaxed)), engine_text(ERROR_DESC.load(Relaxed)));
    let why = if hist.is_empty() && desc.is_empty() { String::new() } else { format!("; engine error: {desc} {hist}") };
    event("exit_requested", &format!("the game asked to quit (force={force}) from {caller}{why}"), "");
    -1 // EXCEPTION_CONTINUE_EXECUTION
}

/// The exe's functions and this payload's RVAs (`ark_payload+0x..`) on the stack of `ctx`,
/// innermost first (up to 16), unwound with each module's own tables on a copy of the context.
pub(super) fn stack_of(ctx: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    #[repr(C, align(16))]
    struct Aligned(windows_sys::Win32::System::Diagnostics::Debug::CONTEXT);
    let mut c = Aligned(unsafe { std::ptr::read(ctx) });
    let base = crate::exe_base();
    let (own, own_end) = super::crash::own_range();
    let mut out = vec![];
    for _ in 0..64 {
        let pc = c.0.Rip;
        if pc == 0 || out.len() == 16 {
            break;
        }
        if own != 0 && (own..own_end).contains(&(pc as usize)) {
            out.push(format!("ark_payload+{:#x}", pc as usize - own));
        } else if let Some(r) = (pc as usize).checked_sub(base).filter(|&r| r < 0x1000_0000) {
            out.push(function_name(r as u32));
        } else if out.is_empty() {
            out.push(format!("{pc:#x}"));
        }
        let mut image = 0u64;
        let f = unsafe { RtlLookupFunctionEntry(pc, &mut image, std::ptr::null_mut()) };
        let rsp = c.0.Rsp;
        if f.is_null() {
            c.0.Rip = unsafe { *(c.0.Rsp as *const u64) };
            c.0.Rsp += 8;
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, pc, f, &mut c.0, &mut data, &mut frame, std::ptr::null_mut()) };
        }
        if c.0.Rsp <= rsp {
            break;
        }
    }
    out.join(" < ")
}
