//! Swap headroom, where the kernel takes its next swap slot, and what paging out costs the reclaim thread.
//!
//! `MADV_PAGEOUT` pays the kernel for two things per page: a swap slot, and with zswap a zstd
//! compression. Compression costs ~5-7 ms of kernel CPU per MB of game heap on the game host (zero
//! pages, which zswap stores without compressing, ~1 ms/MB). Slots are the trap: kernel 6.8 finds a
//! free slot on a nearly full device by scanning that device's whole swap map, so once the
//! highest-priority device that still has room is within a few MB of full, or is full while other
//! processes keep freeing slots on it, every page pays a scan. Measured on the host (Stage 88,
//! zero pages so nothing is compressed): ~1 ms/MB with 1.3 GB free on the target device, 2.6 ms/MB
//! at 86 MB free, 9 ms/MB at 22 MB, then 195-703 ms/MB at the edge. TheIsland boot passes (2.4-3.9
//! GB) cost 5-9 ms/MB away from the edge and 40-70 ms/MB at it: 111 s of one core instead of ~18 s.
//! Drift passes that page out pages which kept their slot in the swap cache stayed at 3-8 ms/MB in
//! the same minutes. The kernel's allocator is not ours to change (a host with its empty swap
//! partitions above the nearly full swapfiles, or kernel 6.12+, has no edge), so a pass measures
//! its own CPU per MB and pauses when it passes [`COST_PAUSE_MS_PER_MB`]; it finishes the same
//! reclaim at the normal cost once the edge has passed.
use std::time::{Duration, Instant};

/// Default safe free-swap floor (2 GiB): stop calling `MADV_PAGEOUT` before saturating the swapfile
/// or forcing zswap writeback onto slow disk swap. Override via `ARKFIX_SWAP_FLOOR_MB`.
pub const DEFAULT_SWAP_FREE_FLOOR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Stop paging out before zswap hits its `accept_threshold_percent` (90%) and spills to disk swap.
pub const ZSWAP_POOL_CEILING_PCT: u64 = 85;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwapMemInfo {
    pub mem_total_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub zswap_bytes: u64,
    pub zswapped_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapHeadroom {
    Ok,
    NoSwap,
    SwapFreeLow { free_bytes: u64, floor_bytes: u64 },
    ZswapPoolHigh { zswap_bytes: u64, ceiling_bytes: u64 },
}

impl SwapHeadroom {
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Parses `MemTotal`, `SwapTotal`, `SwapFree`, `Zswap`, and `Zswapped` from `/proc/meminfo` (in bytes).
pub fn parse_meminfo_swap(text: &str) -> SwapMemInfo {
    let mut info = SwapMemInfo::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(kb) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue };
        let bytes = kb.saturating_mul(1024);
        match key {
            "MemTotal:" => info.mem_total_bytes = bytes,
            "SwapTotal:" => info.swap_total_bytes = bytes,
            "SwapFree:" => info.swap_free_bytes = bytes,
            "Zswap:" => info.zswap_bytes = bytes,
            "Zswapped:" => info.zswapped_bytes = bytes,
            _ => {}
        }
    }
    info
}

/// Pure swap-headroom check: returns `SwapHeadroom::Ok` only when swap exists, `SwapFree >= floor_bytes`,
/// and (when `zswap_max_pool_pct` is configured) compressed `Zswap` stays below 85% of the zswap pool cap
/// so `MADV_PAGEOUT` never stalls on full swap or spills cold pages onto slow disk swap.
pub fn check_swap_headroom_info(info: SwapMemInfo, floor_bytes: u64, zswap_max_pool_pct: Option<u64>) -> SwapHeadroom {
    if info.swap_total_bytes == 0 {
        return SwapHeadroom::NoSwap;
    }
    if info.swap_free_bytes < floor_bytes {
        return SwapHeadroom::SwapFreeLow { free_bytes: info.swap_free_bytes, floor_bytes };
    }
    if let Some(max_pct) = zswap_max_pool_pct
        && max_pct > 0
        && info.mem_total_bytes > 0
    {
        let pool_max = info.mem_total_bytes / 100 * max_pct;
        let ceiling = pool_max / 100 * ZSWAP_POOL_CEILING_PCT;
        if ceiling > 0 && info.zswap_bytes >= ceiling {
            return SwapHeadroom::ZswapPoolHigh { zswap_bytes: info.zswap_bytes, ceiling_bytes: ceiling };
        }
    }
    SwapHeadroom::Ok
}

fn configured_swap_floor_bytes() -> u64 {
    std::env::var("ARKFIX_SWAP_FLOOR_MB")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|mb| mb.saturating_mul(1024 * 1024))
        .unwrap_or(DEFAULT_SWAP_FREE_FLOOR_BYTES)
}

fn read_zswap_max_pool_pct() -> Option<u64> {
    let enabled = std::fs::read_to_string("/sys/module/zswap/parameters/enabled").ok()?;
    if !enabled.trim().eq_ignore_ascii_case("Y") && enabled.trim() != "1" {
        return None;
    }
    std::fs::read_to_string("/sys/module/zswap/parameters/max_pool_percent").ok()?.trim().parse::<u64>().ok()
}

pub fn check_system_swap_headroom() -> (SwapHeadroom, SwapMemInfo) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return (SwapHeadroom::Ok, SwapMemInfo::default());
    };
    let info = parse_meminfo_swap(&raw);
    (check_swap_headroom_info(info, configured_swap_floor_bytes(), read_zswap_max_pool_pct()), info)
}

pub fn format_headroom_block(hr: SwapHeadroom, info: SwapMemInfo) -> String {
    let mib = |b: u64| b as f64 / 1_048_576.0;
    match hr {
        SwapHeadroom::Ok => "ok".into(),
        SwapHeadroom::NoSwap => "no swap configured (SwapTotal=0)".into(),
        SwapHeadroom::SwapFreeLow { free_bytes, floor_bytes } => format!(
            "SwapFree {:.1} MiB < floor {:.0} MiB (zswap={:.0} MiB holding {:.0} MiB)",
            mib(free_bytes),
            mib(floor_bytes),
            mib(info.zswap_bytes),
            mib(info.zswapped_bytes),
        ),
        SwapHeadroom::ZswapPoolHigh { zswap_bytes, ceiling_bytes } => format!(
            "Zswap {:.0} MiB >= ceiling {:.0} MiB (SwapFree={:.0} MiB)",
            mib(zswap_bytes),
            mib(ceiling_bytes),
            mib(info.swap_free_bytes),
        ),
    }
}

/// One `/proc/swaps` row (sizes in KiB, as the kernel prints them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapDev {
    pub name: String,
    pub size_kb: u64,
    pub used_kb: u64,
    pub prio: i64,
}

pub fn parse_proc_swaps(text: &str) -> Vec<SwapDev> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [name, _kind, size, used, prio, ..] = f.as_slice() else { return None };
            Some(SwapDev { name: (*name).to_string(), size_kb: size.parse().ok()?, used_kb: used.parse().ok()?, prio: prio.parse().ok()? })
        })
        .collect()
}

/// Below this much free on the slot target, each new slot gets expensive (measured: 22 MB free ->
/// 9 ms/MB, then the edge); a paused pass waits for this much room before it resumes early.
pub const SLOT_ROOM_BYTES: u64 = 512 * 1024 * 1024;

/// Where the kernel takes its next swap slot: the highest priority with a device that is not full.
/// Equal-priority devices are used round robin, so their free space adds up. `None`: all full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotTarget {
    pub name: String,
    pub prio: i64,
    pub free_bytes: u64,
}

pub fn slot_target(devs: &[SwapDev]) -> Option<SlotTarget> {
    let prio = devs.iter().filter(|d| d.used_kb < d.size_kb).map(|d| d.prio).max()?;
    let tier: Vec<&SwapDev> = devs.iter().filter(|d| d.prio == prio && d.used_kb < d.size_kb).collect();
    let free_kb: u64 = tier.iter().map(|d| d.size_kb - d.used_kb).sum();
    Some(SlotTarget { name: tier[0].name.clone(), prio, free_bytes: free_kb * 1024 })
}

/// True when the next slots come from a device about to fill (or from none): the kernel's slow path.
pub fn at_slot_edge(devs: &[SwapDev]) -> bool {
    slot_target(devs).is_none_or(|t| t.free_bytes < SLOT_ROOM_BYTES)
}

fn read_swaps() -> Vec<SwapDev> {
    std::fs::read_to_string("/proc/swaps").map(|t| parse_proc_swaps(&t)).unwrap_or_default()
}

/// `swapfile 8191/8191 MB p-2, swapfile-ark 23210/24575 MB p-3, ...` for log lines.
pub fn format_swaps(devs: &[SwapDev]) -> String {
    let short = |n: &str| n.rsplit('/').next().unwrap_or(n).to_string();
    devs.iter()
        .map(|d| format!("{} {}/{} MB p{}", short(&d.name), d.used_kb / 1024, d.size_kb / 1024, d.prio))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Kernel CPU per MB paged above which a pass pauses: away from the edge paging costs 1-13 ms/MB
/// (zero pages to binary-like bytes; game heap 5-7), at the edge 195-703.
pub const COST_PAUSE_MS_PER_MB: f64 = 40.0;
/// Bytes the cost is judged over, so a single slow call (one slot scan) does not pause a pass.
pub const COST_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
/// First pause; each further pause in a row doubles it, up to [`PAUSE_MAX_S`].
pub const PAUSE_FIRST_S: u64 = 15;
pub const PAUSE_MAX_S: u64 = 240;
/// Total pause after which a pass stops (the worker's next trigger starts it again).
pub const PAUSE_BUDGET_MS: u64 = 15 * 60 * 1000;

/// This thread's CPU time (user + kernel), ns.
pub fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
}

pub fn ms_per_mb(ns: u64, bytes: u64) -> f64 {
    if bytes == 0 { 0.0 } else { (ns as f64 / 1e6) / (bytes as f64 / 1_048_576.0) }
}

/// CPU spent in `MADV_PAGEOUT` per byte paged: per window of [`COST_WINDOW_BYTES`] and in total.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct CostMeter {
    window_ns: u64,
    window_bytes: u64,
    pub total_ns: u64,
    pub total_bytes: u64,
}

impl CostMeter {
    /// Adds one call. Once the window has covered [`COST_WINDOW_BYTES`], returns its ms/MB and starts a new one.
    pub fn record(&mut self, cpu_ns: u64, bytes: u64) -> Option<f64> {
        self.window_ns += cpu_ns;
        self.window_bytes += bytes;
        self.total_ns += cpu_ns;
        self.total_bytes += bytes;
        if self.window_bytes < COST_WINDOW_BYTES {
            return None;
        }
        let cost = ms_per_mb(self.window_ns, self.window_bytes);
        (self.window_ns, self.window_bytes) = (0, 0);
        Some(cost)
    }
}

/// Pause before retry `n` (0-based) of a run of expensive windows.
pub fn pause_secs(n: u32) -> u64 {
    (PAUSE_FIRST_S << n.min(8)).min(PAUSE_MAX_S)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseEnd {
    /// Waited this many ms; carry on with the pass.
    Resume(u64),
    /// `abort()` fired after this many ms: stop the pass.
    Abort(u64),
}

/// Waits out an expensive stretch: up to [`pause_secs`]`(n)` in 1 s steps. A pause that began at the
/// slot edge ends early once the slot target has [`SLOT_ROOM_BYTES`] free again (checked every 5 s).
pub fn pause(n: u32, abort: &dyn Fn() -> bool) -> PauseEnd {
    let t0 = Instant::now();
    let began_at_edge = at_slot_edge(&read_swaps());
    let limit = Duration::from_secs(pause_secs(n));
    let mut steps = 0u32;
    loop {
        let waited = t0.elapsed().as_millis() as u64;
        if abort() {
            return PauseEnd::Abort(waited);
        }
        if t0.elapsed() >= limit {
            return PauseEnd::Resume(waited);
        }
        std::thread::sleep(Duration::from_secs(1));
        steps += 1;
        if began_at_edge && steps % 5 == 0 && !at_slot_edge(&read_swaps()) {
            return PauseEnd::Resume(t0.elapsed().as_millis() as u64);
        }
    }
}

/// One log line for the first pause of a pass.
pub fn pause_note(cost_ms_mb: f64, secs: u64) -> String {
    let devs = read_swaps();
    let edge = match slot_target(&devs) {
        Some(t) if t.free_bytes < SLOT_ROOM_BYTES => format!("the slot target {} has {} MB free", t.name, t.free_bytes >> 20),
        Some(t) => format!("the slot target {} has room ({} MB), so a full device above it is being refilled slot by slot", t.name, t.free_bytes >> 20),
        None => "every swap device is full".into(),
    };
    format!(
        "arkfix: ram/cold paging out costs {cost_ms_mb:.0} ms of kernel CPU per MB (normal 1-13): {edge}; kernel 6.8 scans a nearly full device for every slot; pausing {secs} s (swap: {})",
        format_swaps(&devs)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_headroom_guard_blocks_full_swap_and_high_zswap_pool() {
        let full_swap = "\
MemTotal:       49330576 kB
MemFree:        28397480 kB
MemAvailable:   29490704 kB
SwapCached:      2847620 kB
SwapTotal:      33554424 kB
SwapFree:             24 kB
Zswap:           5876700 kB
Zswapped:       23507188 kB
";
        let info = parse_meminfo_swap(full_swap);
        assert_eq!(info.mem_total_bytes, 49_330_576 * 1024);
        assert_eq!(info.swap_total_bytes, 33_554_424 * 1024);
        assert_eq!(info.swap_free_bytes, 24 * 1024);
        assert_eq!(info.zswap_bytes, 5_876_700 * 1024);
        assert_eq!(info.zswapped_bytes, 23_507_188 * 1024);
        assert!(matches!(check_swap_headroom_info(info, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)), SwapHeadroom::SwapFreeLow { .. }));

        // Healthy swap (10 GiB free) + healthy zswap (5.6 GiB / 16.4 GiB cap -> 34%) -> Ok
        let healthy = SwapMemInfo { swap_free_bytes: 10 * 1024 * 1024 * 1024, ..info };
        assert_eq!(check_swap_headroom_info(healthy, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)), SwapHeadroom::Ok);

        // Healthy SwapFree, but Zswap >= 85% of 35% of 47 GiB (~14.0 GiB) -> ZswapPoolHigh
        let zswap_high = SwapMemInfo { swap_free_bytes: 10 * 1024 * 1024 * 1024, zswap_bytes: 15 * 1024 * 1024 * 1024, ..info };
        assert!(matches!(check_swap_headroom_info(zswap_high, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)), SwapHeadroom::ZswapPoolHigh { .. }));

        // No swap at all -> NoSwap
        let no_swap = SwapMemInfo { swap_total_bytes: 0, swap_free_bytes: 0, ..info };
        assert_eq!(check_swap_headroom_info(no_swap, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)), SwapHeadroom::NoSwap);
    }

    /// The game host's swap layout during the Stage 88 A/B: two swapfiles on top, both (nearly) full,
    /// with the empty NVMe partitions below them.
    const HOST_SWAPS: &str = "\
Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority
/swapfile                               file\t\t8388600\t\t8388600\t\t-2
/swapfile-ark                           file\t\t25165816\t25143296\t-3
/dev/nvme0n1p3                          partition\t16777212\t0\t\t-4
/dev/nvme1n1p3                          partition\t16777212\t0\t\t-5
";

    #[test]
    fn slot_target_is_the_highest_priority_device_with_room() {
        let devs = parse_proc_swaps(HOST_SWAPS);
        assert_eq!(devs.len(), 4);
        assert_eq!(devs[1], SwapDev { name: "/swapfile-ark".into(), size_kb: 25_165_816, used_kb: 25_143_296, prio: -3 });
        // /swapfile is full (off the kernel's list); the next slots come from /swapfile-ark's last 22 MB.
        let t = slot_target(&devs).unwrap();
        assert_eq!((t.name.as_str(), t.prio, t.free_bytes >> 20), ("/swapfile-ark", -3, 21));
        assert!(at_slot_edge(&devs));
        assert_eq!(format_swaps(&devs[..2]), "swapfile 8191/8191 MB p-2, swapfile-ark 24554/24575 MB p-3");
        // The same host with its empty partitions moved above the swapfiles: no edge.
        let fixed: Vec<SwapDev> = devs.iter().map(|d| SwapDev { prio: if d.used_kb == 0 { 10 } else { d.prio }, ..d.clone() }).collect();
        let t = slot_target(&fixed).unwrap();
        assert_eq!((t.prio, t.free_bytes >> 30), (10, 31), "equal-priority devices pool their free space");
        assert!(!at_slot_edge(&fixed));
        // Everything full: no target, and that is the edge too.
        let full: Vec<SwapDev> = devs.iter().map(|d| SwapDev { used_kb: d.size_kb, ..d.clone() }).collect();
        assert_eq!(slot_target(&full), None);
        assert!(at_slot_edge(&full));
        assert!(parse_proc_swaps("Filename Type Size Used Priority\n").is_empty());
    }

    #[test]
    fn cost_meter_judges_whole_windows_only() {
        let mut m = CostMeter::default();
        let kb256 = 256 * 1024;
        // Normal paging: 256 KB calls at ~1.5 ms of CPU each = 6 ms/MB; 16 calls fill one 4 MB window.
        for i in 0..15 {
            assert_eq!(m.record(1_500_000, kb256), None, "call {i}");
        }
        let normal = m.record(1_500_000, kb256).unwrap();
        assert!((normal - 6.0).abs() < 1e-9, "{normal}");
        // One slot scan (6 ms) inside an otherwise normal window does not reach the pause line.
        for _ in 0..15 {
            m.record(1_500_000, kb256);
        }
        assert!(m.record(7_500_000, kb256).unwrap() < COST_PAUSE_MS_PER_MB);
        // At the edge (500 ms/MB measured) the next full window says so.
        for _ in 0..15 {
            m.record(125_000_000, kb256);
        }
        assert!(m.record(125_000_000, kb256).unwrap() > COST_PAUSE_MS_PER_MB);
        assert_eq!(m.total_bytes, 48 * kb256);
        assert!((ms_per_mb(m.total_ns, m.total_bytes) - (6.0 + 7.5 + 500.0) / 3.0).abs() < 1e-6);
    }

    #[test]
    fn pauses_back_off_to_a_ceiling() {
        assert_eq!((0..7).map(pause_secs).collect::<Vec<_>>(), vec![15, 30, 60, 120, 240, 240, 240]);
        assert_eq!(pause_secs(u32::MAX), PAUSE_MAX_S);
        // An abort that is already due ends the pause before any sleep.
        assert!(matches!(pause(0, &|| true), PauseEnd::Abort(ms) if ms < 1000));
    }

    #[test]
    fn thread_cpu_clock_moves_with_work() {
        let t0 = thread_cpu_ns();
        let mut x = 0u64;
        for i in 0..2_000_000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
        }
        std::hint::black_box(x);
        assert!(thread_cpu_ns() > t0);
    }
}
