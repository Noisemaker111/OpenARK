//! Per-phase session performance accumulator, hardware detection, and TXT/JSON report writer.
pub(crate) use super::telemetry::{post_json, telemetry_url};
pub use super::telemetry::upload_pending;
use super::telemetry::read_telemetry_config;
use ark_loader_abi::shared::sanitize_machine_name;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};


use crate::diag::{json_escape, top_chains, top_k_inclusive_names, top_k_names};
use crate::hooks;
use crate::sampler::Counts;
use crate::ue::redact_secrets;

#[repr(C)]
struct DisplayDeviceA {
    cb: u32,
    device_name: [u8; 32],
    device_string: [u8; 128],
    state_flags: u32,
    device_id: [u8; 128],
    device_key: [u8; 128],
}

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumDisplayDevicesA(lp_device: *const u8, i_dev_num: u32, lp_display_device: *mut DisplayDeviceA, dw_flags: u32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Menu = 0,
    Loading = 1,
    InBody = 2,
}

impl Phase {
    pub fn from_flags(loading: bool, in_body: bool) -> Self {
        if loading {
            Self::Loading
        } else if in_body {
            Self::InBody
        } else {
            Self::Menu
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Menu => "menu",
            Self::Loading => "loading",
            Self::InBody => "in_body",
        }
    }
}

#[derive(Default)]
struct PhaseAccum {
    heartbeats: u64,
    frame_samples: Vec<u32>,
    gt_sum: f64,
    rt_sum: f64,
    gpu_sum: f64,
    draws_sum: u64,
    mergeable_sum: u64,
    resolves_sum: u64,
    queries_sum: u64,
    bound: [u64; 4], // [gpu, game_thread, render_thread, stalled]
    gt_counts: Counts,
    rt_counts: Counts,
}

impl PhaseAccum {
    fn record(
        &mut self,
        frame_ms: u64,
        gt_ms: f64,
        rt_ms: f64,
        gpu_ms: f64,
        bottleneck: &str,
        rhi: (u64, u64, u64, u64),
        gt_diff: &Counts,
        rt_diff: &Counts,
    ) {
        self.heartbeats += 1;
        if self.frame_samples.len() < 4096 {
            self.frame_samples.push(frame_ms.min(u32::MAX as u64) as u32);
        }
        self.gt_sum += gt_ms;
        self.rt_sum += rt_ms;
        self.gpu_sum += gpu_ms;
        self.draws_sum += rhi.0;
        self.resolves_sum += rhi.1;
        self.queries_sum += rhi.2;
        self.mergeable_sum += rhi.3;
        let bi = match bottleneck {
            "gpu" => 0,
            "game_thread" => 1,
            "render_thread" => 2,
            _ => 3,
        };
        self.bound[bi] += 1;
        self.gt_counts.add_assign(gt_diff);
        self.rt_counts.add_assign(rt_diff);
    }

    fn percentiles(&self) -> (u32, u32, u32, u32) {
        if self.frame_samples.is_empty() {
            return (0, 0, 0, 0);
        }
        let mut s = self.frame_samples.clone();
        s.sort_unstable();
        let at = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
        (at(0.5), at(0.95), at(0.99), *s.last().unwrap_or(&0))
    }

    fn dominant_bottleneck(&self) -> &'static str {
        const NAMES: [&str; 4] = ["gpu", "game_thread", "render_thread", "stalled_io_or_wait"];
        let mut best = 0usize;
        for i in 1..4 {
            if self.bound[i] > self.bound[best] {
                best = i;
            }
        }
        if self.bound[best] == 0 { "unknown" } else { NAMES[best] }
    }
}

#[derive(Clone)]
struct HitchEntry {
    t_ms: u64,
    frame_ms: u64,
    gt_ms: f64,
    rt_ms: f64,
    gpu_ms: f64,
    place: String,
    bottleneck: String,
    chain: String,
}

#[derive(Clone)]
struct MachineInfo {
    session_id: String,
    machine: String,
    gpu: String,
    cpu_cores: usize,
    total_ram_gb: u64,
}

struct SessionState {
    phases: [PhaseAccum; 3],
    maps: Vec<String>,
    peak_ram_mb: u64,
    hitch_total: u64,
    worst_hitches: Vec<HitchEntry>,
    errors: Vec<String>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            phases: [PhaseAccum::default(), PhaseAccum::default(), PhaseAccum::default()],
            maps: Vec::new(),
            peak_ram_mb: 0,
            hitch_total: 0,
            worst_hitches: Vec::new(),
            errors: Vec::new(),
        }
    }
}

static MACHINE: OnceLock<MachineInfo> = OnceLock::new();
static SESSION: OnceLock<Mutex<SessionState>> = OnceLock::new();
static FINALIZED: AtomicBool = AtomicBool::new(false);

fn state() -> &'static Mutex<SessionState> {
    SESSION.get_or_init(|| Mutex::new(SessionState::new()))
}

fn cstr_to_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

fn detect_gpu() -> String {
    for i in 0..8u32 {
        let mut dd: DisplayDeviceA = unsafe { std::mem::zeroed() };
        dd.cb = std::mem::size_of::<DisplayDeviceA>() as u32;
        if unsafe { EnumDisplayDevicesA(std::ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        // DISPLAY_DEVICE_PRIMARY_DEVICE = 0x4, DISPLAY_DEVICE_ACTIVE = 0x1
        let name = cstr_to_string(&dd.device_string);
        if !name.is_empty() && (dd.state_flags & 0x4) != 0 {
            return name;
        }
    }
    let mut dd: DisplayDeviceA = unsafe { std::mem::zeroed() };
    dd.cb = std::mem::size_of::<DisplayDeviceA>() as u32;
    if unsafe { EnumDisplayDevicesA(std::ptr::null(), 0, &mut dd, 0) } != 0 {
        let name = cstr_to_string(&dd.device_string);
        if !name.is_empty() {
            return name;
        }
    }
    "unknown".to_string()
}

fn detect_ram_gb() -> u64 {
    let mut ms: MemoryStatusEx = unsafe { std::mem::zeroed() };
    ms.dw_length = std::mem::size_of::<MemoryStatusEx>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
        (ms.ull_total_phys + (512 * 1024 * 1024)) / (1024 * 1024 * 1024)
    } else {
        0
    }
}


/// The session's identity fields, as JSON members (no braces).
pub(crate) fn machine_json() -> String {
    let info = machine_info();
    let renderer = crate::ue::renderer_name();
    format!(
        "\"session_id\":\"{}\",\"machine\":\"{}\",\"gpu\":\"{}\",\"renderer\":\"{renderer}\",\"loader_version\":{},\"payload_version\":{}",
        json_escape(&info.session_id),
        json_escape(&info.machine),
        json_escape(&info.gpu),
        crate::host::loader_version(),
        crate::host::payload_version(),
    )
}

/// Keeps `body` in `ark-reports/` for the next launch's `upload_pending`.
pub(crate) fn queue_pending(kind: &str, body: &str) {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = crate::exe_dir().join("ark-reports");
    let _ = std::fs::create_dir_all(&dir);
    let n = N.fetch_add(1, Relaxed);
    let _ = std::fs::write(dir.join(format!("pending-{kind}-{}-{n}.json", machine_info().session_id)), body);
}

fn machine_info() -> &'static MachineInfo {
    MACHINE.get_or_init(|| {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let pid = std::process::id() as u64;
        let mut h = secs.wrapping_mul(0x9E3779B97F4A7C15) ^ pid.wrapping_mul(0xBF58476D1CE4E5B9);
        h ^= h >> 30;
        let session_id = format!("{secs:08x}-{:08x}", (h & 0xFFFF_FFFF) as u32);
        let label = read_telemetry_config().and_then(|c| c.label);
        MachineInfo {
            session_id,
            machine: sanitize_machine_name(label.as_deref()),
            gpu: detect_gpu(),
            cpu_cores: std::thread::available_parallelism().map_or(0, |n| n.get()),
            total_ram_gb: detect_ram_gb(),
        }
    })
}

pub fn record_heartbeat(
    map: &str,
    loading: bool,
    in_body: bool,
    frame_ms: u64,
    gt_ms: f64,
    rt_ms: f64,
    gpu_ms: f64,
    bottleneck: &str,
    ram_mb: u64,
    rhi: (u64, u64, u64, u64),
    gt_diff: &Counts,
    rt_diff: &Counts,
) {
    let phase = Phase::from_flags(loading, in_body);
    if let Ok(mut st) = state().try_lock() {
        if !map.is_empty() && !map.eq_ignore_ascii_case("ShooterEntry") && !st.maps.iter().any(|m| m == map) {
            st.maps.push(map.to_string());
        }
        st.peak_ram_mb = st.peak_ram_mb.max(ram_mb);
        st.phases[phase as usize].record(frame_ms, gt_ms, rt_ms, gpu_ms, bottleneck, rhi, gt_diff, rt_diff);
    }
}

pub fn record_hitch(
    t_ms: u64,
    frame_ms: u64,
    gt_ms: f64,
    rt_ms: f64,
    gpu_ms: f64,
    map: &str,
    loading: bool,
    in_body: bool,
    bottleneck: &str,
    chain: &str,
    gt_diff: &Counts,
    rt_diff: &Counts,
) {
    let phase = Phase::from_flags(loading, in_body);
    let place = format!("{}/{}", if map.is_empty() { "?" } else { map }, phase.name());
    if let Ok(mut st) = state().try_lock() {
        st.hitch_total += 1;
        st.phases[phase as usize].gt_counts.add_assign(gt_diff);
        st.phases[phase as usize].rt_counts.add_assign(rt_diff);
        let entry = HitchEntry {
            t_ms,
            frame_ms,
            gt_ms,
            rt_ms,
            gpu_ms,
            place,
            bottleneck: bottleneck.to_string(),
            chain: chain.to_string(),
        };
        st.worst_hitches.push(entry);
        st.worst_hitches.sort_by(|a, b| b.frame_ms.cmp(&a.frame_ms));
        st.worst_hitches.truncate(15);
    }
}

pub fn record_error(msg: &str) {
    if let Ok(mut st) = state().try_lock() {
        if st.errors.len() < 30 {
            st.errors.push(redact_secrets(msg));
        }
    }
}

fn fmt_str_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (i, s) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&json_escape(s));
        out.push('"');
    }
    out.push(']');
    out
}

fn build_reports(exit_reason: &str) -> (String, String) {
    let info = machine_info();
    let dur_s = crate::diag::elapsed_ms() / 1000;
    let rhi = hooks::session_rhi_summary();
    let lf = crate::loadfix::file_index_stats();
    let join_ms = crate::join_overlay::last_milestones();
    let st = state().lock().unwrap_or_else(|e| e.into_inner());

    // Build JSON + clean plain-text report in one pass.
    let mut txt = String::with_capacity(4096);
    txt.push_str(&format!(
        "=== ARK SPEEDUP SESSION REPORT ({exit_reason}) ===\r\n\
         Session:  {}\r\n\
         PC / GPU: {} | {} | {} CPU cores | {} GB RAM (peak {} MB)\r\n\
         Duration: {}m {}s | Renderer: {} | Maps: {}\r\n\
         Overall:  {} frames | p50 {}ms ({:.0} FPS) | p95 {}ms | p99 {}ms | p99.9 {:.1}ms | 1% low {:.1} FPS | 0.1% low {:.1} FPS | GT {:.1}ms | RT {:.1}ms | GPU {:.1}ms\r\n\
         Pacing:   stutters(>2x) {} | hitches >=33ms {} | >=100ms {} | freezes >=500ms {} | LoadFix: {} fast-misses, {} prewarmed, {} mem-hits ({} unique, {:.0} MB read, {} mod-skips)\r\n\
         RHI/f:    {:.0} draws ({:.0} mergeable), {:.0} queries, {:.2}ms RHI CPU | Hitches (>100ms): {}\r\n",
        info.session_id,
        info.machine,
        info.gpu,
        info.cpu_cores,
        info.total_ram_gb,
        st.peak_ram_mb,
        dur_s / 60,
        dur_s % 60,
        rhi.renderer,
        if st.maps.is_empty() { "menu-only".to_string() } else { st.maps.join(", ") },
        rhi.frames,
        rhi.ms_p50,
        rhi.fps_median,
        rhi.ms_p95,
        rhi.ms_p99,
        rhi.pacing.p99_9_ms,
        rhi.pacing.one_pct_low_fps,
        rhi.pacing.point_one_pct_low_fps,
        rhi.game_ms,
        rhi.render_ms,
        rhi.gpu_ms,
        rhi.pacing.stutter_frames,
        rhi.pacing.hitches_33ms,
        rhi.pacing.hitches_100ms,
        rhi.pacing.freezes_500ms,
        lf.open_read_fast_misses,
        lf.prewarm_completed,
        lf.mem_cache_hits,
        lf.unique_assets_opened,
        lf.total_bytes_read as f64 / (1024.0 * 1024.0),
        lf.same_mod_skips,
        rhi.draws_pf,
        rhi.mergeable_pf,
        rhi.queries_pf,
        rhi.rhi_ms,
        st.hitch_total,
    ));

    let mut phases_json = String::from("{");
    for (idx, phase) in [Phase::Menu, Phase::Loading, Phase::InBody].iter().enumerate() {
        let p = &st.phases[idx];
        let n = p.heartbeats.max(1) as f64;
        let (p50, p95, p99, max_ms) = p.percentiles();
        let gt_avg = p.gt_sum / n;
        let rt_avg = p.rt_sum / n;
        let gpu_avg = p.gpu_sum / n;
        let draws_avg = p.draws_sum as f64 / n;
        let merge_avg = p.mergeable_sum as f64 / n;
        let res_avg = p.resolves_sum as f64 / n;
        let qry_avg = p.queries_sum as f64 / n;
        let dom = p.dominant_bottleneck();
        let gt_chains = top_chains(&p.gt_counts, 8);
        let rt_chains = top_chains(&p.rt_counts, 6);
        let gt_top = top_k_names(&p.gt_counts, if *phase == Phase::Loading { 20 } else { 8 });
        let gt_incl = if *phase == Phase::Loading {
            top_k_inclusive_names(&p.gt_counts, 15)
        } else {
            Vec::new()
        };
        let rt_top = top_k_names(&p.rt_counts, 6);

        if idx > 0 {
            phases_json.push(',');
        }
        let gt_incl_json = if gt_incl.is_empty() {
            String::new()
        } else {
            format!(",\"top_gt_incl\":{}", fmt_str_array(&gt_incl))
        };
        phases_json.push_str(&format!(
            "\"{}\":{{\"heartbeats\":{},\"approx_s\":{},\"p50_ms\":{p50},\"p95_ms\":{p95},\"p99_ms\":{p99},\"max_ms\":{max_ms},\
             \"gt_ms\":{gt_avg:.2},\"rt_ms\":{rt_avg:.2},\"gpu_ms\":{gpu_avg:.2},\"bottleneck\":\"{dom}\",\
             \"draws_pf\":{draws_avg:.0},\"mergeable_pf\":{merge_avg:.0},\"resolves_pf\":{res_avg:.0},\"queries_pf\":{qry_avg:.0},\
             \"gt_samples\":{},\"rt_samples\":{},\"gt_chains\":{},\"rt_chains\":{},\"top_gt\":{}{gt_incl_json},\"top_rt\":{}}}",
            phase.name(),
            p.heartbeats,
            p.heartbeats * 10,
            p.gt_counts.samples,
            p.rt_counts.samples,
            fmt_str_array(&gt_chains),
            fmt_str_array(&rt_chains),
            fmt_str_array(&gt_top),
            fmt_str_array(&rt_top),
        ));

        if p.heartbeats > 0 || p.gt_counts.samples > 0 {
            txt.push_str(&format!(
                "\r\n--- PHASE: {} (~{}s, bound by {dom}) ---\r\n\
                 Frame p50/p95/max: {p50}/{p95}/{max_ms}ms | GT {gt_avg:.1}ms | RT {rt_avg:.1}ms | GPU {gpu_avg:.1}ms\r\n\
                 RHI/f: {draws_avg:.0} draws ({merge_avg:.0} mergeable), {res_avg:.0} resolves, {qry_avg:.0} queries\r\n",
                phase.name().to_uppercase(),
                p.heartbeats * 10,
            ));
            if !gt_chains.is_empty() {
                txt.push_str("  GameThread chains:\r\n");
                for c in gt_chains.iter().take(6) {
                    txt.push_str(&format!("    - {c}\r\n"));
                }
            }
            if !rt_chains.is_empty() {
                txt.push_str("  RenderThread chains:\r\n");
                for c in rt_chains.iter().take(4) {
                    txt.push_str(&format!("    - {c}\r\n"));
                }
            }
        }
    }
    phases_json.push('}');

    let mut top_rhi_json = String::from("[");
    if !rhi.top_rhi.is_empty() {
        txt.push_str("\r\n--- TOP RHI CALLS ---\r\n");
    }
    for (i, (name, calls, us)) in rhi.top_rhi.iter().enumerate() {
        if i > 0 {
            top_rhi_json.push(',');
        }
        top_rhi_json.push_str(&format!(
            "{{\"name\":\"{}\",\"calls_pf\":{calls:.1},\"us_pf\":{us:.1}}}",
            json_escape(name),
        ));
        txt.push_str(&format!("  {name}: {calls:.1}/f ({us:.1} us/f)\r\n"));
    }
    top_rhi_json.push(']');

    let mut hitches_json = String::from("[");
    if !st.worst_hitches.is_empty() {
        txt.push_str("\r\n--- WORST HITCHES ---\r\n");
    }
    for (i, h) in st.worst_hitches.iter().enumerate() {
        if i > 0 {
            hitches_json.push(',');
        }
        hitches_json.push_str(&format!(
            "{{\"t_ms\":{},\"frame_ms\":{},\"gt_ms\":{:.1},\"rt_ms\":{:.1},\"gpu_ms\":{:.1},\"place\":\"{}\",\"bottleneck\":\"{}\",\"chain\":\"{}\"}}",
            h.t_ms,
            h.frame_ms,
            h.gt_ms,
            h.rt_ms,
            h.gpu_ms,
            json_escape(&h.place),
            json_escape(&h.bottleneck),
            json_escape(&h.chain),
        ));
        txt.push_str(&format!(
            "  [+{}s] {}ms ({}, {}) {}\r\n",
            h.t_ms / 1000,
            h.frame_ms,
            h.place,
            h.bottleneck,
            h.chain,
        ));
    }
    hitches_json.push(']');

    if !st.errors.is_empty() {
        txt.push_str("\r\n--- ERRORS / CRASHES ---\r\n");
        for e in &st.errors {
            txt.push_str(&format!("  - {e}\r\n"));
        }
    }

    let json = format!(
        "{{\"session_id\":\"{}\",\"machine\":\"{}\",\"gpu\":\"{}\",\"cpu_cores\":{},\"total_ram_gb\":{},\"peak_ram_mb\":{},\
         \"loader_version\":{},\"payload_version\":{},\
         \"duration_s\":{dur_s},\"exit_reason\":\"{}\",\"renderer\":\"{}\",\"maps\":{},",
        json_escape(&info.session_id),
        json_escape(&info.machine),
        json_escape(&info.gpu),
        info.cpu_cores,
        info.total_ram_gb,
        st.peak_ram_mb,
        crate::host::loader_version(),
        crate::host::payload_version(),
        json_escape(exit_reason),
        json_escape(rhi.renderer),
        fmt_str_array(&st.maps),
    );
    let join_ms_json = join_ms
        .as_ref()
        .map(|m| format!(",\"join_phase_ms\":{}", m.to_json()))
        .unwrap_or_default();
    let json = format!(
        "{json}\
         \"overall\":{{\"frames\":{},\"p50_ms\":{},\"p95_ms\":{},\"p99_ms\":{},\"p99_9_ms\":{:.2},\"fps_median\":{:.1},\
         \"one_pct_low_fps\":{:.1},\"point_one_pct_low_fps\":{:.1},\"stutter_frames\":{},\"hitches_33ms\":{},\"hitches_100ms\":{},\"freezes_500ms\":{},\
         \"gt_ms\":{:.2},\"rt_ms\":{:.2},\"gpu_ms\":{:.2},\"bound_gt_pct\":{:.0},\"bound_rt_pct\":{:.0},\"bound_gpu_pct\":{:.0},\
         \"draws_pf\":{:.0},\"mergeable_pf\":{:.0},\"queries_pf\":{:.0},\"rhi_ms\":{:.2},\"hitches\":{}}},\
         \"loadfix\":{{\"open_read_fast_misses\":{},\"prewarm_enqueued\":{},\"prewarm_completed\":{},\"assets_opened\":{},\"unique_assets_opened\":{},\"mem_cache_hits\":{},\"mem_cache_misses\":{},\"mem_cache_sync_reads\":{},\"total_bytes_read\":{},\"finish_incremental_sweeps\":{},\"finish_full_sweeps\":{},\"same_mod_skips\":{}}}{join_ms_json},\
         \"phases\":{phases_json},\"top_rhi\":{top_rhi_json},\"worst_hitches\":{hitches_json},\"errors\":{}}}",
        rhi.frames,
        rhi.ms_p50,
        rhi.ms_p95,
        rhi.ms_p99,
        rhi.pacing.p99_9_ms,
        rhi.fps_median,
        rhi.pacing.one_pct_low_fps,
        rhi.pacing.point_one_pct_low_fps,
        rhi.pacing.stutter_frames,
        rhi.pacing.hitches_33ms,
        rhi.pacing.hitches_100ms,
        rhi.pacing.freezes_500ms,
        rhi.game_ms,
        rhi.render_ms,
        rhi.gpu_ms,
        rhi.bound_pct[0],
        rhi.bound_pct[1],
        rhi.bound_pct[2],
        rhi.draws_pf,
        rhi.mergeable_pf,
        rhi.queries_pf,
        rhi.rhi_ms,
        st.hitch_total,
        lf.open_read_fast_misses,
        lf.prewarm_enqueued,
        lf.prewarm_completed,
        lf.assets_opened,
        lf.unique_assets_opened,
        lf.mem_cache_hits,
        lf.mem_cache_misses,
        lf.mem_cache_sync_reads,
        lf.total_bytes_read,
        lf.finish_incremental_sweeps,
        lf.finish_full_sweeps,
        lf.same_mod_skips,
        fmt_str_array(&st.errors),
    );

    (txt, json)
}


fn write(exit_reason: &str) {
    let (txt, json) = build_reports(exit_reason);
    let dir = crate::exe_dir();
    let _ = std::fs::write(dir.join("ark-session-report.txt"), &txt);
    let _ = std::fs::write(dir.join("ark-session-report.json"), &json);
    let rep_dir = dir.join("ark-reports");
    let _ = std::fs::create_dir_all(&rep_dir);
    let id = &machine_info().session_id;
    let _ = std::fs::write(rep_dir.join(format!("session-{id}.txt")), &txt);
    if read_telemetry_config().is_some() {
        let _ = std::fs::write(rep_dir.join(format!("pending-{id}.json")), &json);
    }
    crate::log(&format!("diag: session report written to ark-session-report.txt (exit={exit_reason})"));
}

/// Writes the final session report on clean close (`UGameEngine::PreExit`).
pub fn finalize(exit_reason: &str) {
    let allow_bench = crate::has_switch("-arktimeline");
    if !crate::in_shootergame() || (crate::bench::is_bench_mode() && !allow_bench) || FINALIZED.swap(true, Relaxed) {
        return;
    }
    crate::diag::flush_final_sample();
    write(exit_reason);
    crate::timeline::finalize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_accum_computes_percentiles_and_dominant_bottleneck() {
        let mut p = PhaseAccum::default();
        let empty = Counts::default();
        for ms in [10, 12, 15, 20, 100] {
            p.record(ms, 8.0, 4.0, 12.0, "gpu", (500, 10, 20, 100), &empty, &empty);
        }
        assert_eq!(p.percentiles(), (15, 100, 100, 100));
        assert_eq!(p.dominant_bottleneck(), "gpu");
    }
}
