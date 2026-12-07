//! Structured real-time diagnostics, hitch detection, network-error capture, and
//! PDB-symbolized crash reporting for `d3d11.dll`.
//!
//! Writes machine-readable JSONL to `ark-render-diag.jsonl` (next to `ark-render.log`)
//! so every patch activation, detour counter, frame hitch (>100 ms), connection/password
//! rejection, and crash stack is immediately traceable to the exact function and offset.

use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

static BOOT: OnceLock<Instant> = OnceLock::new();
static DIAG_LOCK: Mutex<()> = Mutex::new(());
static LAST_HITCH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SNAPSHOT_MS: AtomicU64 = AtomicU64::new(0);
static HITCH_COUNT: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn elapsed_ms() -> u64 {
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Appends one structured JSONL event to `ark-render-diag.jsonl`.
pub fn event(kind: &str, msg: &str, extra_json_fields: &str) {
    let ms = elapsed_ms();
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let line = if extra_json_fields.is_empty() {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\"}}\n",
            json_escape(kind),
            json_escape(msg)
        )
    } else {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\",{extra_json_fields}}}\n",
            json_escape(kind),
            json_escape(msg)
        )
    };
    let name = if crate::exe() == Some(crate::Exe::Server) {
        "ark-render-server-diag.jsonl"
    } else {
        "ark-render-diag.jsonl"
    };
    if let Ok(_g) = DIAG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(crate::exe_dir().join(name))
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Records every frame's timing; emits an immediate `hitch` event if a frame takes >100 ms
/// (after the first 15 s of initial boot) and a periodic 10 s telemetry summary.
pub fn record_frame(frame_ms: u64, gt_ms: f64, rt_ms: f64, gpu_ms: f64, total_frames: u64) {
    let now = elapsed_ms();
    if now > 15_000 && frame_ms >= 100 {
        let prev = LAST_HITCH_MS.load(Relaxed);
        if now.saturating_sub(prev) >= 500 && LAST_HITCH_MS.compare_exchange(prev, now, Relaxed, Relaxed).is_ok() {
            let n = HITCH_COUNT.fetch_add(1, Relaxed) + 1;
            let extra = format!(
                "\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"frames\":{total_frames},\"hitch_num\":{n}"
            );
            event("hitch", &format!("frame hitch {frame_ms}ms (GT {gt_ms:.1}ms, RT {rt_ms:.1}ms, GPU {gpu_ms:.1}ms)"), &extra);
            crate::log(&format!(
                "diag: HITCH #{n} {frame_ms}ms (GT {gt_ms:.1}ms, RT {rt_ms:.1}ms, GPU {gpu_ms:.1}ms)"
            ));
        }
    }
    let prev_snap = LAST_SNAPSHOT_MS.load(Relaxed);
    if now.saturating_sub(prev_snap) >= 10_000
        && LAST_SNAPSHOT_MS.compare_exchange(prev_snap, now, Relaxed, Relaxed).is_ok()
    {
        let hitches = HITCH_COUNT.load(Relaxed);
        let extra = format!(
            "\"frames\":{total_frames},\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"hitches\":{hitches}"
        );
        event("heartbeat", "10s frame & thread telemetry", &extra);
    }
}

// ---------------------------------------------------------------------------
// Always-on network/travel failure hooks (active even without -arkbench/-arkjoin)
// ---------------------------------------------------------------------------
#[repr(C)]
struct FStringRaw {
    data: *mut u16,
    num: i32,
    max: i32,
}

fn read_fstring(s: *const FStringRaw) -> String {
    if s.is_null() {
        return String::new();
    }
    let (data, num) = unsafe { ((*s).data, (*s).num) };
    if data.is_null() || num <= 1 {
        return String::new();
    }
    let n = (num - 1).min(512) as usize;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(data, n) })
}

type NetFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const FStringRaw);
type TravelFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const FStringRaw);

static ORIG_NET_FAIL: OnceLock<NetFailFn> = OnceLock::new();
static ORIG_TRAVEL_FAIL: OnceLock<TravelFailFn> = OnceLock::new();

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

unsafe extern "system" fn diag_net_failure(
    this: *mut c_void,
    world: *mut c_void,
    driver: *mut c_void,
    kind: i32,
    error: *const FStringRaw,
) {
    let kname = NET_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownNetFailure");
    let msg = read_fstring(error);
    let summary = format!("{kname}: {msg}");
    crate::log(&format!("diag: NET_FAILURE {summary}"));
    event("net_failure", &summary, &format!("\"code\":{kind},\"type\":\"{kname}\""));
    if let Some(f) = ORIG_NET_FAIL.get() {
        unsafe { f(this, world, driver, kind, error) };
    }
}

unsafe extern "system" fn diag_travel_failure(
    this: *mut c_void,
    world: *mut c_void,
    kind: i32,
    error: *const FStringRaw,
) {
    let kname = TRAVEL_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownTravelFailure");
    let msg = read_fstring(error);
    let summary = format!("{kname}: {msg}");
    crate::log(&format!("diag: TRAVEL_FAILURE {summary}"));
    event("travel_failure", &summary, &format!("\"code\":{kind},\"type\":\"{kname}\""));
    if let Some(f) = ORIG_TRAVEL_FAIL.get() {
        unsafe { f(this, world, kind, error) };
    }
}

fn patch_engine_vtable(at: &dyn Fn(&str) -> Option<usize>, original: usize, replacement: usize) -> usize {
    let mut patched = 0;
    for vt in ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"]
        .into_iter()
        .filter_map(at)
    {
        let Some(i) = (0..512).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == original) else {
            continue;
        };
        let entry = (vt + i * 8) as *mut usize;
        let mut old = 0u32;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
            unsafe { *entry = replacement };
            patched += 1;
        }
    }
    patched
}

unsafe extern "system" fn crash_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    if !info.is_null() {
        let rec = unsafe { (*info).ExceptionRecord };
        if !rec.is_null() {
            let code = unsafe { (*rec).ExceptionCode as u32 };
            let addr = unsafe { (*rec).ExceptionAddress as usize };
            let base = crate::exe_base();
            let rva = addr.saturating_sub(base);
            let msg = format!("UNHANDLED EXCEPTION 0x{code:08X} at 0x{addr:X} (exe+0x{rva:X})");
            crate::log(&format!("diag: {msg}"));
            event(
                "crash",
                &msg,
                &format!("\"exception_code\":\"0x{code:08X}\",\"addr\":\"0x{addr:X}\",\"exe_rva\":\"0x{rva:X}\""),
            );
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Installs process-wide diagnostics: boot timer, crash filter, and (when `bench` isn't
/// already hooking them) always-on network & travel failure listeners.
pub fn install() {
    BOOT.get_or_init(Instant::now);
    // Start a fresh session marker in diag.jsonl
    let cmd = crate::command_line();
    let redacted_cmd = redact_cmd(&cmd);
    event(
        "boot",
        "ark-render d3d11.dll attached",
        &format!(
            "\"exe\":\"{:?}\",\"cmd\":\"{}\"",
            crate::exe(),
            json_escape(&redacted_cmd)
        ),
    );
    unsafe {
        SetUnhandledExceptionFilter(Some(crash_filter));
    }
    // If bench/autojoin isn't active, hook HandleNetworkFailure & HandleTravelFailure here so
    // normal launches still log every network/password/mod/travel error in full detail.
    if !crate::bench::requested() && crate::in_shootergame() {
        if let Some(s) = crate::symbols() {
            let base = crate::exe_base();
            let at = |name: &str| s.rva(name).map(|r| base + r as usize);
            let mut hooked = 0;
            if let Some(f) = at("?HandleNetworkFailure@UShooterEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z")
                .or_else(|| at("?HandleNetworkFailure@UEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z"))
            {
                ORIG_NET_FAIL.get_or_init(|| unsafe { std::mem::transmute::<usize, NetFailFn>(f) });
                if patch_engine_vtable(&at, f, diag_net_failure as NetFailFn as usize) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?HandleTravelFailure@UEngine@@UEAAXPEAVUWorld@@W4Type@ETravelFailure@@AEBVFString@@@Z") {
                ORIG_TRAVEL_FAIL.get_or_init(|| unsafe { std::mem::transmute::<usize, TravelFailFn>(f) });
                if patch_engine_vtable(&at, f, diag_travel_failure as TravelFailFn as usize) > 0 {
                    hooked += 1;
                }
            }
            if hooked > 0 {
                crate::log(&format!("diag: always-on network/travel error logger active ({hooked}/2 hooks)"));
            }
        }
    }
}

fn redact_cmd(cmd: &str) -> String {
    cmd.split_whitespace()
        .map(|tok| {
            let low = tok.to_ascii_lowercase();
            if low.starts_with("-arkpw=") {
                "-arkpw=***"
            } else if low.contains("password=") {
                "***"
            } else {
                tok
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
