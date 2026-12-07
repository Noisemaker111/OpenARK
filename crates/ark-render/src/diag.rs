//! Structured diagnostics, hitch detection, network-error capture, and crash reporting.
//!
//! Writes JSONL events to `ark-render-diag.jsonl` (or `ark-render-server-diag.jsonl`)
//! next to the exe, and captures UE4 network/travel failures once for both normal play
//! and `-arkbench`/`-arkjoin`.

use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};

use crate::ue::{FString, patch_engine_vtables, read_fstring, redact_secrets};

static BOOT: OnceLock<Instant> = OnceLock::new();
static DIAG_LOCK: Mutex<()> = Mutex::new(());
static LAST_HITCH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SNAPSHOT_MS: AtomicU64 = AtomicU64::new(0);
static HITCH_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAILURE: Mutex<Option<String>> = Mutex::new(None);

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

/// Emits a `hitch` event for >100 ms frames (after the first 15 s of boot) and a 10 s heartbeat.
pub fn record_frame(frame_ms: u64, gt_ms: f64, rt_ms: f64, gpu_ms: f64, total_frames: u64) {
    let now = elapsed_ms();
    if now > 15_000 && frame_ms >= 100 {
        let prev = LAST_HITCH_MS.load(Relaxed);
        if now.saturating_sub(prev) >= 500
            && LAST_HITCH_MS.compare_exchange(prev, now, Relaxed, Relaxed).is_ok()
        {
            let n = HITCH_COUNT.fetch_add(1, Relaxed) + 1;
            let extra = format!(
                "\"frame_ms\":{frame_ms},\"gt_ms\":{gt_ms:.2},\"rt_ms\":{rt_ms:.2},\"gpu_ms\":{gpu_ms:.2},\"frames\":{total_frames},\"hitch_num\":{n}"
            );
            event(
                "hitch",
                &format!("frame hitch {frame_ms}ms (GT {gt_ms:.1}ms, RT {rt_ms:.1}ms, GPU {gpu_ms:.1}ms)"),
                &extra,
            );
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

pub fn take_last_failure() -> Option<String> {
    LAST_FAILURE.lock().ok().and_then(|mut g| g.take())
}

type NetFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const FString);
type TravelFailFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const FString);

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

fn record_failure(event_kind: &str, code: i32, kname: &str, error: *const FString) {
    let summary = redact_secrets(&format!("{kname}: {}", read_fstring(error)));
    crate::log(&format!("diag: {} {summary}", event_kind.to_ascii_uppercase()));
    event(event_kind, &summary, &format!("\"code\":{code},\"type\":\"{kname}\""));
    if let Ok(mut g) = LAST_FAILURE.lock() {
        g.get_or_insert(summary);
    }
}

unsafe extern "system" fn diag_net_failure(
    this: *mut c_void,
    world: *mut c_void,
    driver: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = NET_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownNetFailure");
    record_failure("net_failure", kind, kname, error);
    if let Some(f) = ORIG_NET_FAIL.get() {
        unsafe { f(this, world, driver, kind, error) };
    }
}

unsafe extern "system" fn diag_travel_failure(
    this: *mut c_void,
    world: *mut c_void,
    kind: i32,
    error: *const FString,
) {
    let kname = TRAVEL_FAIL_NAMES.get(kind as usize).copied().unwrap_or("UnknownTravelFailure");
    record_failure("travel_failure", kind, kname, error);
    if let Some(f) = ORIG_TRAVEL_FAIL.get() {
        unsafe { f(this, world, kind, error) };
    }
}

unsafe extern "system" fn crash_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    if !info.is_null() {
        let rec = unsafe { (*info).ExceptionRecord };
        if !rec.is_null() {
            let code = unsafe { (*rec).ExceptionCode as u32 };
            let addr = unsafe { (*rec).ExceptionAddress as usize };
            let rva = addr.saturating_sub(crate::exe_base());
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

pub fn install() {
    BOOT.get_or_init(Instant::now);
    let redacted_cmd = redact_secrets(&crate::command_line());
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
    if crate::exe().is_some() {
        if let Some(s) = crate::symbols() {
            let base = crate::exe_base();
            let at = |name: &str| s.rva(name).map(|r| base + r as usize);
            let mut hooked = 0;
            if let Some(f) = at("?HandleNetworkFailure@UShooterEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z")
                .or_else(|| at("?HandleNetworkFailure@UEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z"))
            {
                ORIG_NET_FAIL.get_or_init(|| unsafe { std::mem::transmute::<usize, NetFailFn>(f) });
                if patch_engine_vtables(&at, f, diag_net_failure as NetFailFn as usize) > 0 {
                    hooked += 1;
                }
            }
            if let Some(f) = at("?HandleTravelFailure@UEngine@@UEAAXPEAVUWorld@@W4Type@ETravelFailure@@AEBVFString@@@Z") {
                ORIG_TRAVEL_FAIL.get_or_init(|| unsafe { std::mem::transmute::<usize, TravelFailFn>(f) });
                if patch_engine_vtables(&at, f, diag_travel_failure as TravelFailFn as usize) > 0 {
                    hooked += 1;
                }
            }
            if hooked > 0 {
                crate::log(&format!("diag: network/travel failure hooks active ({hooked}/2)"));
            }
        }
    }
}
