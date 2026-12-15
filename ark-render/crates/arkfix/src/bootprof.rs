//! On-demand game-thread sampling profiler for `ShooterGameServer`: 200 Hz boot profile (`ARKFIX_BOOT_PROFILE=1`)
//! and a runtime profile of live ticks (`<state>/tick-profile.req` = `<secs> [hz]` -> `<state>/tick-profile.txt`),
//! the sudo-free replacement for `perf record` on the box (perf_event_paranoid=4).
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::resolve_state_dir;
use ark_server_abi::offsets::EXE_END;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_void};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::Instant;

/// Frames kept per sample: 32 reaches from a movement or PhysX leaf back to the tick that ran it
/// (16 cut most game-thread stacks off below their owner, Dec 14). 65,536 x 272 B = 17.8 MB while a
/// profile runs; a runtime profile frees it once its samples are copied.
const DEPTH: usize = 32;
const CAP: usize = 65_536; // 327 s at 200 Hz
const PERIOD_NS: libc::c_long = 5_000_000; // 5 ms (200 Hz)

pub const PHASE_STARTUP: u8 = 0;
pub const PHASE_LOAD_WORLD: u8 = 1;
pub const PHASE_POST_LOAD: u8 = 2;
/// Samples taken by the runtime tick profiler (never mixed with boot phases).
const PHASE_RUNTIME: u8 = 3;

const PHASE_NAMES: [&str; 3] = ["startup_to_loadworld", "load_world", "post_loadworld_to_tick"];

pub const TICK_PROFILE_REQ: &str = "tick-profile.req";
pub const TICK_PROFILE_TXT: &str = "tick-profile.txt";
const RUNTIME_MAX_SECS: u64 = 600;
const RUNTIME_DEFAULT_HZ: u64 = 1000;

#[derive(Clone, Copy)]
struct Sample {
    phase: u8,
    /// Game-thread CPU time (`CLOCK_THREAD_CPUTIME_ID`) when the sample fired: tells on-CPU samples
    /// from ones that landed while the thread slept between ticks.
    cpu_ns: u64,
    frames: [u64; DEPTH],
}

static SAMPLES_PTR: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PHASE: AtomicU8 = AtomicU8::new(PHASE_STARTUP);
static STACK_LO: AtomicUsize = AtomicUsize::new(0);
static STACK_HI: AtomicUsize = AtomicUsize::new(0);

struct TimerState {
    timer: libc::timer_t,
    started: Instant,
    phase_ms: [f64; 3],
    phase_start: Instant,
    out_dir: Option<PathBuf>,
}
unsafe impl Send for TimerState {}

static STATE: Mutex<Option<TimerState>> = Mutex::new(None);

unsafe extern "C" {
    fn __libc_current_sigrtmin() -> libc::c_int;
}

fn prof_signal() -> libc::c_int {
    unsafe { __libc_current_sigrtmin() + 10 }
}

fn should_enable(state_dir: Option<&PathBuf>) -> bool {
    if std::env::var("ARKFIX_BOOT_PROFILE")
        .ok()
        .is_some_and(|v| !v.trim().is_empty() && v.trim() != "0")
    {
        return true;
    }
    if let Some(dir) = state_dir
        && dir.join("boot-profile.req").exists()
    {
        return true;
    }
    if let Ok(arm) = std::fs::read_to_string("/tmp/arkfix-bootprof.arm") {
        let want = arm.trim();
        if !want.is_empty() {
            if state_dir.is_some_and(|d| d.to_string_lossy().contains(want)) {
                return true;
            }
            if let Ok(cmd) = std::fs::read("/proc/self/cmdline")
                && String::from_utf8_lossy(&cmd).contains(want)
            {
                return true;
            }
        }
    }
    false
}

/// Whether `fp` can be a saved frame (16 bytes: next frame, return address) inside the sampled
/// thread's stack `[lo, hi)`. Code built without frame pointers (PhysX, arkfix's asm stubs between
/// PhysX instructions) leaves any value in rbp: `fp + 16` wrapped past zero for rbp = -16 and the
/// handler read address 0xfffffffffffffff0 (SIGSEGV in a Stage 107 profile, run nratgu).
fn frame_in_stack(fp: usize, lo: usize, hi: usize) -> bool {
    fp >= lo && fp & 7 == 0 && fp.checked_add(16).is_some_and(|end| end <= hi)
}

extern "C" fn on_boot_sample(_sig: libc::c_int, _info: *mut libc::siginfo_t, uctx: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) || uctx.is_null() {
        return;
    }
    let ptr = SAMPLES_PTR.load(Ordering::Acquire) as *mut Sample;
    if ptr.is_null() {
        return;
    }
    let idx = NEXT.fetch_add(1, Ordering::Relaxed);
    if idx >= CAP {
        return;
    }
    let (lo, hi) = (STACK_LO.load(Ordering::Relaxed), STACK_HI.load(Ordering::Relaxed));
    let uc = unsafe { &*(uctx as *const libc::ucontext_t) };
    let slot = unsafe { &mut *ptr.add(idx) };
    slot.phase = PHASE.load(Ordering::Relaxed);
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // Async-signal-safe; the signal is delivered to the sampled thread, so this is its own CPU clock.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    slot.cpu_ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
    slot.frames.fill(0);
    slot.frames[0] = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as u64;
    let mut fp = uc.uc_mcontext.gregs[libc::REG_RBP as usize] as usize;
    for f in slot.frames.iter_mut().skip(1) {
        if !frame_in_stack(fp, lo, hi) {
            break;
        }
        let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const u64)) };
        *f = ret;
        if next <= fp || next - fp > 0x200000 {
            break;
        }
        fp = next;
    }
}

pub fn start_if_enabled() {
    let dir = resolve_state_dir();
    if !should_enable(dir.as_ref()) {
        return;
    }
    PHASE.store(PHASE_STARTUP, Ordering::Release);
    let Some(timer) = arm_sampler_on_current_thread(libc::CLOCK_MONOTONIC, PERIOD_NS) else { return };
    let now = Instant::now();
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(TimerState {
        timer,
        started: now,
        phase_ms: [0.0; 3],
        phase_start: now,
        out_dir: dir,
    });
    eprintln!("arkfix: boot profiler active (200 Hz CLOCK_MONOTONIC)");
}

/// Drops the sample buffer once the sampler is disarmed (the handler checks ACTIVE first and the
/// signal is ignored), so a live map keeps no 17.8 MB after a profile.
fn free_sample_buffer() {
    let addr = SAMPLES_PTR.swap(0, Ordering::AcqRel);
    if addr != 0 {
        let p: *mut Sample = std::ptr::with_exposed_provenance_mut(addr);
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, CAP)) });
    }
}

fn ensure_sample_buffer() {
    if SAMPLES_PTR.load(Ordering::Acquire) == 0 {
        let buf = vec![Sample { phase: 0, cpu_ns: 0, frames: [0; DEPTH] }; CAP].into_boxed_slice();
        SAMPLES_PTR.store(Box::into_raw(buf) as *mut Sample as usize, Ordering::Release);
    }
}

/// Points the sampler at the calling thread's stack, installs the signal handler and starts a
/// timer on `clock` whose signal is delivered only to this thread.
///
/// Boot uses `CLOCK_MONOTONIC` (wall time, the thread barely sleeps while loading). Runtime must
/// use `CLOCK_THREAD_CPUTIME_ID`: a wall-clock signal interrupts the game thread's frame-limiter
/// `clock_nanosleep`, which the kernel never restarts (EINTR even with `SA_RESTART`), so the
/// server ticks early: measured 3 Hz -> 1024 ticks/s and 0.8% -> 16% game-thread CPU at 2 kHz.
fn arm_sampler_on_current_thread(clock: libc::clockid_t, period_ns: libc::c_long) -> Option<libc::timer_t> {
    let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
    let mut base: *mut c_void = std::ptr::null_mut();
    let mut size: libc::size_t = 0;
    unsafe {
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            eprintln!("arkfix: bootprof pthread_getattr_np failed: {}", std::io::Error::last_os_error());
            return None;
        }
        libc::pthread_attr_getstack(&attr, &mut base, &mut size);
        libc::pthread_attr_destroy(&mut attr);
    }
    let lo = base as usize;
    STACK_LO.store(lo, Ordering::Relaxed);
    STACK_HI.store(lo.saturating_add(size), Ordering::Relaxed);

    ensure_sample_buffer();
    NEXT.store(0, Ordering::Relaxed);

    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction = on_boot_sample as *const () as usize;
    act.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
    unsafe { libc::sigemptyset(&mut act.sa_mask) };
    if unsafe { libc::sigaction(prof_signal(), &act, std::ptr::null_mut()) } != 0 {
        eprintln!("arkfix: bootprof sigaction failed: {}", std::io::Error::last_os_error());
        return None;
    }

    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::c_int;
    let mut ev: libc::sigevent = unsafe { std::mem::zeroed() };
    ev.sigev_signo = prof_signal();
    ev.sigev_notify = libc::SIGEV_THREAD_ID;
    ev.sigev_notify_thread_id = tid;
    let mut timer: libc::timer_t = std::ptr::null_mut();
    if unsafe { libc::timer_create(clock, &mut ev, &mut timer) } != 0 {
        eprintln!("arkfix: bootprof timer_create failed: {}", std::io::Error::last_os_error());
        return None;
    }

    ACTIVE.store(true, Ordering::Release);
    let spec = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: period_ns },
        it_value: libc::timespec { tv_sec: 0, tv_nsec: period_ns },
    };
    unsafe { libc::timer_settime(timer, 0, &spec, std::ptr::null_mut()) };
    Some(timer)
}

/// Stops and deletes the timer, then ignores (never defaults: an RT signal's default action is to
/// kill the process) any signal still in flight, so a hot-swapped-out handler is never entered.
fn disarm_sampler(timer: libc::timer_t) {
    ACTIVE.store(false, Ordering::Release);
    let disarmed = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
        it_value: libc::timespec { tv_sec: 0, tv_nsec: 0 },
    };
    unsafe {
        libc::timer_settime(timer, 0, &disarmed, std::ptr::null_mut());
        libc::timer_delete(timer);
        libc::signal(prof_signal(), libc::SIG_IGN);
    }
}

struct RuntimeProfile {
    timer: libc::timer_t,
    started: Instant,
    until: Instant,
    period_ns: u64,
    hz: u64,
    out: PathBuf,
    /// `GEngine->TimeBetweenPurgingPendingKillObjects` when the profile started.
    gc_interval_s: f32,
    /// Engine GC passes seen (`UWorld::TimeSinceLastPendingKillPurge` reset to 0 between frames).
    gc_passes: u32,
    last_since_purge: f32,
}
unsafe impl Send for RuntimeProfile {}

use crate::ram::cold::{ENGINE_GC_INTERVAL, WORLD_SINCE_PURGE, gc_pass_seen};

fn read_f32_at(base: usize, off: usize) -> f32 {
    if base < 0x10000 {
        return f32::NAN;
    }
    unsafe { *((base + off) as *const f32) }
}

static RUNTIME_ACTIVE: AtomicBool = AtomicBool::new(false);
static RUNTIME: Mutex<Option<RuntimeProfile>> = Mutex::new(None);

/// Parses a `tick-profile.req` body: `<secs> [hz]` (defaults 30 s, 1000 samples per game-thread
/// CPU-second; secs 1..=600, hz 50..=1000: CPU-clock timers fire on the 1 ms scheduler tick).
pub(crate) fn parse_runtime_req(body: &str) -> (u64, u64) {
    let mut it = body.split_whitespace();
    let secs = it.next().and_then(|s| s.parse::<u64>().ok()).filter(|&s| (1..=RUNTIME_MAX_SECS).contains(&s)).unwrap_or(30);
    let hz = it.next().and_then(|s| s.parse::<u64>().ok()).filter(|&h| (50..=1000).contains(&h)).unwrap_or(RUNTIME_DEFAULT_HZ);
    (secs, hz)
}

/// Game thread, between frames: starts a runtime profile if `<dir>/tick-profile.req` exists.
pub(crate) fn poll_runtime_request(dir: &std::path::Path) {
    if RUNTIME_ACTIVE.load(Ordering::Relaxed) || ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let req = dir.join(TICK_PROFILE_REQ);
    let Ok(body) = std::fs::read_to_string(&req) else { return };
    let _ = std::fs::remove_file(&req);
    let (secs, hz) = parse_runtime_req(&body);
    let period_ns = 1_000_000_000 / hz;
    PHASE.store(PHASE_RUNTIME, Ordering::Release);
    let Some(timer) = arm_sampler_on_current_thread(libc::CLOCK_THREAD_CPUTIME_ID, period_ns as libc::c_long) else { return };
    let now = Instant::now();
    *RUNTIME.lock().unwrap_or_else(|e| e.into_inner()) = Some(RuntimeProfile {
        timer,
        started: now,
        until: now + std::time::Duration::from_secs(secs),
        period_ns,
        hz,
        out: dir.join(TICK_PROFILE_TXT),
        gc_interval_s: read_f32_at(unsafe { *(ark_server_abi::offsets::GENGINE as *const usize) }, ENGINE_GC_INTERVAL),
        gc_passes: 0,
        last_since_purge: f32::NAN,
    });
    RUNTIME_ACTIVE.store(true, Ordering::Release);
    eprintln!("arkfix: tick profiler active ({secs} s at {hz} Hz on the game thread)");
}

/// Game thread, every frame end: one relaxed load while idle; writes the report when time is up.
#[inline]
pub(crate) fn runtime_frame_end(world: usize) {
    if RUNTIME_ACTIVE.load(Ordering::Relaxed) {
        if let Some(rp) = RUNTIME.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let now = read_f32_at(world, WORLD_SINCE_PURGE);
            if gc_pass_seen(rp.last_since_purge, now) {
                rp.gc_passes += 1;
            }
            rp.last_since_purge = now;
        }
        finish_runtime(false);
    }
}

/// Stops a running runtime profile before this generation is hot-swapped out.
pub(crate) fn deactivate_runtime() {
    if RUNTIME_ACTIVE.load(Ordering::Relaxed) {
        finish_runtime(true);
    }
}

fn finish_runtime(force: bool) {
    let mut g = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rp) = g.as_ref() else { return };
    if !force && Instant::now() < rp.until {
        return;
    }
    let rp = g.take().unwrap();
    drop(g);
    disarm_sampler(rp.timer);
    RUNTIME_ACTIVE.store(false, Ordering::Release);
    let wall_s = rp.started.elapsed().as_secs_f64();
    let ptr = SAMPLES_PTR.load(Ordering::Acquire) as *const Sample;
    let count = NEXT.load(Ordering::Acquire).min(CAP);
    if ptr.is_null() || count == 0 {
        return;
    }
    // Copy (~9 MB at most, ~2 ms) and aggregate/symbolize on a helper thread so ending a profile
    // never stalls a tick. Hot-swap never unloads an old generation (no dlclose), so the thread's
    // code stays mapped even if this generation is swapped out meanwhile.
    let raw: Vec<Sample> = unsafe { std::slice::from_raw_parts(ptr, count) }.to_vec();
    free_sample_buffer();
    let _ = std::thread::Builder::new()
        .name("arkfix-tickprof".into())
        .spawn(move || write_runtime_report(&raw, &rp, wall_s, force));
}

fn write_runtime_report(raw: &[Sample], rp: &RuntimeProfile, wall_s: f64, force: bool) {
    let count = raw.len();
    let cpu: Vec<u64> = raw.iter().map(|s| s.cpu_ns).collect();
    let on = on_cpu_mask(&cpu, rp.period_ns);
    let pairs: Vec<(u8, &[u64])> = raw
        .iter()
        .zip(&on)
        .filter(|&(s, &on)| on && s.phase == PHASE_RUNTIME)
        .map(|(s, _)| (s.phase, &s.frames[..]))
        .collect();
    let gt_cpu_ms = raw.last().map_or(0, |l| l.cpu_ns.saturating_sub(raw[0].cpu_ns)) as f64 / 1e6;
    let (n, self_top, incl_top) = aggregate_counts(&pairs, Some(PHASE_RUNTIME));
    let mut report = String::with_capacity(16384);
    let _ = writeln!(
        report,
        "tick_profile wall_s={wall_s:.1} hz={} samples={count} on_cpu={n} gt_cpu_ms={gt_cpu_ms:.1} gt_cpu_pct={:.2} gc_interval_s={:.1} gc_passes={}{}",
        rp.hz,
        gt_cpu_ms / (wall_s * 10.0),
        rp.gc_interval_s,
        rp.gc_passes,
        if force { " (stopped early by hot-swap)" } else { "" }
    );
    let _ = writeln!(report, "-- SELF TOP 60 (on-CPU samples; exe addrs in 64-byte buckets) --");
    for &(addr, hits) in self_top.iter().take(60) {
        let _ = writeln!(report, "  {:5.1}% ({:5})  {:#x}  {}", hits as f64 * 100.0 / n.max(1) as f64, hits, addr, symbol_label(addr));
    }
    let _ = writeln!(report, "-- INCLUSIVE TOP 80 --");
    for &(addr, hits) in incl_top.iter().take(80) {
        let _ = writeln!(report, "  {:5.1}% ({:5})  {:#x}  {}", hits as f64 * 100.0 / n.max(1) as f64, hits, addr, symbol_label(addr));
    }
    atomic_write_logged("arkfix", &rp.out, &report);
    // Folded stacks (`count addr;addr;...`, leaf first) for call chains and flamegraphs offline.
    let folded = fold_stacks(&pairs);
    let mut labels: HashMap<u64, String> = HashMap::new();
    let mut text = String::with_capacity(folded.len() * 96);
    for (frames, hits) in &folded {
        let _ = write!(text, "{hits}");
        for (i, a) in frames.iter().enumerate() {
            let l = labels.entry(*a).or_insert_with(|| symbol_label(*a));
            let _ = write!(text, "{}{}", if i == 0 { ' ' } else { ';' }, l);
        }
        text.push('\n');
    }
    atomic_write_logged("arkfix", &rp.out.with_extension("stacks"), &text);
    eprintln!("arkfix: tick profile saved to {} ({count} samples, {n} on-CPU, {wall_s:.1} s)", rp.out.display());
}

/// Counts identical stacks (frames up to the first 0), most frequent first.
pub(crate) fn fold_stacks(samples: &[(u8, &[u64])]) -> Vec<(Vec<u64>, usize)> {
    let mut m: HashMap<Vec<u64>, usize> = HashMap::new();
    for &(_, frames) in samples {
        let stack: Vec<u64> = frames.iter().copied().take_while(|&a| a != 0).collect();
        if !stack.is_empty() {
            *m.entry(stack).or_insert(0) += 1;
        }
    }
    let mut v: Vec<(Vec<u64>, usize)> = m.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// A sample is on-CPU when the thread's CPU clock advanced by at least half a sampling period since
/// the previous sample (the first sample has no predecessor and is dropped).
pub(crate) fn on_cpu_mask(cpu_ns: &[u64], period_ns: u64) -> Vec<bool> {
    let mut out = Vec::with_capacity(cpu_ns.len());
    for (i, &c) in cpu_ns.iter().enumerate() {
        out.push(i > 0 && c.saturating_sub(cpu_ns[i - 1]) >= period_ns / 2);
    }
    out
}

pub fn set_phase(next: u8) {
    if !ACTIVE.load(Ordering::Relaxed) || RUNTIME_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let prev = PHASE.swap(next, Ordering::AcqRel);
    if let Ok(mut g) = STATE.lock()
        && let Some(st) = g.as_mut()
    {
        let now = Instant::now();
        if (prev as usize) < 3 {
            st.phase_ms[prev as usize] += now.duration_since(st.phase_start).as_secs_f64() * 1000.0;
        }
        st.phase_start = now;
    }
}

fn symbol_label(addr: u64) -> String {
    if addr < EXE_END as u64 {
        return format!("exe:{addr:#x}");
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(addr as *const c_void, &mut info) } != 0 {
        let lib = if !info.dli_fname.is_null() {
            unsafe { CStr::from_ptr(info.dli_fname) }
                .to_string_lossy()
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };
        if !info.dli_sname.is_null() {
            return format!("{lib}!{}", unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy());
        }
        if !lib.is_empty() {
            let off = addr.saturating_sub(info.dli_fbase as u64);
            return format!("{lib}+{off:#x}");
        }
    }
    format!("{addr:#x}")
}

fn bucket_addr(addr: u64) -> u64 {
    // Group exe addresses in 64-byte buckets to coalesce inner loops before symbol lookup.
    if addr < EXE_END as u64 { addr & !0x3f } else { addr }
}

pub(crate) fn aggregate_counts(samples: &[(u8, &[u64])], phase_filter: Option<u8>) -> (usize, Vec<(u64, usize)>, Vec<(u64, usize)>) {
    let mut total = 0usize;
    let mut self_map: HashMap<u64, usize> = HashMap::new();
    let mut incl_map: HashMap<u64, usize> = HashMap::new();
    let mut seen: HashSet<u64> = HashSet::with_capacity(DEPTH);
    for &(ph, frames) in samples {
        if phase_filter.is_some_and(|want| want != ph) {
            continue;
        }
        let rip = frames.first().copied().unwrap_or(0);
        if rip == 0 {
            continue;
        }
        total += 1;
        *self_map.entry(bucket_addr(rip)).or_insert(0) += 1;
        seen.clear();
        for &a in frames {
            if a == 0 {
                break;
            }
            let b = bucket_addr(a);
            if seen.insert(b) {
                *incl_map.entry(b).or_insert(0) += 1;
            }
        }
    }
    let mut self_top: Vec<(u64, usize)> = self_map.into_iter().collect();
    self_top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut incl_top: Vec<(u64, usize)> = incl_map.into_iter().collect();
    incl_top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    (total, self_top, incl_top)
}

pub fn finish_and_dump() {
    if RUNTIME_ACTIVE.load(Ordering::Relaxed) || !ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(mut st) = STATE.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let disarmed = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
        it_value: libc::timespec { tv_sec: 0, tv_nsec: 0 },
    };
    unsafe {
        libc::timer_settime(st.timer, 0, &disarmed, std::ptr::null_mut());
        libc::timer_delete(st.timer);
    }
    let last_ph = PHASE.load(Ordering::Relaxed) as usize;
    if last_ph < 3 {
        st.phase_ms[last_ph] += st.phase_start.elapsed().as_secs_f64() * 1000.0;
    }
    let total_ms = st.started.elapsed().as_secs_f64() * 1000.0;

    let ptr = SAMPLES_PTR.load(Ordering::Acquire) as *const Sample;
    let count = NEXT.load(Ordering::Acquire).min(CAP);
    if ptr.is_null() || count == 0 {
        return;
    }
    let raw = unsafe { std::slice::from_raw_parts(ptr, count) };
    let pairs: Vec<(u8, &[u64])> = raw.iter().map(|s| (s.phase, &s.frames[..])).collect();

    let mut report = String::with_capacity(8192);
    let _ = writeln!(
        report,
        "boot_profile total_ms={total_ms:.1} samples={count} startup_ms={:.1} load_world_ms={:.1} post_load_ms={:.1}",
        st.phase_ms[0], st.phase_ms[1], st.phase_ms[2]
    );
    for (ph, ph_name) in PHASE_NAMES.iter().enumerate() {
        let (n, self_top, incl_top) = aggregate_counts(&pairs, Some(ph as u8));
        let _ = writeln!(report, "\n=== PHASE {ph}: {ph_name} ({:.1} ms, {n} samples) ===", st.phase_ms[ph]);
        if n == 0 {
            continue;
        }
        let _ = writeln!(report, "-- SELF TOP 25 --");
        for &(addr, hits) in self_top.iter().take(25) {
            let pct = hits as f64 * 100.0 / n as f64;
            let _ = writeln!(report, "  {:5.1}% ({:5})  {:#x}  {}", pct, hits, addr, symbol_label(addr));
        }
        let _ = writeln!(report, "-- INCLUSIVE TOP 25 --");
        for &(addr, hits) in incl_top.iter().take(25) {
            let pct = hits as f64 * 100.0 / n as f64;
            let _ = writeln!(report, "  {:5.1}% ({:5})  {:#x}  {}", pct, hits, addr, symbol_label(addr));
        }
    }
    let _ = atomic_write_logged("arkfix", PathBuf::from("/tmp/arkfix-bootprof-latest.txt").as_path(), &report);
    if let Some(ref d) = st.out_dir {
        atomic_write_logged("arkfix", &d.join("boot-profile.txt"), &report);
    }
    eprintln!(
        "arkfix: boot profile saved ({count} samples, startup={:.1}s, load_world={:.1}s, post_load={:.1}s, total={:.1}s)",
        st.phase_ms[0] / 1000.0,
        st.phase_ms[1] / 1000.0,
        st.phase_ms[2] / 1000.0,
        total_ms / 1000.0
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_pointer_near_the_top_of_the_address_space_is_not_a_frame() {
        let (lo, hi) = (0x7ffd_0000_0000usize, 0x7ffd_0080_0000usize);
        assert!(frame_in_stack(lo, lo, hi));
        assert!(frame_in_stack(hi - 16, lo, hi));
        assert!(!frame_in_stack(hi - 8, lo, hi));
        assert!(!frame_in_stack(lo + 4, lo, hi));
        assert!(!frame_in_stack(lo - 16, lo, hi));
        // rbp = -16 in PhysX code: `fp + 16` wrapped to 0 and passed the old check.
        assert!(!frame_in_stack(usize::MAX - 15, lo, usize::MAX));
        assert!(!frame_in_stack(usize::MAX - 15, lo, hi));
    }

    #[test]
    fn runtime_req_parses_secs_and_hz_with_safe_defaults() {
        assert_eq!(parse_runtime_req("60 500"), (60, 500));
        assert_eq!(parse_runtime_req("60 2000"), (60, 1000));
        assert_eq!(parse_runtime_req("45\n"), (45, 1000));
        assert_eq!(parse_runtime_req(""), (30, 1000));
        // Out-of-range values fall back instead of starving or flooding the game thread.
        assert_eq!(parse_runtime_req("0 10"), (30, 1000));
        assert_eq!(parse_runtime_req("9999 99999"), (30, 1000));
    }

    #[test]
    fn gc_pass_is_a_purge_timer_reset() {
        assert!(gc_pass_seen(3.2, 0.0));
        assert!(gc_pass_seen(3.2, 0.008));
        assert!(!gc_pass_seen(3.2, 3.208));
        assert!(!gc_pass_seen(f32::NAN, 0.0));
        assert!(!gc_pass_seen(1.0, f32::NAN));
    }

    #[test]
    fn fold_stacks_counts_identical_stacks_and_stops_at_zero() {
        let a = [0x10u64, 0x20, 0, 0x99];
        let b = [0x10u64, 0x20, 0, 0];
        let c = [0x30u64, 0, 0, 0];
        let z = [0u64; 4];
        let folded = fold_stacks(&[(3, &a[..]), (3, &b[..]), (3, &c[..]), (3, &z[..])]);
        assert_eq!(folded, vec![(vec![0x10, 0x20], 2), (vec![0x30], 1)]);
    }

    #[test]
    fn on_cpu_mask_keeps_samples_where_the_thread_ran() {
        // 1 ms period: ran a full period, slept, ran half, ran a sliver.
        let cpu = [5_000_000u64, 6_000_000, 6_000_000, 6_500_000, 6_600_000];
        assert_eq!(on_cpu_mask(&cpu, 1_000_000), vec![false, true, false, true, false]);
        assert!(on_cpu_mask(&[], 1_000_000).is_empty());
    }

    #[test]
    fn aggregate_counts_separates_phases_and_deduplicates_inclusive_frames() {
        let s1 = [0x1004u64, 0x2008, 0x2010, 0x3000];
        let s2 = [0x100cu64, 0x3004, 0];
        let s3 = [0x4000u64, 0x3008, 0];
        let samples = vec![(0u8, &s1[..]), (0u8, &s2[..]), (1u8, &s3[..])];

        let (n0, self0, incl0) = aggregate_counts(&samples, Some(0));
        assert_eq!(n0, 2);
        assert_eq!(self0[0], (0x1000, 2));
        // 0x2008 and 0x2010 share bucket 0x2000 and must only count once per sample.
        assert!(incl0.iter().any(|&(a, c)| a == 0x2000 && c == 1));
        assert!(incl0.iter().any(|&(a, c)| a == 0x3000 && c == 2));

        let (n1, self1, _) = aggregate_counts(&samples, Some(1));
        assert_eq!(n1, 1);
        assert_eq!(self1[0], (0x4000, 1));
    }
}
