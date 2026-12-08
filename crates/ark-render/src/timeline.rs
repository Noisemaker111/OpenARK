//! The play-session timeline the panel's Analytics page draws: every 10 s, the frame rate,
//! frame-time percentiles, 1%/0.1% lows, stutter/hitch/freeze counters, DXGI VRAM & optional
//! NVML GPU hardware counters, which of game thread, render thread and GPU held the frames
//! back, hottest functions when the sampler runs, disk reads, memory, and player position;
//! plus every map load, `loadfix` pre-warmer stats, and `join_phase_ms` milestones.
//!
//! Built on the diag thread (never the game or render thread) and posted to the panel's
//! `/api/client-timeline` once a minute from a thread of its own; what is still unsent
//! when the game closes is queued in `ark-reports/` for the next launch. Only runs when
//! `ark-telemetry.txt` (from the speedup pack) is next to the DLL.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

use crate::diag::{json_escape, top_k_names};
use crate::hooks::{Window, WindowBase};
use crate::sampler::Counts;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessIoCounters(process: *mut c_void, counters: *mut [u64; 6]) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

/// Bytes the process has read from files and devices so far.
fn read_bytes() -> u64 {
    let mut c = [0u64; 6];
    if unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut c) } != 0 { c[3] } else { 0 }
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ---------------------------------------------------------------------------
// Per-stretch DXGI VRAM & optional dynamic NVML GPU hardware telemetry
// (sampled once per 10 s stretch on the diag thread — never on the hot frame path)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuTelemetry {
    pub vram_used_mb: Option<u64>,
    pub vram_budget_mb: Option<u64>,
    pub shared_vram_mb: Option<u64>,
    pub gpu_util_pct: Option<u32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_power_w: Option<f64>,
    pub gpu_temp_c: Option<u32>,
}

impl GpuTelemetry {
    /// Emits additive JSON fields only for counters actually available on this host
    /// (silently omits NVML/DXGI keys when unsupported, e.g. non-NVIDIA GPUs or Wine).
    pub fn to_json_fields(&self) -> String {
        let mut out = String::new();
        if let Some(v) = self.vram_used_mb {
            out.push_str(&format!(",\"vram_used_mb\":{v}"));
        }
        if let Some(v) = self.vram_budget_mb {
            out.push_str(&format!(",\"vram_budget_mb\":{v}"));
        }
        if let Some(v) = self.shared_vram_mb {
            out.push_str(&format!(",\"shared_vram_mb\":{v}"));
        }
        if let Some(v) = self.gpu_util_pct {
            out.push_str(&format!(",\"gpu_util_pct\":{v}"));
        }
        if let Some(v) = self.gpu_clock_mhz {
            out.push_str(&format!(",\"gpu_clock_mhz\":{v}"));
        }
        if let Some(v) = self.gpu_power_w {
            out.push_str(&format!(",\"gpu_power_w\":{v:.1}"));
        }
        if let Some(v) = self.gpu_temp_c {
            out.push_str(&format!(",\"gpu_temp_c\":{v}"));
        }
        out
    }
}

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct DxgiQueryVideoMemoryInfo {
    budget: u64,
    current_usage: u64,
    available_for_reservation: u64,
    current_reservation: u64,
}

const IID_IDXGIFACTORY1: Guid = Guid {
    data1: 0x770a_ae78,
    data2: 0xf26f,
    data3: 0x4dba,
    data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
};
const IID_IDXGIADAPTER3: Guid = Guid {
    data1: 0x6459_67a4,
    data2: 0x1392,
    data3: 0x4310,
    data4: [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
};

unsafe fn com_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let vt = unsafe { *(obj as *const *const usize) };
    if vt.is_null() {
        return;
    }
    let release: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { std::mem::transmute(*vt.add(2)) };
    unsafe { release(obj) };
}

fn query_dxgi_vram() -> (Option<u64>, Option<u64>, Option<u64>) {
    type CreateFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
    type QueryMemInfoFn = unsafe extern "system" fn(*mut c_void, u32, u32, *mut DxgiQueryVideoMemoryInfo) -> i32;

    static CREATE_FACTORY1: OnceLock<Option<CreateFactory1Fn>> = OnceLock::new();
    let Some(create_factory) = *CREATE_FACTORY1.get_or_init(|| {
        let hmod = unsafe { LoadLibraryA(b"dxgi.dll\0".as_ptr()) };
        if hmod.is_null() {
            return None;
        }
        let p = unsafe { GetProcAddress(hmod, b"CreateDXGIFactory1\0".as_ptr()) }?;
        Some(unsafe { std::mem::transmute::<_, CreateFactory1Fn>(p) })
    }) else {
        return (None, None, None);
    };

    let mut factory: *mut c_void = std::ptr::null_mut();
    if unsafe { create_factory(&IID_IDXGIFACTORY1, &mut factory) } < 0 || factory.is_null() {
        return (None, None, None);
    }

    let mut adapter1: *mut c_void = std::ptr::null_mut();
    let f_vt = unsafe { *(factory as *const *const usize) };
    let enum_adapters1: EnumAdapters1Fn = unsafe { std::mem::transmute(*f_vt.add(12)) };
    if unsafe { enum_adapters1(factory, 0, &mut adapter1) } < 0 || adapter1.is_null() {
        unsafe { com_release(factory) };
        return (None, None, None);
    }

    let mut adapter3: *mut c_void = std::ptr::null_mut();
    let a1_vt = unsafe { *(adapter1 as *const *const usize) };
    let qi: QueryInterfaceFn = unsafe { std::mem::transmute(*a1_vt.add(0)) };
    let res = if unsafe { qi(adapter1, &IID_IDXGIADAPTER3, &mut adapter3) } >= 0 && !adapter3.is_null() {
        let a3_vt = unsafe { *(adapter3 as *const *const usize) };
        let qmi: QueryMemInfoFn = unsafe { std::mem::transmute(*a3_vt.add(14)) };
        let mut local: DxgiQueryVideoMemoryInfo = unsafe { std::mem::zeroed() };
        let mut shared: DxgiQueryVideoMemoryInfo = unsafe { std::mem::zeroed() };
        let local_ok = unsafe { qmi(adapter3, 0, 0, &mut local) } >= 0;
        let shared_ok = unsafe { qmi(adapter3, 0, 1, &mut shared) } >= 0;
        unsafe { com_release(adapter3) };
        (
            local_ok.then_some(local.current_usage >> 20),
            local_ok.then_some(local.budget >> 20),
            shared_ok.then_some(shared.current_usage >> 20),
        )
    } else {
        (None, None, None)
    };

    unsafe {
        com_release(adapter1);
        com_release(factory);
    }
    res
}

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

struct NvmlApi {
    device: *mut c_void,
    shutdown: unsafe extern "C" fn() -> i32,
    get_util: Option<unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32>,
    get_clock: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    get_power: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> i32>,
    get_temp: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
}

unsafe impl Send for NvmlApi {}
unsafe impl Sync for NvmlApi {}

static NVML: OnceLock<Option<NvmlApi>> = OnceLock::new();
static NVML_STOPPED: AtomicBool = AtomicBool::new(false);

fn nvml_api() -> Option<&'static NvmlApi> {
    if NVML_STOPPED.load(Relaxed) {
        return None;
    }
    NVML.get_or_init(|| {
        let hmod = unsafe { LoadLibraryA(b"nvml.dll\0".as_ptr()) };
        if hmod.is_null() {
            return None;
        }
        unsafe {
            let init_p = GetProcAddress(hmod, b"nvmlInit_v2\0".as_ptr())
                .or_else(|| GetProcAddress(hmod, b"nvmlInit\0".as_ptr()))?;
            let shut_p = GetProcAddress(hmod, b"nvmlShutdown\0".as_ptr())?;
            let dev_p = GetProcAddress(hmod, b"nvmlDeviceGetHandleByIndex_v2\0".as_ptr())
                .or_else(|| GetProcAddress(hmod, b"nvmlDeviceGetHandleByIndex\0".as_ptr()))?;

            let init: unsafe extern "C" fn() -> i32 = std::mem::transmute(init_p);
            let shutdown: unsafe extern "C" fn() -> i32 = std::mem::transmute(shut_p);
            let get_dev: unsafe extern "C" fn(u32, *mut *mut c_void) -> i32 = std::mem::transmute(dev_p);

            if init() != 0 {
                return None;
            }
            let mut device: *mut c_void = std::ptr::null_mut();
            if get_dev(0, &mut device) != 0 || device.is_null() {
                shutdown();
                return None;
            }
            let get_util = GetProcAddress(hmod, b"nvmlDeviceGetUtilizationRates\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_clock = GetProcAddress(hmod, b"nvmlDeviceGetClockInfo\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_power = GetProcAddress(hmod, b"nvmlDeviceGetPowerUsage\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_temp = GetProcAddress(hmod, b"nvmlDeviceGetTemperature\0".as_ptr())
                .map(|p| std::mem::transmute(p));

            Some(NvmlApi { device, shutdown, get_util, get_clock, get_power, get_temp })
        }
    })
    .as_ref()
}

/// Samples DXGI VRAM and optional NVIDIA NVML telemetry once per stretch.
/// Safe on non-NVIDIA GPUs and Wine (missing DLLs silently return `None`).
pub fn sample_gpu_telemetry() -> GpuTelemetry {
    let (vram_used_mb, vram_budget_mb, shared_vram_mb) = query_dxgi_vram();
    let mut t = GpuTelemetry {
        vram_used_mb,
        vram_budget_mb,
        shared_vram_mb,
        ..Default::default()
    };
    if let Some(nv) = nvml_api() {
        if let Some(f) = nv.get_util {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            if unsafe { f(nv.device, &mut u) } == 0 {
                t.gpu_util_pct = Some(u.gpu);
            }
        }
        if let Some(f) = nv.get_clock {
            let mut mhz = 0u32;
            // NVML_CLOCK_GRAPHICS = 0
            if unsafe { f(nv.device, 0, &mut mhz) } == 0 {
                t.gpu_clock_mhz = Some(mhz);
            }
        }
        if let Some(f) = nv.get_power {
            let mut mw = 0u32;
            if unsafe { f(nv.device, &mut mw) } == 0 {
                t.gpu_power_w = Some(mw as f64 / 1000.0);
            }
        }
        if let Some(f) = nv.get_temp {
            let mut temp = 0u32;
            // NVML_TEMPERATURE_GPU = 0
            if unsafe { f(nv.device, 0, &mut temp) } == 0 {
                t.gpu_temp_c = Some(temp);
            }
        }
    }
    t
}

/// Releases optional NVML handle cleanly during hot-swap deactivation.
pub fn on_deactivate() {
    if !NVML_STOPPED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        if let Some(Some(nv)) = NVML.get() {
            unsafe { (nv.shutdown)() };
        }
    }
}

#[derive(Default)]
struct Place {
    x: f32,
    y: f32,
    z: f32,
    known: bool,
    player: String,
}

static PLACE: Mutex<Place> = Mutex::new(Place { x: 0.0, y: 0.0, z: 0.0, known: false, player: String::new() });

/// Where the local player stands and their name; from the game thread, twice a second.
pub fn set_place(at: Option<[f32; 3]>, player: Option<&str>) {
    if let Ok(mut p) = PLACE.try_lock() {
        if let Some([x, y, z]) = at {
            (p.x, p.y, p.z, p.known) = (x, y, z, true);
        } else {
            p.known = false;
        }
        if let Some(n) = player.filter(|n| !n.is_empty() && *n != p.player) {
            p.player = n.to_string();
            crate::host::report_player_name(n);
        }
    }
}

struct State {
    base: Option<WindowBase>,
    read: u64,
    hitches: u64,
    prof_ns: u64,
    pending: Vec<String>,
    loads: Vec<String>,
    loading_since: Option<(u64, u64)>,
}

static STATE: Mutex<State> = Mutex::new(State { base: None, read: 0, hitches: 0, prof_ns: 0, pending: Vec::new(), loads: Vec::new(), loading_since: None });

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::in_shootergame()
            && (!crate::bench::is_bench_mode() || crate::has_switch("-arktimeline"))
            && crate::report::telemetry_url("client-timeline").is_some()
    })
}

/// A map started or finished loading (`diag::update_context`).
pub fn on_loading(map: &str, loading: bool) {
    if !enabled() {
        return;
    }
    let Ok(mut st) = STATE.lock() else { return };
    match (loading, st.loading_since) {
        (true, None) => st.loading_since = Some((unix_ms(), read_bytes())),
        (false, Some((t0, r0))) => {
            st.loading_since = None;
            let now = unix_ms();
            let lf = crate::loadfix::file_index_stats();
            let join_ms_field = crate::join_overlay::last_milestones()
                .map(|m| format!(",\"join_phase_ms\":{}", m.to_json()))
                .unwrap_or_default();
            let line = format!(
                "{{\"k\":\"load\",\"t\":{now},\"map\":\"{}\",\"secs\":{:.1},\"read_mb\":{:.0},\"open_read_fast_misses\":{},\"prewarm_completed\":{}{join_ms_field}}}",
                json_escape(map),
                (now - t0) as f64 / 1000.0,
                read_bytes().saturating_sub(r0) as f64 / 1e6,
                lf.open_read_fast_misses,
                lf.prewarm_completed,
            );
            st.loads.push(line);
        }
        _ => {}
    }
}

fn bound_name(w: &Window) -> &'static str {
    let i = (0..3).max_by_key(|&i| w.bound[i]).unwrap_or(0);
    if w.bound[i] == 0 {
        "unknown"
    } else {
        ["game_thread", "render_thread", "gpu"][i]
    }
}

fn arr(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| format!("\"{}\"", json_escape(s))).collect::<Vec<_>>().join(","))
}

/// One 10-second stretch, from the diag thread's heartbeat.
pub fn heartbeat(map: &str, phase: &str, ram_mb: u64, hitches: u64, gt: &Counts, rt: &Counts, prof_ns: u64) {
    if !enabled() {
        return;
    }
    // Symbol names and hardware telemetry sampled off-lock on the diag thread.
    let tops = if gt.samples + rt.samples > 0 { format!(",\"top_gt\":{},\"top_rt\":{}", arr(&top_k_names(gt, 3)), arr(&top_k_names(rt, 3))) } else { String::new() };
    let gpu_hw = sample_gpu_telemetry().to_json_fields();
    let Ok(mut st) = STATE.lock() else { return };
    let Some(w) = crate::hooks::window(&mut st.base) else {
        (st.read, st.hitches, st.prof_ns) = (read_bytes(), hitches, prof_ns);
        return;
    };
    let read = read_bytes();
    let read_mb = read.saturating_sub(st.read) as f64 / 1e6;
    let new_hitches = hitches.saturating_sub(st.hitches);
    let prof_us_per_s = prof_ns.saturating_sub(st.prof_ns) as f64 / 1e3 / w.secs.max(0.001);
    (st.read, st.hitches, st.prof_ns) = (read, hitches, prof_ns);
    if w.frames == 0 {
        return;
    }
    let (place, player) = PLACE.lock().map(|p| ((p.known).then(|| format!(",\"x\":{:.0},\"y\":{:.0},\"z\":{:.0}", p.x, p.y, p.z)), p.player.clone())).unwrap_or_default();
    let p = w.pacing;
    let line = format!(
        "{{\"t\":{},\"s\":{:.1},\"map\":\"{}\",\"phase\":\"{phase}\",\"frames\":{},\"fps\":{:.1},\"p50\":{},\"p95\":{},\"p99\":{},\"max\":{},\
         \"one_pct_low_fps\":{:.1},\"point_one_pct_low_fps\":{:.1},\"p99_9_ms\":{:.2},\"stutter_frames\":{},\"hitches_33ms\":{},\"hitches_100ms\":{},\"freezes_500ms\":{},\
         \"gt\":{:.2},\"rt\":{:.2},\"gpu\":{:.2},\"bound\":\"{}\",\"hitches\":{new_hitches},\"read_mb\":{read_mb:.1},\"ram_mb\":{ram_mb},\
         \"prof_us_per_s\":{prof_us_per_s:.0},\"player\":\"{}\"{}{}{}}}",
        unix_ms(),
        w.secs,
        json_escape(map),
        w.frames,
        w.frames as f64 / w.secs.max(0.001),
        w.pct[0],
        w.pct[1],
        w.pct[2],
        w.pct[3],
        p.one_pct_low_fps,
        p.point_one_pct_low_fps,
        p.p99_9_ms,
        p.stutter_frames,
        p.hitches_33ms,
        p.hitches_100ms,
        p.freezes_500ms,
        w.thread_ms[0],
        w.thread_ms[1],
        w.thread_ms[2],
        bound_name(&w),
        json_escape(&player),
        place.unwrap_or_default(),
        gpu_hw,
        tops,
    );
    st.pending.push(line);
    if st.pending.len() >= 6 {
        let body = chunk(&mut st, &player);
        let _ = uploader().try_send(body);
    }
}

fn chunk(st: &mut State, player: &str) -> String {
    let info = crate::report::machine_json();
    let buckets = std::mem::take(&mut st.pending).join(",");
    let loads = std::mem::take(&mut st.loads).join(",");
    let lf = crate::loadfix::file_index_stats();
    let join_ms_field = crate::join_overlay::last_milestones()
        .map(|m| format!(",\"join_phase_ms\":{}", m.to_json()))
        .unwrap_or_default();
    format!(
        "{{{info},\"player\":\"{}\",\"loadfix\":{{\"open_read_fast_misses\":{},\"prewarm_enqueued\":{},\"prewarm_completed\":{}}}{join_ms_field},\"buckets\":[{buckets}],\"loads\":[{loads}]}}",
        json_escape(player),
        lf.open_read_fast_misses,
        lf.prewarm_enqueued,
        lf.prewarm_completed,
    )
}

/// The one thread that posts chunks; a chunk that fails waits for the next launch.
fn uploader() -> &'static SyncSender<String> {
    static TX: OnceLock<SyncSender<String>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx): (SyncSender<String>, Receiver<String>) = sync_channel(16);
        let _ = std::thread::Builder::new().name("ark-render-timeline".into()).spawn(move || {
            let Some((url, token)) = crate::report::telemetry_url("client-timeline") else { return };
            for body in rx {
                if crate::host::is_deactivated() {
                    break;
                }
                if crate::report::post_json(&url, &token, body.as_bytes()) {
                    crate::log(&format!("timeline: posted {} B to {url}", body.len()));
                    crate::diag::event("timeline_posted", &format!("{} B", body.len()), "");
                } else {
                    crate::log(&format!("timeline: post failed, queued {} B for next launch", body.len()));
                    crate::diag::event("timeline_failed", "queued for next launch", "");
                    crate::report::queue_pending("timeline", &body);
                }
            }
        });
        tx
    })
}

/// What is left at a clean close goes to `ark-reports/` for the next launch to send.
pub fn finalize() {
    if !enabled() {
        return;
    }
    let Ok(mut st) = STATE.lock() else { return };
    if st.pending.is_empty() && st.loads.is_empty() {
        return;
    }
    let n_buckets = st.pending.len();
    let n_loads = st.loads.len();
    let player = PLACE.lock().map(|p| p.player.clone()).unwrap_or_default();
    let body = chunk(&mut st, &player);
    crate::report::queue_pending("timeline", &body);
    crate::log(&format!("timeline: queued {n_buckets} bucket(s) and {n_loads} load(s) for next launch"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_telemetry_formats_present_fields_and_gracefully_handles_missing_nvml_or_dxgi() {
        let empty = GpuTelemetry::default();
        assert_eq!(empty.to_json_fields(), "");

        let full = GpuTelemetry {
            vram_used_mb: Some(6144),
            vram_budget_mb: Some(15360),
            shared_vram_mb: Some(512),
            gpu_util_pct: Some(87),
            gpu_clock_mhz: Some(2520),
            gpu_power_w: Some(214.5),
            gpu_temp_c: Some(68),
        };
        let j = full.to_json_fields();
        assert!(j.contains("\"vram_used_mb\":6144"));
        assert!(j.contains("\"vram_budget_mb\":15360"));
        assert!(j.contains("\"shared_vram_mb\":512"));
        assert!(j.contains("\"gpu_util_pct\":87"));
        assert!(j.contains("\"gpu_clock_mhz\":2520"));
        assert!(j.contains("\"gpu_power_w\":214.5"));
        assert!(j.contains("\"gpu_temp_c\":68"));

        // Safe fallback probe under Wine / non-NVIDIA hosts must never panic or crash.
        let probed = sample_gpu_telemetry();
        let _ = probed.to_json_fields();
    }
}
