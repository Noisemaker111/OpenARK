//! Wave 3–4 unprivileged in-process cold-page detection, zero-drift `SaveWorld`/reload re-reclaim,
//! and hot/cold jemalloc arena split.
//!
//! Works 100% unprivileged under the `ark` user (Linux 5.4+):
//! 1. Hot/cold jemalloc arena split: right after boot completes, binds the game thread to a dedicated
//!    hot arena (`mallctl("thread.arena")`) so post-boot dynamic allocations never dirty cold boot pages.
//! 2. Page-exact hot/cold detection: writes `4` to `/proc/self/clear_refs` (clearing hardware soft-dirty
//!    bits), lets the server run live ticks so every written page sets bit 55 in `/proc/self/pagemap`,
//!    then calls `madvise(MADV_PAGEOUT)` ONLY on contiguous runs of resident untouched anonymous pages
//!    (`present == 1 && swapped == 0 && soft_dirty == 0`), pushing them into kernel `zswap` (`zstd` ~6.2×).
//! 3. Zero-drift event-driven re-reclaim: a single persistent hot-swap-safe background worker re-reclaims
//!    debounced ~11–14 s after `SaveWorld` completion, `livemods` reload, or sustained RSS drift (>96 MiB),
//!    using 1 MiB micro-batches with 3 ms yields so `mmap_read_lock` holds stay <2 ms (0 p99 tick spike).
use super::cas;
use std::ffi::{c_char, c_int, c_void};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const PAGE_SIZE: usize = 4096;
const MADV_PAGEOUT: c_int = 21;
const PM_PRESENT: u64 = 1 << 63;
const PM_SWAPPED: u64 = 1 << 62;
const PM_SOFT_DIRTY: u64 = 1 << 55;
/// Micro-batch size for live gameplay re-reclaim (`SaveWorld` / `LivemodsReload` / `RssDrift`):
/// 128 KiB (32 pages) keeps each kernel `madvise(MADV_PAGEOUT)` `mmap_read_lock` hold <0.3 ms at
/// `nice(+19)` while completing a 450 MiB post-`SaveWorld` re-reclaim in ~4–5 s.
const BATCH_MAX_BYTES_LIVE: usize = 128 * 1024;
/// Post-boot initial reclaim runs before players join; 256 KiB batches finish ~2.4 GiB in ~12–15 s.
const BATCH_MAX_BYTES_BOOT: usize = 256 * 1024;
const BATCH_MAX_BYTES_UNPACED: usize = 8 * 1024 * 1024;
/// Max unmapped/swapped gap bridged into one `madvise(MADV_PAGEOUT)` call.
const MAX_HOLE_BYTES: usize = 128 * 1024;
const PACED_YIELD_MS: u64 = 1;
/// Seconds after `PostBoot` reclaim before snapshotting the steady-state read-hot working set.
const HOT_WS_SNAPSHOT_DELAY_S: u64 = 8;
/// Upper RSS threshold below which a freshly hot-swapped gen 2+ worker recognizes that gen 1
/// already completed `PostBoot` reclaim and immediately snapshots the resident read-hot working set.
const HOT_WS_GEN2_RSS_CEILING: u64 = 700 * 1024 * 1024;
const DRIFT_CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub const DRIFT_THRESHOLD_BYTES: u64 = 96 * 1024 * 1024;
pub const DRIFT_MIN_COOLDOWN_S: u64 = 60;
pub const DRIFT_HYSTERESIS_MIN_PAGED_OUT: u64 = 32 * 1024 * 1024;
/// Default safe free-swap floor (2 GiB): stop calling `MADV_PAGEOUT` before saturating the swapfile
/// or forcing zswap writeback onto slow disk swap. Override via `ARKFIX_SWAP_FLOOR_MB`.
pub const DEFAULT_SWAP_FREE_FLOOR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Stop paging out before zswap hits its `accept_threshold_percent` (90%) and spills to disk swap.
pub const ZSWAP_POOL_CEILING_PCT: u64 = 85;
/// Re-check `/proc/meminfo` every 16 MiB of `MADV_PAGEOUT` calls during a pass.
const SWAP_CHECK_STRIDE_BYTES: usize = 16 * 1024 * 1024;

/// `UEngine::TimeBetweenPurgingPendingKillObjects` (f32 s; `UWorld::Tick` `0x2700862`). With clients
/// connected the engine runs `CollectGarbage` every interval (120 s here), ×10 with none.
pub(crate) const ENGINE_GC_INTERVAL: usize = 0x5d4;
/// `UWorld::NetDriver` and `UNetDriver::ClientConnections.Num` (`UWorld::Tick` `0x270084e`/`0x270086a`).
pub(crate) const WORLD_NET_DRIVER: usize = 0x108;
pub(crate) const NET_DRIVER_CLIENTS_NUM: usize = 0x88;
/// Longest engine GC interval the observe window is stretched to cover.
const GC_CYCLE_MAX_S: f32 = 600.0;
/// Margin after one GC interval so the pass itself lands inside the window.
const GC_CYCLE_MARGIN_S: u64 = 10;

/// `UWorld::TimeSinceLastPendingKillPurge` (`UWorld::Tick` adds DeltaSeconds at `0x270083a`, zeroes it after GC).
pub(crate) const WORLD_SINCE_PURGE: usize = 0xa90;

static ENGINE_CLIENTS: AtomicU64 = AtomicU64::new(0);
static ENGINE_GC_INTERVAL_BITS: AtomicU64 = AtomicU64::new(0);
/// Engine GC passes seen by `note_engine_gc_state` (purge timer went backwards between samples).
static ENGINE_GC_PASSES: AtomicU64 = AtomicU64::new(0);
static LAST_SINCE_PURGE_BITS: AtomicU64 = AtomicU64::new(f32::NAN.to_bits() as u64);

/// True when the purge timer went backwards since the previous sample, i.e. a GC pass ran.
pub(crate) fn gc_pass_seen(prev_since_purge: f32, now_since_purge: f32) -> bool {
    prev_since_purge.is_finite() && now_since_purge.is_finite() && now_since_purge + 1e-4 < prev_since_purge
}

/// Game thread (`ram::on_tick`): publishes connected clients, the engine GC interval and GC passes.
pub fn note_engine_gc_state(world: usize) {
    if world < 0x10000 {
        return;
    }
    let since = unsafe { *((world + WORLD_SINCE_PURGE) as *const f32) };
    let prev = f32::from_bits(LAST_SINCE_PURGE_BITS.swap(since.to_bits() as u64, Ordering::Relaxed) as u32);
    if gc_pass_seen(prev, since) {
        ENGINE_GC_PASSES.fetch_add(1, Ordering::Relaxed);
    }
    let engine = unsafe { *(ark_server_abi::offsets::GENGINE as *const usize) };
    if engine >= 0x10000 {
        let interval = unsafe { *((engine + ENGINE_GC_INTERVAL) as *const f32) };
        ENGINE_GC_INTERVAL_BITS.store(interval.to_bits() as u64, Ordering::Relaxed);
    }
    let nd = unsafe { *((world + WORLD_NET_DRIVER) as *const usize) };
    let clients = if nd >= 0x10000 { unsafe { *((nd + NET_DRIVER_CLIENTS_NUM) as *const i32) }.max(0) as u64 } else { 0 };
    ENGINE_CLIENTS.store(clients, Ordering::Relaxed);
}

/// Live-reclaim observe window. Pages the engine GC touches are written once per GC interval
/// (`MarkObjectsAsUnreachable` flags every UObject), so an 8–15 s window saw them as cold, paged
/// ~440 MB out, and the next GC faulted all of it back on the game thread (TheIsland, 40 clients:
/// 111,915 major faults, one 1,215 ms tick every 120 s). With clients connected the window spans one
/// full GC cycle so that working set stays resident; empty maps (GC every 1,200 s) keep the short window.
pub fn observe_window_secs(base_secs: u64, reason: ReclaimReason, clients: u64, gc_interval_s: f32) -> u64 {
    if reason == ReclaimReason::PostBoot || clients == 0 || !gc_interval_s.is_finite() || gc_interval_s <= 0.0 || gc_interval_s > GC_CYCLE_MAX_S {
        return base_secs;
    }
    base_secs.max(gc_interval_s.ceil() as u64 + GC_CYCLE_MARGIN_S)
}

/// Sorted union of two ascending page lists (the read-hot set and pages faulted back in during a window).
pub fn merge_sorted_pages(a: &[usize], b: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let next = match (a.get(i), b.get(j)) {
            (Some(&x), Some(&y)) if x <= y => {
                i += 1;
                if x == y {
                    j += 1;
                }
                x
            }
            (Some(_), Some(&y)) => {
                j += 1;
                y
            }
            (Some(&x), None) => {
                i += 1;
                x
            }
            (None, Some(&y)) => {
                j += 1;
                y
            }
            (None, None) => break,
        };
        out.push(next);
    }
    out
}

/// Ascending `[start, end)` ranges the last reclaim pass `MADV_PAGEOUT`ed.
static LAST_PAGED_RANGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Pages of `sorted_pages` that fall inside any of the ascending `ranges`: resident pages we paged out
/// last pass were faulted back in by live ticks, so they are hot on some period longer than the
/// observe window (the engine GC reads ~440 MB of UObjects every 120 s and writes few of them, so
/// soft-dirty alone cannot see it). The kernel's own workingset code uses the same refault signal.
pub fn pages_in_ranges(sorted_pages: &[usize], ranges: &[(usize, usize)]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut r = 0;
    for &p in sorted_pages {
        while r < ranges.len() && ranges[r].1 <= p {
            r += 1;
        }
        if r == ranges.len() {
            break;
        }
        if p >= ranges[r].0 {
            out.push(p);
        }
    }
    out
}

/// Refault learn window on an empty map: pages faulted back within a minute of being paged out are
/// idle-hot (empty maps GC only every 1,200 s, and windows containing a GC pass are not learned).
const IDLE_REFAULT_WINDOW_S: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefaultSet {
    /// Learned with clients connected: the engine GC set, kept resident only while clients are on.
    Busy,
    /// Learned on an empty map with no GC pass in the window: kept resident always.
    Idle,
}

/// How long after a pass its paged-out pages are watched for refaults.
pub fn refault_window_secs(clients: u64, gc_interval_s: f32) -> u64 {
    if clients > 0 && gc_interval_s.is_finite() && gc_interval_s > 0.0 && gc_interval_s <= GC_CYCLE_MAX_S {
        gc_interval_s.ceil() as u64 + GC_CYCLE_MARGIN_S
    } else {
        IDLE_REFAULT_WINDOW_S
    }
}

/// Which set a window's refaults join; `None` for an empty map whose window held a GC pass (a
/// 20-minute GC must not pin its working set on a map nobody is on).
pub fn refault_target(clients_at_pass: u64, gc_passes_in_window: u64) -> Option<RefaultSet> {
    if clients_at_pass > 0 {
        Some(RefaultSet::Busy)
    } else if gc_passes_in_window == 0 {
        Some(RefaultSet::Idle)
    } else {
        None
    }
}

static RECLAIM_RUNNING: AtomicBool = AtomicBool::new(false);
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static LAST_PAGED_OUT_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_HOT_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_SWAPPED_BYTES: AtomicU64 = AtomicU64::new(0);
static TOTAL_RECLAIM_RUNS: AtomicU64 = AtomicU64::new(0);
static SAVE_RECLAIM_RUNS: AtomicU64 = AtomicU64::new(0);
static LAST_BASELINE_RSS_BYTES: AtomicU64 = AtomicU64::new(0);
static SWAP_PRESSURE_SKIPS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReclaimReason {
    PostBoot,
    SaveWorld,
    LivemodsReload,
    RssDrift,
}

impl ReclaimReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PostBoot => "post-boot",
            Self::SaveWorld => "save-world",
            Self::LivemodsReload => "livemods-reload",
            Self::RssDrift => "rss-drift",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ColdReclaimStats {
    pub scanned_bytes: u64,
    pub hot_dirty_bytes: u64,
    pub hot_ws_skipped_bytes: u64,
    pub already_swapped_bytes: u64,
    pub paged_out_bytes: u64,
    pub madvise_calls: u64,
    pub madvise_errors: u64,
    pub last_errno: i32,
    pub elapsed_ms: f64,
    pub stopped_swap_pressure: bool,
}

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
pub fn check_swap_headroom_info(
    info: SwapMemInfo,
    floor_bytes: u64,
    zswap_max_pool_pct: Option<u64>,
) -> SwapHeadroom {
    if info.swap_total_bytes == 0 {
        return SwapHeadroom::NoSwap;
    }
    if info.swap_free_bytes < floor_bytes {
        return SwapHeadroom::SwapFreeLow {
            free_bytes: info.swap_free_bytes,
            floor_bytes,
        };
    }
    if let Some(max_pct) = zswap_max_pool_pct
        && max_pct > 0
        && info.mem_total_bytes > 0
    {
        let pool_max = info.mem_total_bytes / 100 * max_pct;
        let ceiling = pool_max / 100 * ZSWAP_POOL_CEILING_PCT;
        if ceiling > 0 && info.zswap_bytes >= ceiling {
            return SwapHeadroom::ZswapPoolHigh {
                zswap_bytes: info.zswap_bytes,
                ceiling_bytes: ceiling,
            };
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
    std::fs::read_to_string("/sys/module/zswap/parameters/max_pool_percent")
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

pub fn check_system_swap_headroom() -> (SwapHeadroom, SwapMemInfo) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return (SwapHeadroom::Ok, SwapMemInfo::default());
    };
    let info = parse_meminfo_swap(&raw);
    let floor = configured_swap_floor_bytes();
    let zswap_pct = read_zswap_max_pool_pct();
    (check_swap_headroom_info(info, floor, zswap_pct), info)
}

fn format_headroom_block(hr: SwapHeadroom, info: SwapMemInfo) -> String {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnonVma {
    pub start: usize,
    pub end: usize,
}

/// Parses `/proc/self/maps` and returns private writable anonymous VMAs (`rw-p`), excluding
/// stacks, special kernel mappings, and the `ArkCas` file-backed window.
pub fn parse_anon_vmas(maps_text: &str, cas_base: usize, cas_len: usize) -> Vec<AnonVma> {
    let mut out = Vec::new();
    let cas_end = cas_base.saturating_add(cas_len);
    for line in maps_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some(perms) = parts.next() else { continue };
        if perms != "rw-p" {
            continue;
        }
        let _off = parts.next();
        let _dev = parts.next();
        let _inode = parts.next();
        let path = parts.next().unwrap_or("");
        if !path.is_empty() && path != "[heap]" {
            continue;
        }
        let Some((s, e)) = range.split_once('-') else { continue };
        let Ok(start) = usize::from_str_radix(s, 16) else { continue };
        let Ok(end) = usize::from_str_radix(e, 16) else { continue };
        if end <= start || (end - start) < PAGE_SIZE * 16 {
            continue;
        }
        if cas_base != 0 && start < cas_end && end > cas_base {
            continue;
        }
        out.push(AnonVma { start, end });
    }
    out
}

/// Parses `/proc/self/statm` field 1 (resident pages) into bytes.
pub fn parse_statm_rss_bytes(statm: &str) -> Option<u64> {
    let rss_pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(rss_pages.saturating_mul(PAGE_SIZE as u64))
}

pub fn read_self_rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/statm").ok()?;
    parse_statm_rss_bytes(&s)
}

/// Pure trigger decision for background RSS drift re-reclaim.
pub fn should_trigger_drift_reclaim(current_rss: u64, baseline_rss: u64, elapsed_since_last_s: u64) -> bool {
    baseline_rss > 0
        && elapsed_since_last_s >= DRIFT_MIN_COOLDOWN_S
        && current_rss >= baseline_rss.saturating_add(DRIFT_THRESHOLD_BYTES)
}

/// Pure hysteresis update for the post-reclaim RSS baseline: prevents futile reclaim loops when
/// active player load genuinely keeps extra pages hot/dirty.
pub fn next_baseline_rss(reason: ReclaimReason, prev_baseline: u64, post_rss: u64, paged_out_bytes: u64) -> u64 {
    match reason {
        ReclaimReason::PostBoot | ReclaimReason::SaveWorld | ReclaimReason::LivemodsReload => post_rss,
        ReclaimReason::RssDrift => {
            if paged_out_bytes < DRIFT_HYSTERESIS_MIN_PAGED_OUT {
                post_rss.max(prev_baseline)
            } else {
                post_rss
            }
        }
    }
}

/// Clears the per-page soft-dirty bit (bit 55) on all mappings of this process.
pub fn clear_soft_dirty() -> bool {
    std::fs::write("/proc/self/clear_refs", b"4\n").is_ok()
}

/// Binds the calling thread (game thread) to a dedicated fresh jemalloc arena after boot so
/// post-boot runtime allocations live on separate 4 KB pages from cold boot-time static objects.
pub fn switch_thread_to_hot_arena() -> Option<u32> {
    type MallctlFn = unsafe extern "C" fn(*const c_char, *mut c_void, *mut usize, *mut c_void, usize) -> c_int;
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallctl".as_ptr()) };
    if sym.is_null() {
        return None;
    }
    let mallctl: MallctlFn = unsafe { std::mem::transmute(sym) };
    let mut new_arena: u32 = 0;
    let mut sz = std::mem::size_of::<u32>();
    let rc = unsafe {
        mallctl(
            c"arenas.create".as_ptr(),
            &mut new_arena as *mut u32 as *mut c_void,
            &mut sz,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let rc2 = unsafe {
        mallctl(
            c"thread.arena".as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut new_arena as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>(),
        )
    };
    if rc2 == 0 { Some(new_arena) } else { None }
}

/// Two-pointer membership test against a sorted ascending slice of page-aligned virtual addresses.
/// O(1) amortized when queried in ascending address order across `/proc/self/pagemap`.
pub fn is_page_in_sorted(sorted: &[usize], cursor: &mut usize, paddr: usize) -> bool {
    while *cursor < sorted.len() && sorted[*cursor] < paddr {
        *cursor += 1;
    }
    *cursor < sorted.len() && sorted[*cursor] == paddr
}

/// Captures a sorted list of all currently resident anonymous page addresses (`PM_PRESENT && !PM_SWAPPED`).
/// Taken at steady state after `PostBoot` reclaim so subsequent `SaveWorld` re-reclaims preserve
/// 100% of read-hot (non-dirty) working-set pages without causing game-thread major-fault storms.
pub fn snapshot_resident_anon_pages() -> Vec<usize> {
    snapshot_anon_pages_where(|e| (e & PM_PRESENT) != 0 && (e & PM_SWAPPED) == 0)
}

/// Anonymous pages currently in swap/zswap: any of them found resident after an observe window was
/// faulted back in by live ticks, i.e. hot within that window even if only read.
pub fn snapshot_swapped_anon_pages() -> Vec<usize> {
    snapshot_anon_pages_where(|e| (e & PM_SWAPPED) != 0)
}

fn snapshot_anon_pages_where(want: impl Fn(u64) -> bool) -> Vec<usize> {
    let Ok(maps_raw) = std::fs::read_to_string("/proc/self/maps") else {
        return Vec::new();
    };
    let Ok(pm) = File::open("/proc/self/pagemap") else {
        return Vec::new();
    };
    let mut vmas = parse_anon_vmas(&maps_raw, cas::cas_base_ptr(), cas::cas_reserve_len());
    vmas.sort_unstable_by_key(|v| v.start);
    let mut pm_buf = vec![0u8; 32_768 * 8];
    let mut pages = Vec::with_capacity(96 * 1024);
    for vma in vmas {
        let mut addr = vma.start;
        while addr < vma.end {
            if STOP_REQUESTED.load(Ordering::Acquire) {
                return Vec::new();
            }
            let pages_left = (vma.end - addr) / PAGE_SIZE;
            let batch_pages = pages_left.min(32_768);
            let byte_len = batch_pages * 8;
            let file_off = (addr as u64 / PAGE_SIZE as u64) * 8;
            if pm.read_exact_at(&mut pm_buf[..byte_len], file_off).is_err() {
                break;
            }
            for pi in 0..batch_pages {
                let entry = u64::from_le_bytes(pm_buf[pi * 8..(pi + 1) * 8].try_into().unwrap());
                if want(entry) {
                    pages.push(addr + pi * PAGE_SIZE);
                }
            }
            addr += batch_pages * PAGE_SIZE;
        }
    }
    pages.shrink_to_fit();
    pages
}

/// Scans resident anonymous pages via `/proc/self/pagemap` and calls `madvise(MADV_PAGEOUT)` ONLY
/// on pages where `present == 1 && swapped == 0 && soft_dirty == 0` AND not in `skip_pages`
/// (the steady-state read-hot working set).
fn reclaim_cold_pages_once(batch_limit: usize, paced: bool, skip_pages: &[usize]) -> ColdReclaimStats {
    let t0 = Instant::now();
    let mut st = ColdReclaimStats::default();
    let maps_raw = match std::fs::read_to_string("/proc/self/maps") {
        Ok(s) => s,
        Err(_) => return st,
    };
    let pm = match File::open("/proc/self/pagemap") {
        Ok(f) => f,
        Err(_) => return st,
    };
    let mut vmas = parse_anon_vmas(&maps_raw, cas::cas_base_ptr(), cas::cas_reserve_len());
    vmas.sort_unstable_by_key(|v| v.start);
    // 32,768 pages (128 MiB of VA) per pagemap read = 256 KiB buffer.
    let mut pm_buf = vec![0u8; 32_768 * 8];
    let mut burst_bytes: usize = 0;
    let mut swap_check_bytes: usize = 0;
    let mut skip_cursor: usize = 0;

    // Fast pre-check before touching pagemap or issuing any MADV_PAGEOUT.
    let (hr0, _) = check_system_swap_headroom();
    if !hr0.is_ok() {
        st.stopped_swap_pressure = true;
        SWAP_PRESSURE_SKIPS.fetch_add(1, Ordering::Relaxed);
        st.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        return st;
    }

    'outer: for vma in vmas {
        let mut addr = vma.start;
        while addr < vma.end {
            if STOP_REQUESTED.load(Ordering::Acquire) {
                break 'outer;
            }
            let pages_left = (vma.end - addr) / PAGE_SIZE;
            let batch_pages = pages_left.min(32_768);
            let byte_len = batch_pages * 8;
            let file_off = (addr as u64 / PAGE_SIZE as u64) * 8;
            if pm.read_exact_at(&mut pm_buf[..byte_len], file_off).is_err() {
                break;
            }
            let mut run_start: usize = 0;
            let mut run_end: usize = 0;
            let mut run_cold_pages: usize = 0;

            let flush_run = |rs: usize,
                             re: usize,
                             cold_p: usize,
                             st: &mut ColdReclaimStats,
                             burst: &mut usize,
                             swap_checked: &mut usize|
             -> bool {
                if cold_p == 0 || re <= rs {
                    return true;
                }
                let mut cur = rs;
                let mut rem = re - rs;
                while rem > 0 {
                    if STOP_REQUESTED.load(Ordering::Acquire) {
                        return false;
                    }
                    if *swap_checked >= SWAP_CHECK_STRIDE_BYTES {
                        *swap_checked = 0;
                        let (hr, _) = check_system_swap_headroom();
                        if !hr.is_ok() {
                            st.stopped_swap_pressure = true;
                            SWAP_PRESSURE_SKIPS.fetch_add(1, Ordering::Relaxed);
                            return false;
                        }
                    }
                    let step = rem.min(batch_limit);
                    let rc = unsafe { libc::madvise(cur as *mut c_void, step, MADV_PAGEOUT) };
                    if rc == 0 {
                        st.madvise_calls += 1;
                    } else {
                        st.madvise_errors += 1;
                        st.last_errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
                    }
                    cur += step;
                    rem -= step;
                    *swap_checked += step.min(cold_p * PAGE_SIZE);
                    if paced {
                        *burst += step.min(cold_p * PAGE_SIZE);
                        if *burst >= batch_limit {
                            *burst = 0;
                            std::thread::sleep(Duration::from_millis(PACED_YIELD_MS));
                        }
                    }
                }
                let cold_bytes = cold_p * PAGE_SIZE;
                st.paged_out_bytes += cold_bytes as u64;
                LAST_PAGED_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((rs, re));
                true
            };

            for pi in 0..batch_pages {
                let entry = u64::from_le_bytes(pm_buf[pi * 8..(pi + 1) * 8].try_into().unwrap());
                let present = (entry & PM_PRESENT) != 0;
                let swapped = (entry & PM_SWAPPED) != 0;
                let soft_dirty = (entry & PM_SOFT_DIRTY) != 0;
                let paddr = addr + pi * PAGE_SIZE;
                st.scanned_bytes += PAGE_SIZE as u64;
                if swapped {
                    st.already_swapped_bytes += PAGE_SIZE as u64;
                }
                let skip_ws = present && !swapped && !soft_dirty && is_page_in_sorted(skip_pages, &mut skip_cursor, paddr);
                if (present && soft_dirty) || skip_ws {
                    if soft_dirty {
                        st.hot_dirty_bytes += PAGE_SIZE as u64;
                    } else {
                        st.hot_ws_skipped_bytes += PAGE_SIZE as u64;
                    }
                    if run_cold_pages > 0 {
                        if !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes, &mut swap_check_bytes) {
                            break 'outer;
                        }
                        run_cold_pages = 0;
                    }
                } else if present && !swapped {
                    // Break run if empty/swapped hole exceeds MAX_HOLE_BYTES OR run exceeds batch_limit.
                    if run_cold_pages > 0
                        && (paddr.saturating_sub(run_end) > MAX_HOLE_BYTES
                            || (run_cold_pages * PAGE_SIZE) >= batch_limit)
                    {
                        if !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes, &mut swap_check_bytes) {
                            break 'outer;
                        }
                        run_cold_pages = 0;
                    }
                    if run_cold_pages == 0 {
                        run_start = paddr;
                    }
                    run_end = paddr + PAGE_SIZE;
                    run_cold_pages += 1;
                }
            }
            if run_cold_pages > 0
                && !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes, &mut swap_check_bytes)
            {
                break 'outer;
            }
            addr += batch_pages * PAGE_SIZE;
        }
    }
    st.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    st
}

/// Runs cold-page `MADV_PAGEOUT`, optionally with a read-hot working-set skip list and a second
/// pass (used only for `PostBoot` to catch folios skipped on a per-CPU LRU batch).
fn reclaim_cold_pages_internal(
    batch_limit: usize,
    paced: bool,
    allow_second_pass: bool,
    skip_pages: &[usize],
) -> ColdReclaimStats {
    let t0 = Instant::now();
    if RECLAIM_RUNNING.swap(true, Ordering::AcqRel) {
        return ColdReclaimStats::default();
    }
    LAST_PAGED_RANGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let mut st = reclaim_cold_pages_once(batch_limit, paced, skip_pages);
    let rss_after_p1 = read_self_rss_bytes().unwrap_or(0);
    if allow_second_pass
        && !st.stopped_swap_pressure
        && !STOP_REQUESTED.load(Ordering::Acquire)
        && st.paged_out_bytes >= 64 * 1024 * 1024
        && rss_after_p1 > 280 * 1024 * 1024
    {
        // Quick second pass catches any cold folios skipped on pass 1 (e.g. per-CPU LRU batch / active list).
        let st2 = reclaim_cold_pages_once(batch_limit, paced, skip_pages);
        st.stopped_swap_pressure |= st2.stopped_swap_pressure;
        if st2.paged_out_bytes > 0 {
            st.paged_out_bytes = st.paged_out_bytes.saturating_add(st2.paged_out_bytes);
            st.madvise_calls = st.madvise_calls.saturating_add(st2.madvise_calls);
            st.madvise_errors = st.madvise_errors.saturating_add(st2.madvise_errors);
            if st2.last_errno != 0 {
                st.last_errno = st2.last_errno;
            }
            st.hot_dirty_bytes = st2.hot_dirty_bytes;
            st.hot_ws_skipped_bytes = st2.hot_ws_skipped_bytes;
            st.already_swapped_bytes = st2.already_swapped_bytes;
        }
    }
    st.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    LAST_PAGED_OUT_BYTES.store(st.paged_out_bytes, Ordering::Relaxed);
    LAST_HOT_BYTES.store(st.hot_dirty_bytes.saturating_add(st.hot_ws_skipped_bytes), Ordering::Relaxed);
    LAST_SWAPPED_BYTES.store(st.already_swapped_bytes, Ordering::Relaxed);
    TOTAL_RECLAIM_RUNS.fetch_add(1, Ordering::Relaxed);
    RECLAIM_RUNNING.store(false, Ordering::Release);
    st
}

/// Public entry point for manual/audit cold-page reclaim.
pub fn reclaim_cold_pages(paced: bool) -> ColdReclaimStats {
    let batch = if paced { BATCH_MAX_BYTES_BOOT } else { BATCH_MAX_BYTES_UNPACED };
    reclaim_cold_pages_internal(batch, paced, true, &[])
}

// ---------------------------------------------------------------------------
// Persistent event-driven background worker (hot-swap safe)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct PendingReclaim {
    reason: ReclaimReason,
    clear_at: Instant,
    observe_secs: u64,
    seq: u64,
}

struct WorkerState {
    stop: bool,
    event_seq: u64,
    pending: Option<PendingReclaim>,
    baseline_rss_bytes: u64,
    last_reclaim_done: Option<Instant>,
    post_boot_deferred: bool,
    swap_pressured: bool,
}

struct Worker {
    state: Mutex<WorkerState>,
    cv: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

static WORKER: OnceLock<Worker> = OnceLock::new();

fn cold_reclaim_disabled() -> bool {
    std::env::var("ARKFIX_NO_COLD_RECLAIM")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn worker() -> &'static Worker {
    WORKER.get_or_init(|| Worker {
        state: Mutex::new(WorkerState {
            stop: false,
            event_seq: 0,
            pending: None,
            baseline_rss_bytes: 0,
            last_reclaim_done: None,
            post_boot_deferred: false,
            swap_pressured: false,
        }),
        cv: Condvar::new(),
        handle: Mutex::new(None),
    })
}

fn ensure_worker_started() {
    let w = worker();
    let mut hg = w.handle.lock().unwrap_or_else(|e| e.into_inner());
    if hg.is_some() {
        return;
    }
    STOP_REQUESTED.store(false, Ordering::Release);
    if let Ok(mut sg) = w.state.lock() {
        sg.stop = false;
    }
    if let Ok(jh) = std::thread::Builder::new()
        .name("arkfix-cold-reclaim".into())
        .spawn(worker_loop)
    {
        *hg = Some(jh);
    }
}

fn worker_loop() {
    // Run the background reclaim thread at lowest CPU scheduling priority (nice +19) so kernel
    // zstd compression inside MADV_PAGEOUT never preempts the 120 Hz game thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
    let w = worker();
    // Steady-state read-hot working set (sorted page VAs) preserved across SaveWorld re-reclaims.
    let mut hot_ws: Vec<usize> = Vec::new();
    // Pages a pass paged out that live ticks faulted back within the learn window (sorted page VAs):
    // learned with clients connected (the engine GC set; kept only while clients are on) or on an
    // empty map with no GC pass in the window (idle-hot; always kept).
    let mut refault_busy: Vec<usize> = Vec::new();
    let mut refault_idle: Vec<usize> = Vec::new();
    // If this worker started in a hot-swapped gen 2+ where gen 1 already completed PostBoot reclaim,
    // immediately snapshot the resident working set and seed baseline RSS.
    if let Some(rss0) = read_self_rss_bytes()
        && rss0 > 0
        && rss0 < HOT_WS_GEN2_RSS_CEILING
    {
        hot_ws = snapshot_resident_anon_pages();
        if !hot_ws.is_empty() {
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            if g.baseline_rss_bytes == 0 {
                g.baseline_rss_bytes = rss0;
                g.last_reclaim_done = Some(Instant::now());
                LAST_BASELINE_RSS_BYTES.store(rss0, Ordering::Relaxed);
            }
            eprintln!(
                "arkfix: ram/cold inherited steady-state read-hot working set: {:.1} MB ({} pages, rss={:.1} MB)",
                (hot_ws.len() * PAGE_SIZE) as f64 / 1_048_576.0,
                hot_ws.len(),
                rss0 as f64 / 1_048_576.0,
            );
        }
    }
    loop {
        let job = {
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.stop {
                    return;
                }
                if let Some(p) = g.pending {
                    let now = Instant::now();
                    if now >= p.clear_at {
                        g.pending = None;
                        break p;
                    }
                    let wait = p.clear_at.saturating_duration_since(now);
                    let (ng, _) = w.cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    g = ng;
                    continue;
                }
                let (ng, _) = w.cv.wait_timeout(g, DRIFT_CHECK_INTERVAL).unwrap_or_else(|e| e.into_inner());
                g = ng;
                if g.stop {
                    return;
                }
                if g.pending.is_none() {
                    let (hr, _) = check_system_swap_headroom();
                    if hr.is_ok() {
                        if g.swap_pressured {
                            g.swap_pressured = false;
                            eprintln!("arkfix: ram/cold swap headroom recovered; resuming cold reclaim checks");
                        }
                        if g.post_boot_deferred {
                            g.post_boot_deferred = false;
                            g.event_seq = g.event_seq.wrapping_add(1);
                            break PendingReclaim {
                                reason: ReclaimReason::PostBoot,
                                clear_at: Instant::now(),
                                observe_secs: 15,
                                seq: g.event_seq,
                            };
                        }
                        if g.baseline_rss_bytes > 0
                            && let Some(last) = g.last_reclaim_done
                            && let Some(cur_rss) = read_self_rss_bytes()
                            && should_trigger_drift_reclaim(cur_rss, g.baseline_rss_bytes, last.elapsed().as_secs())
                        {
                            g.event_seq = g.event_seq.wrapping_add(1);
                            break PendingReclaim {
                                reason: ReclaimReason::RssDrift,
                                clear_at: Instant::now(),
                                observe_secs: 8,
                                seq: g.event_seq,
                            };
                        }
                    }
                }
            }
        };

        // Return freed jemalloc buffers and clean ArkCas page-cache PTEs even when swap is full:
        // these free DRAM directly without touching swap!
        super::purge_jemalloc_arenas();
        cas::drop_cold_pages_global();

        // Swap-headroom guard: avoid clear_refs PTE walks, pagemap scans, or MADV_PAGEOUT when swap
        // is near-full or zswap is nearing its pool cap (prevents CPU spin & slow disk-swap spill).
        let (hr_pre, info_pre) = check_system_swap_headroom();
        if !hr_pre.is_ok() {
            SWAP_PRESSURE_SKIPS.fetch_add(1, Ordering::Relaxed);
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            let first_log = !g.swap_pressured || job.reason != ReclaimReason::RssDrift;
            g.swap_pressured = true;
            if job.reason == ReclaimReason::PostBoot {
                g.post_boot_deferred = true;
            }
            g.last_reclaim_done = Some(Instant::now());
            if first_log {
                eprintln!(
                    "arkfix: ram/cold {} deferred (swap guard: {}); purged jemalloc/CAS cleanly, backing off",
                    job.reason.as_str(),
                    format_headroom_block(hr_pre, info_pre),
                );
            }
            continue;
        }

        let is_boot = job.reason == ReclaimReason::PostBoot;
        let swapped_at_clear = if is_boot { Vec::new() } else { snapshot_swapped_anon_pages() };
        if !clear_soft_dirty() {
            eprintln!("arkfix: ram/cold clear_refs failed ({}); skipping pass", job.reason.as_str());
            continue;
        }

        // Observe live server ticks; abort early if shutting down or superseded by a newer event.
        let clients = ENGINE_CLIENTS.load(Ordering::Relaxed);
        let gc_interval_s = f32::from_bits(ENGINE_GC_INTERVAL_BITS.load(Ordering::Relaxed) as u32);
        let observe_secs = observe_window_secs(job.observe_secs, job.reason, clients, gc_interval_s);
        let observe_until = Instant::now() + Duration::from_secs(observe_secs);
        let superseded = {
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.stop {
                    return;
                }
                if g.event_seq != job.seq {
                    break true;
                }
                let now = Instant::now();
                if now >= observe_until {
                    break false;
                }
                let (ng, _) = w
                    .cv
                    .wait_timeout(g, observe_until.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner());
                g = ng;
            }
        };
        if superseded {
            continue;
        }

        let rss_before = read_self_rss_bytes().unwrap_or(0);
        let batch_limit = if is_boot { BATCH_MAX_BYTES_BOOT } else { BATCH_MAX_BYTES_LIVE };
        // Read-hot set, every page live ticks faulted back in during the window (still-swapped
        // entries are ignored by the scan, which only pages out resident pages), pages learned hot on
        // an empty map, and, while clients keep the engine on its 120 s GC cycle, the busy refault set.
        // Empty maps (GC every 1,200 s) let the busy set go back to zswap.
        let clients_now = ENGINE_CLIENTS.load(Ordering::Relaxed);
        let skip_pages = if is_boot {
            Vec::new()
        } else {
            let base = merge_sorted_pages(&merge_sorted_pages(&hot_ws, &swapped_at_clear), &refault_idle);
            if clients_now > 0 { merge_sorted_pages(&base, &refault_busy) } else { base }
        };
        drop(swapped_at_clear);
        let st = reclaim_cold_pages_internal(batch_limit, true, is_boot, &skip_pages);
        drop(skip_pages);
        if STOP_REQUESTED.load(Ordering::Acquire) {
            return;
        }
        let rss_after = read_self_rss_bytes().unwrap_or(0);
        if job.reason == ReclaimReason::SaveWorld {
            SAVE_RECLAIM_RUNS.fetch_add(1, Ordering::Relaxed);
        }
        {
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            g.last_reclaim_done = Some(Instant::now());
            if st.stopped_swap_pressure {
                g.swap_pressured = true;
                if is_boot {
                    g.post_boot_deferred = true;
                }
            } else if rss_after > 0 {
                g.swap_pressured = false;
                g.baseline_rss_bytes = next_baseline_rss(job.reason, g.baseline_rss_bytes, rss_after, st.paged_out_bytes);
                LAST_BASELINE_RSS_BYTES.store(g.baseline_rss_bytes, Ordering::Relaxed);
            }
        }
        eprintln!(
            "arkfix: ram/cold {} reclaim (observe {observe_secs} s, clients={clients}): rss {:.1}->{:.1} MB paged_out={:.1} MB hot_dirty={:.1} MB hot_ws_kept={:.1} MB already_swapped={:.1} MB ({} madvise calls, {} errs={}, swap_stopped={}, {:.0} ms)",
            job.reason.as_str(),
            rss_before as f64 / 1_048_576.0,
            rss_after as f64 / 1_048_576.0,
            st.paged_out_bytes as f64 / 1_048_576.0,
            st.hot_dirty_bytes as f64 / 1_048_576.0,
            st.hot_ws_skipped_bytes as f64 / 1_048_576.0,
            st.already_swapped_bytes as f64 / 1_048_576.0,
            st.madvise_calls,
            st.madvise_errors,
            st.last_errno,
            st.stopped_swap_pressure,
            st.elapsed_ms,
        );
        // Refault learning: wait one window after the pass, then every page it paged out that live
        // ticks already faulted back in is hot on a period longer than the observe window.
        if !is_boot && !st.stopped_swap_pressure && st.paged_out_bytes > 0 {
            let gc_before = ENGINE_GC_PASSES.load(Ordering::Relaxed);
            let learn_at = Instant::now() + Duration::from_secs(refault_window_secs(clients_now, gc_interval_s));
            let interrupted = {
                let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if g.stop {
                        return;
                    }
                    if g.event_seq != job.seq {
                        break true;
                    }
                    let now = Instant::now();
                    if now >= learn_at {
                        break false;
                    }
                    let (ng, _) = w.cv.wait_timeout(g, learn_at.saturating_duration_since(now)).unwrap_or_else(|e| e.into_inner());
                    g = ng;
                }
            };
            let mut ranges = std::mem::take(&mut *LAST_PAGED_RANGES.lock().unwrap_or_else(|e| e.into_inner()));
            if !interrupted && !ranges.is_empty() {
                ranges.sort_unstable();
                let gc_passes = ENGINE_GC_PASSES.load(Ordering::Relaxed).wrapping_sub(gc_before);
                let target = refault_target(clients_now, gc_passes);
                if let Some(set) = target {
                    let refaulted = pages_in_ranges(&snapshot_resident_anon_pages(), &ranges);
                    let ws = if set == RefaultSet::Busy { &mut refault_busy } else { &mut refault_idle };
                    *ws = merge_sorted_pages(ws, &refaulted);
                    eprintln!(
                        "arkfix: ram/cold learned {:.1} MB refaulted within the window into the {} set (busy {:.1} MB, idle {:.1} MB)",
                        (refaulted.len() * PAGE_SIZE) as f64 / 1_048_576.0,
                        if set == RefaultSet::Busy { "busy" } else { "idle" },
                        (refault_busy.len() * PAGE_SIZE) as f64 / 1_048_576.0,
                        (refault_idle.len() * PAGE_SIZE) as f64 / 1_048_576.0,
                    );
                }
            }
        }
        // After PostBoot reclaim, wait 8 s for the live game thread to fault back its true
        // read-hot working set, then snapshot those resident pages so SaveWorld re-reclaims
        // never evict read-hot pages or cause game-thread major-fault spikes.
        if is_boot && !st.stopped_swap_pressure {
            let snap_at = Instant::now() + Duration::from_secs(HOT_WS_SNAPSHOT_DELAY_S);
            let interrupted = {
                let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if g.stop {
                        return;
                    }
                    if g.event_seq != job.seq {
                        break true;
                    }
                    let now = Instant::now();
                    if now >= snap_at {
                        break false;
                    }
                    let (ng, _) = w
                        .cv
                        .wait_timeout(g, snap_at.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner());
                    g = ng;
                }
            };
            if !interrupted {
                hot_ws = snapshot_resident_anon_pages();
                let rss_settled = read_self_rss_bytes().unwrap_or(rss_after);
                let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
                if rss_settled > 0 {
                    g.baseline_rss_bytes = rss_settled;
                    LAST_BASELINE_RSS_BYTES.store(rss_settled, Ordering::Relaxed);
                }
                eprintln!(
                    "arkfix: ram/cold snapshotted read-hot working set: {:.1} MB ({} pages, settled_rss={:.1} MB)",
                    (hot_ws.len() * PAGE_SIZE) as f64 / 1_048_576.0,
                    hot_ws.len(),
                    rss_settled as f64 / 1_048_576.0,
                );
            }
        }
    }
}

/// Schedules (or debounces/resets) a background cold-page reclaim pass for `reason`.
pub fn notify_reclaim_needed(reason: ReclaimReason, delay_before_clear_s: u64, observe_secs: u64) {
    if cold_reclaim_disabled() {
        return;
    }
    ensure_worker_started();
    let w = worker();
    let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
    if g.stop {
        return;
    }
    g.event_seq = g.event_seq.wrapping_add(1);
    let seq = g.event_seq;
    g.pending = Some(PendingReclaim {
        reason,
        clear_at: Instant::now() + Duration::from_secs(delay_before_clear_s),
        observe_secs,
        seq,
    });
    w.cv.notify_all();
}

/// Schedules the initial post-boot reclaim pass via the persistent background worker.
pub fn schedule_post_boot_reclaim(delay_before_clear_s: u64, observe_secs: u64) {
    notify_reclaim_needed(ReclaimReason::PostBoot, delay_before_clear_s, observe_secs);
}

/// Ensures the background reclaim worker is running after a hot-swap into an already-booted server
/// so it immediately snapshots the steady-state read-hot working set and monitors RSS drift.
pub fn ensure_steady_state_worker() {
    if cold_reclaim_disabled() {
        return;
    }
    ensure_worker_started();
}

/// Cleanly stops and joins the background worker on `arkfix` hot-swap deactivation.
pub fn shutdown() {
    STOP_REQUESTED.store(true, Ordering::Release);
    if let Some(w) = WORKER.get() {
        {
            let mut g = w.state.lock().unwrap_or_else(|e| e.into_inner());
            g.stop = true;
            g.pending = None;
            w.cv.notify_all();
        }
        if let Some(jh) = w.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = jh.join();
        }
    }
}

pub fn last_stats() -> (u64, u64, u64, u64) {
    (
        TOTAL_RECLAIM_RUNS.load(Ordering::Relaxed),
        LAST_PAGED_OUT_BYTES.load(Ordering::Relaxed),
        LAST_HOT_BYTES.load(Ordering::Relaxed),
        LAST_SWAPPED_BYTES.load(Ordering::Relaxed),
    )
}

pub fn save_reclaim_stats() -> (u64, u64) {
    (
        SAVE_RECLAIM_RUNS.load(Ordering::Relaxed),
        LAST_BASELINE_RSS_BYTES.load(Ordering::Relaxed),
    )
}

pub fn swap_pressure_skips() -> u64 {
    SWAP_PRESSURE_SKIPS.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_window_spans_one_gc_cycle_only_with_clients() {
        // Measured bug shape: 40 clients, 120 s GC, 8 s drift window evicted the GC working set.
        assert_eq!(observe_window_secs(8, ReclaimReason::RssDrift, 40, 120.0), 130);
        assert_eq!(observe_window_secs(5, ReclaimReason::SaveWorld, 1, 120.0), 130);
        assert_eq!(observe_window_secs(5, ReclaimReason::LivemodsReload, 1, 60.5), 71);
        // Empty map (GC every 1,200 s), boot pass, unknown/insane intervals keep the short window.
        assert_eq!(observe_window_secs(8, ReclaimReason::RssDrift, 0, 120.0), 8);
        assert_eq!(observe_window_secs(15, ReclaimReason::PostBoot, 40, 120.0), 15);
        assert_eq!(observe_window_secs(8, ReclaimReason::RssDrift, 40, f32::NAN), 8);
        assert_eq!(observe_window_secs(8, ReclaimReason::RssDrift, 40, 0.0), 8);
        assert_eq!(observe_window_secs(8, ReclaimReason::RssDrift, 40, 3600.0), 8);
        // Never shortens a longer base window.
        assert_eq!(observe_window_secs(300, ReclaimReason::RssDrift, 40, 120.0), 300);
    }

    #[test]
    fn refault_learning_splits_busy_and_idle_sets() {
        assert_eq!(refault_window_secs(40, 120.0), 130);
        assert_eq!(refault_window_secs(0, 120.0), IDLE_REFAULT_WINDOW_S);
        assert_eq!(refault_window_secs(40, f32::NAN), IDLE_REFAULT_WINDOW_S);
        assert_eq!(refault_target(40, 1), Some(RefaultSet::Busy));
        assert_eq!(refault_target(0, 0), Some(RefaultSet::Idle));
        // Empty map, window held the 1,200 s GC: its refaults are not idle-hot.
        assert_eq!(refault_target(0, 1), None);
        assert!(gc_pass_seen(119.9, 0.01));
        assert!(!gc_pass_seen(f32::NAN, 0.0));
    }

    #[test]
    fn pages_in_ranges_finds_refaulted_pages() {
        let ranges = [(0x10000, 0x13000), (0x20000, 0x21000)];
        let resident = [0x0f000, 0x10000, 0x12000, 0x13000, 0x1f000, 0x20000, 0x30000];
        assert_eq!(pages_in_ranges(&resident, &ranges), vec![0x10000, 0x12000, 0x20000]);
        assert!(pages_in_ranges(&resident, &[]).is_empty());
        assert!(pages_in_ranges(&[], &ranges).is_empty());
    }

    #[test]
    fn merge_sorted_pages_is_an_ascending_union() {
        assert_eq!(merge_sorted_pages(&[0x1000, 0x3000, 0x5000], &[0x2000, 0x3000, 0x6000]), vec![0x1000, 0x2000, 0x3000, 0x5000, 0x6000]);
        assert_eq!(merge_sorted_pages(&[], &[0x2000]), vec![0x2000]);
        assert_eq!(merge_sorted_pages(&[0x1000], &[]), vec![0x1000]);
        assert!(merge_sorted_pages(&[], &[]).is_empty());
        // The scan's cursor lookup must still find every page of the union.
        let u = merge_sorted_pages(&[0x1000, 0x9000], &[0x4000]);
        let mut cur = 0;
        assert!(is_page_in_sorted(&u, &mut cur, 0x1000));
        assert!(is_page_in_sorted(&u, &mut cur, 0x4000));
        assert!(!is_page_in_sorted(&u, &mut cur, 0x5000));
        assert!(is_page_in_sorted(&u, &mut cur, 0x9000));
    }

    #[test]
    fn parses_only_private_anon_rw_vmas_excluding_cas_and_stack() {
        let sample = "\
00400000-03e00000 r-xp 00000000 08:01 123 /srv/ark/ShooterGameServer
7d3400000000-7d3410000000 rw-p 00000000 00:00 0
7d3410000000-7d3510000000 rw-p 00000000 00:00 0
7d3600000000-7d3600004000 rw-p 00000000 00:00 0
7ffd00000000-7ffd00021000 rw-p 00000000 00:00 0                          [stack]
7ffe00000000-7ffe00100000 rw-p 00000000 08:01 456 /srv/ark/cache/ark-cas-v1.bin
";
        let vmas = parse_anon_vmas(sample, 0x7d34_1000_0000, 0x1_0000_0000);
        assert_eq!(vmas.len(), 1);
        assert_eq!(vmas[0], AnonVma { start: 0x7d34_0000_0000, end: 0x7d34_1000_0000 });
    }

    #[test]
    fn parses_proc_statm_rss_bytes() {
        assert_eq!(parse_statm_rss_bytes("1000000 80000 10000 500 0 70000 0\n"), Some(80_000 * 4096));
        assert_eq!(parse_statm_rss_bytes(""), None);
    }

    #[test]
    fn drift_trigger_and_hysteresis_prevent_active_player_thrash() {
        let base = 300 * 1024 * 1024;
        assert!(!should_trigger_drift_reclaim(base + 50 * 1024 * 1024, base, 120));
        assert!(!should_trigger_drift_reclaim(base + 120 * 1024 * 1024, base, 30));
        assert!(should_trigger_drift_reclaim(base + 120 * 1024 * 1024, base, 60));

        // If a drift pass found <32 MiB cold (active players genuinely hot), baseline rises so we don't loop.
        assert_eq!(next_baseline_rss(ReclaimReason::RssDrift, base, base + 110 * 1024 * 1024, 10 * 1024 * 1024), base + 110 * 1024 * 1024);
        // After SaveWorld reclaim, baseline resets cleanly to the reclaimed RSS.
        assert_eq!(next_baseline_rss(ReclaimReason::SaveWorld, base + 110 * 1024 * 1024, base + 5 * 1024 * 1024, 450 * 1024 * 1024), base + 5 * 1024 * 1024);
    }

    #[test]
    fn sorted_working_set_cursor_matches_ascending_pages() {
        let ws = [0x1000usize, 0x3000, 0x4000, 0x9000];
        let mut cursor = 0usize;
        assert!(!is_page_in_sorted(&ws, &mut cursor, 0x0000));
        assert!(is_page_in_sorted(&ws, &mut cursor, 0x1000));
        assert!(!is_page_in_sorted(&ws, &mut cursor, 0x2000));
        assert!(is_page_in_sorted(&ws, &mut cursor, 0x3000));
        assert!(is_page_in_sorted(&ws, &mut cursor, 0x4000));
        assert!(!is_page_in_sorted(&ws, &mut cursor, 0x5000));
        assert!(is_page_in_sorted(&ws, &mut cursor, 0x9000));
        assert!(!is_page_in_sorted(&ws, &mut cursor, 0xa000));
    }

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
        assert!(matches!(
            check_swap_headroom_info(info, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)),
            SwapHeadroom::SwapFreeLow { .. }
        ));

        // Healthy swap (10 GiB free) + healthy zswap (5.6 GiB / 16.4 GiB cap -> 34%) -> Ok
        let healthy = SwapMemInfo {
            swap_free_bytes: 10 * 1024 * 1024 * 1024,
            ..info
        };
        assert_eq!(
            check_swap_headroom_info(healthy, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)),
            SwapHeadroom::Ok
        );

        // Healthy SwapFree, but Zswap >= 85% of 35% of 47 GiB (~14.0 GiB) -> ZswapPoolHigh
        let zswap_high = SwapMemInfo {
            swap_free_bytes: 10 * 1024 * 1024 * 1024,
            zswap_bytes: 15 * 1024 * 1024 * 1024,
            ..info
        };
        assert!(matches!(
            check_swap_headroom_info(zswap_high, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)),
            SwapHeadroom::ZswapPoolHigh { .. }
        ));

        // No swap at all -> NoSwap
        let no_swap = SwapMemInfo { swap_total_bytes: 0, swap_free_bytes: 0, ..info };
        assert_eq!(
            check_swap_headroom_info(no_swap, DEFAULT_SWAP_FREE_FLOOR_BYTES, Some(35)),
            SwapHeadroom::NoSwap
        );
    }

    #[test]
    fn soft_dirty_and_madvise_pageout_work_unprivileged() {
        let len = 4 * 1024 * 1024;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0x5a, len) };
        assert!(clear_soft_dirty());
        // Touch first 64 KB so it stays hot/dirty; leave the rest cold.
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0x7b, 64 * 1024) };
        let rc = unsafe { libc::madvise((ptr as usize + 64 * 1024) as *mut c_void, len - 64 * 1024, MADV_PAGEOUT) };
        assert_eq!(rc, 0);
        unsafe { libc::munmap(ptr, len) };
    }
}
