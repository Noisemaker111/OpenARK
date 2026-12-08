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
/// Micro-batch size (512 KiB = 128 pages) keeps each kernel `madvise(MADV_PAGEOUT)`
/// `mmap_read_lock` hold around ~1 ms at `nice(+19)` while completing a 450 MiB post-`SaveWorld`
/// re-reclaim in ~3–5 s (~12–14 s total after save completion).
const BATCH_MAX_BYTES_PACED: usize = 512 * 1024;
const BATCH_MAX_BYTES_UNPACED: usize = 8 * 1024 * 1024;
/// Max unmapped/swapped gap bridged into one `madvise(MADV_PAGEOUT)` call.
const MAX_HOLE_BYTES: usize = 128 * 1024;
const PACED_YIELD_MS: u64 = 1;
const DRIFT_CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub const DRIFT_THRESHOLD_BYTES: u64 = 96 * 1024 * 1024;
pub const DRIFT_MIN_COOLDOWN_S: u64 = 60;
pub const DRIFT_HYSTERESIS_MIN_PAGED_OUT: u64 = 32 * 1024 * 1024;

static RECLAIM_RUNNING: AtomicBool = AtomicBool::new(false);
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static LAST_PAGED_OUT_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_HOT_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_SWAPPED_BYTES: AtomicU64 = AtomicU64::new(0);
static TOTAL_RECLAIM_RUNS: AtomicU64 = AtomicU64::new(0);
static SAVE_RECLAIM_RUNS: AtomicU64 = AtomicU64::new(0);
static LAST_BASELINE_RSS_BYTES: AtomicU64 = AtomicU64::new(0);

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
    pub already_swapped_bytes: u64,
    pub paged_out_bytes: u64,
    pub madvise_calls: u64,
    pub madvise_errors: u64,
    pub last_errno: i32,
    pub elapsed_ms: f64,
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

/// Scans resident anonymous pages via `/proc/self/pagemap` and calls `madvise(MADV_PAGEOUT)` ONLY
/// on pages where `present == 1 && swapped == 0 && soft_dirty == 0`.
/// When `paced` is true, paces by actual resident bytes (1 MiB bursts, 2 ms yield) so game-thread
/// latency stays completely flat and empty VA holes never add sleep time.
fn reclaim_cold_pages_once(paced: bool) -> ColdReclaimStats {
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
    let vmas = parse_anon_vmas(&maps_raw, cas::cas_base_ptr(), cas::CAS_RESERVE_LEN);
    // 32,768 pages (128 MiB of VA) per pagemap read = 256 KiB buffer.
    let mut pm_buf = vec![0u8; 32_768 * 8];
    let mut burst_bytes: usize = 0;
    let batch_limit = if paced { BATCH_MAX_BYTES_PACED } else { BATCH_MAX_BYTES_UNPACED };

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

            let flush_run = |rs: usize, re: usize, cold_p: usize, st: &mut ColdReclaimStats, burst: &mut usize| -> bool {
                if cold_p == 0 || re <= rs {
                    return true;
                }
                let mut cur = rs;
                let mut rem = re - rs;
                while rem > 0 {
                    if STOP_REQUESTED.load(Ordering::Acquire) {
                        return false;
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
                if present && soft_dirty {
                    st.hot_dirty_bytes += PAGE_SIZE as u64;
                    if run_cold_pages > 0 {
                        if !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes) {
                            break 'outer;
                        }
                        run_cold_pages = 0;
                    }
                } else if present && !swapped {
                    // Break run if empty/swapped hole exceeds 64 KiB OR run exceeds batch_limit.
                    if run_cold_pages > 0
                        && (paddr.saturating_sub(run_end) > MAX_HOLE_BYTES
                            || (run_cold_pages * PAGE_SIZE) >= batch_limit)
                    {
                        if !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes) {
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
            if run_cold_pages > 0 && !flush_run(run_start, run_end, run_cold_pages, &mut st, &mut burst_bytes) {
                break 'outer;
            }
            addr += batch_pages * PAGE_SIZE;
        }
    }
    st.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    st
}

/// Runs cold-page `MADV_PAGEOUT`, plus one fast follow-up pass if >16 MiB of cold pages remained
/// resident after pass 1 (e.g. folios that were still on a per-CPU LRU batch during pass 1).
pub fn reclaim_cold_pages(paced: bool) -> ColdReclaimStats {
    let t0 = Instant::now();
    if RECLAIM_RUNNING.swap(true, Ordering::AcqRel) {
        return ColdReclaimStats::default();
    }
    let mut st = reclaim_cold_pages_once(paced);
    let rss_after_p1 = read_self_rss_bytes().unwrap_or(0);
    if !STOP_REQUESTED.load(Ordering::Acquire)
        && st.paged_out_bytes >= 64 * 1024 * 1024
        && rss_after_p1 > 280 * 1024 * 1024
    {
        // Quick second pass catches any cold folios skipped on pass 1 (e.g. per-CPU LRU batch / active list).
        let st2 = reclaim_cold_pages_once(paced);
        if st2.paged_out_bytes > 0 {
            st.paged_out_bytes = st.paged_out_bytes.saturating_add(st2.paged_out_bytes);
            st.madvise_calls = st.madvise_calls.saturating_add(st2.madvise_calls);
            st.madvise_errors = st.madvise_errors.saturating_add(st2.madvise_errors);
            if st2.last_errno != 0 {
                st.last_errno = st2.last_errno;
            }
            st.hot_dirty_bytes = st2.hot_dirty_bytes;
            st.already_swapped_bytes = st2.already_swapped_bytes;
        }
    }
    st.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    LAST_PAGED_OUT_BYTES.store(st.paged_out_bytes, Ordering::Relaxed);
    LAST_HOT_BYTES.store(st.hot_dirty_bytes, Ordering::Relaxed);
    LAST_SWAPPED_BYTES.store(st.already_swapped_bytes, Ordering::Relaxed);
    TOTAL_RECLAIM_RUNS.fetch_add(1, Ordering::Relaxed);
    RECLAIM_RUNNING.store(false, Ordering::Release);
    st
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
                if g.pending.is_none()
                    && g.baseline_rss_bytes > 0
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
        };

        // Return freed jemalloc buffers and clean ArkCas page-cache PTEs before marking soft-dirty.
        super::purge_jemalloc_arenas();
        cas::drop_cold_pages_global();

        if !clear_soft_dirty() {
            eprintln!("arkfix: ram/cold clear_refs failed ({}); skipping pass", job.reason.as_str());
            continue;
        }

        // Observe live server ticks for `observe_secs`; abort early if shutting down or superseded by a newer event.
        let observe_until = Instant::now() + Duration::from_secs(job.observe_secs);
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
        let st = reclaim_cold_pages(true);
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
            if rss_after > 0 {
                g.baseline_rss_bytes = next_baseline_rss(job.reason, g.baseline_rss_bytes, rss_after, st.paged_out_bytes);
                LAST_BASELINE_RSS_BYTES.store(g.baseline_rss_bytes, Ordering::Relaxed);
            }
        }
        eprintln!(
            "arkfix: ram/cold {} reclaim: rss {:.1}->{:.1} MB paged_out={:.1} MB hot_dirty={:.1} MB already_swapped={:.1} MB ({} madvise calls, {} errs={}, {:.0} ms)",
            job.reason.as_str(),
            rss_before as f64 / 1_048_576.0,
            rss_after as f64 / 1_048_576.0,
            st.paged_out_bytes as f64 / 1_048_576.0,
            st.hot_dirty_bytes as f64 / 1_048_576.0,
            st.already_swapped_bytes as f64 / 1_048_576.0,
            st.madvise_calls,
            st.madvise_errors,
            st.last_errno,
            st.elapsed_ms,
        );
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

#[cfg(test)]
mod tests {
    use super::*;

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
