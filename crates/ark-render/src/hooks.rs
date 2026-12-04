//! Every slot of both RHI tables runs through a generated wrapper that reports here.
//! That gives two things on any normal play session, with nothing to start by hand:
//! - `ark-render-profile.txt`: frame times, and how much of each frame the renderer's
//!   own calls take, per method. If renderer calls are a small part of a slow frame,
//!   the time is in the game thread or the GPU, not here.
//! - `ark-render-shaders/`: every shader the game creates, as the DXBC it hands the
//!   driver. That set is what the DXBC -> SPIR-V translator has to cover.
use crate::rhi;
use crate::rhi_table::Swapped;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

const TABLES: [&[rhi::Slot]; 2] = [&rhi::dynamic_rhi::TABLE, &rhi::command_context::TABLE];
const MAX_SLOTS: usize = 256;

struct Stats {
    calls: [[AtomicU64; MAX_SLOTS]; 2],
    nanos: [[AtomicU64; MAX_SLOTS]; 2],
}

static ORIGINAL: [OnceLock<&'static [usize]>; 2] = [OnceLock::new(), OnceLock::new()];
static STATS: Stats = Stats {
    calls: [const { [const { AtomicU64::new(0) }; MAX_SLOTS] }; 2],
    nanos: [const { [const { AtomicU64::new(0) }; MAX_SLOTS] }; 2],
};
static START: OnceLock<Instant> = OnceLock::new();
static SHADER_SLOTS: OnceLock<Vec<bool>> = OnceLock::new();
static END_FRAME_SLOT: OnceLock<usize> = OnceLock::new();
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_NS: AtomicU64 = AtomicU64::new(0);
/// Frame-time histogram in 1 ms buckets up to 250 ms (last bucket: slower).
static FRAME_MS: [AtomicU64; 251] = [const { AtomicU64::new(0) }; 251];

/// The engine's own `stat unit` numbers (game thread, render thread, GPU, in CPU
/// cycles of the last frame), read each frame so the profile says which one sets the
/// frame time without anyone typing a console command.
struct EngineTimes {
    cycles: [usize; 3],
    seconds_per_cycle: usize,
}
static ENGINE_TIMES: OnceLock<Option<EngineTimes>> = OnceLock::new();
static THREAD_NS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BOUND_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const THREAD_NAMES: [&str; 3] = ["game thread", "render thread", "GPU"];

/// Frames between profile writes: about 10 s at 60 fps, 60 s at 10 fps.
const WRITE_EVERY: u64 = 600;

fn now_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

pub fn install(d: Swapped, c: Swapped) {
    START.get_or_init(Instant::now);
    SHADER_SLOTS.get_or_init(|| {
        rhi::dynamic_rhi::TABLE
            .iter()
            .map(|s| s.name.starts_with("RHICreate") && s.name.contains("Shader") && s.signature.contains("TArray<unsigned char"))
            .collect()
    });
    END_FRAME_SLOT.get_or_init(|| rhi::command_context::slot::RHIEndFrame);
    ENGINE_TIMES.get_or_init(|| {
        let s = crate::symbols()?;
        let at = |name: &str| s.rva(name).map(|r| crate::exe_base() + r as usize);
        Some(EngineTimes {
            cycles: [at("?GGameThreadTime@@3IA")?, at("?GRenderThreadTime@@3IA")?, at("?GGPUFrameTime@@3IA")?],
            seconds_per_cycle: at("?SecondsPerCycle@FGenericPlatformTime@@1NA")?,
        })
    });
    for (i, (sw, wrappers)) in [(d, &rhi::dynamic_rhi::wrap::all()[..]), (c, &rhi::command_context::wrap::all()[..])]
        .into_iter()
        .enumerate()
    {
        ORIGINAL[i].set(sw.original).ok();
        sw.table.copy_from_slice(wrappers);
    }
}

pub fn original(table: usize, slot: usize) -> usize {
    ORIGINAL[table].get().expect("hooks installed")[slot]
}

pub fn enter(table: usize, slot: usize, a0: *mut core::ffi::c_void) -> u64 {
    if table == 0 && SHADER_SLOTS.get().is_some_and(|s| s[slot]) && !a0.is_null() {
        save_shader(a0);
    }
    now_ns()
}

pub fn leave(table: usize, slot: usize, t0: u64) {
    let t1 = now_ns();
    STATS.calls[table][slot].fetch_add(1, Relaxed);
    STATS.nanos[table][slot].fetch_add(t1 - t0, Relaxed);
    if table == 1 && END_FRAME_SLOT.get() == Some(&slot) {
        let prev = LAST_FRAME_NS.swap(t1, Relaxed);
        if prev != 0 {
            FRAME_MS[(((t1 - prev) / 1_000_000) as usize).min(250)].fetch_add(1, Relaxed);
        }
        if let Some(Some(e)) = ENGINE_TIMES.get() {
            let spc = unsafe { *(e.seconds_per_cycle as *const f64) };
            let ns = e.cycles.map(|a| (unsafe { *(a as *const u32) } as f64 * spc * 1e9) as u64);
            for (acc, v) in THREAD_NS.iter().zip(ns) {
                acc.fetch_add(v, Relaxed);
            }
            let slowest = (0..3).max_by_key(|&i| ns[i]).unwrap_or(0);
            BOUND_BY[slowest].fetch_add(1, Relaxed);
        }
        if FRAMES.fetch_add(1, Relaxed) % WRITE_EVERY == WRITE_EVERY - 1 {
            write_profile();
        }
    }
}

/// `TArray<uint8>`: data pointer, then element count.
fn save_shader(array: *mut core::ffi::c_void) {
    let (data, len) = unsafe { (*(array as *const *const u8), *((array as *const u8).add(8) as *const i32)) };
    if data.is_null() || len < 4 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len as usize) };
    let Some(start) = bytes.windows(4).position(|w| w == b"DXBC") else { return };
    // Only the container itself, so the name matches what the offline tools print.
    let Some(len) = dxbc::container_len(&bytes[start..]) else { return };
    let blob = &bytes[start..start + len];
    let hash = dxbc::hash(blob);
    let dir = crate::exe_dir().join("ark-render-shaders");
    let path = dir.join(format!("{hash:016x}.dxbc"));
    if !path.exists() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(path, blob);
    }
}

fn write_profile() {
    let frames = FRAMES.load(Relaxed).max(1);
    let hist: Vec<u64> = FRAME_MS.iter().map(|a| a.load(Relaxed)).collect();
    let n: u64 = hist.iter().sum();
    let pct = |p: f64| {
        let target = (n as f64 * p) as u64;
        let mut acc = 0;
        hist.iter().position(|&c| {
            acc += c;
            acc > target
        })
        .unwrap_or(250)
    };
    let mut rows = vec![];
    let mut rhi_ns = 0u64;
    for (t, table) in TABLES.iter().enumerate() {
        for s in table.iter() {
            let ns = STATS.nanos[t][s.index].load(Relaxed);
            rhi_ns += ns;
            rows.push((ns, STATS.calls[t][s.index].load(Relaxed), s.name));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let wall_ms = now_ns() as f64 / 1e6;
    let mut out = format!(
        "frames {frames}, over {:.0} s\nframe time: median {} ms, 95th {} ms, 99th {} ms (fps median {:.0})\n\
         renderer calls: {:.2} ms per frame of {:.2} ms per frame\n\nmethod  calls/frame  us/frame\n",
        wall_ms / 1000.0,
        pct(0.5),
        pct(0.95),
        pct(0.99),
        1000.0 / pct(0.5).max(1) as f64,
        rhi_ns as f64 / 1e6 / frames as f64,
        wall_ms / frames as f64,
    );
    if matches!(ENGINE_TIMES.get(), Some(Some(_))) {
        out += "\nengine's own split (what `stat unit` shows), average ms and share of frames it was the slowest:\n";
        for i in 0..3 {
            out += &format!(
                "{}  {:.2} ms  {:.0}%\n",
                THREAD_NAMES[i],
                THREAD_NS[i].load(Relaxed) as f64 / 1e6 / frames as f64,
                BOUND_BY[i].load(Relaxed) as f64 * 100.0 / frames as f64
            );
        }
        out += "\n";
    }
    for (ns, calls, name) in rows.iter().take(40) {
        out += &format!("{name}  {:.1}  {:.1}\n", *calls as f64 / frames as f64, *ns as f64 / 1e3 / frames as f64);
    }
    let _ = std::fs::write(crate::exe_dir().join("ark-render-profile.txt"), out);
}
