//! On-demand 200 Hz POSIX-timer wall-clock boot profiler (`ARKFIX_BOOT_PROFILE=1`) for `ShooterGameServer`.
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

const DEPTH: usize = 16;
const CAP: usize = 65_536; // 327 s at 200 Hz
const PERIOD_NS: libc::c_long = 5_000_000; // 5 ms (200 Hz)

pub const PHASE_STARTUP: u8 = 0;
pub const PHASE_LOAD_WORLD: u8 = 1;
pub const PHASE_POST_LOAD: u8 = 2;

const PHASE_NAMES: [&str; 3] = ["startup_to_loadworld", "load_world", "post_loadworld_to_tick"];

#[derive(Clone, Copy)]
struct Sample {
    phase: u8,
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
    slot.frames.fill(0);
    slot.frames[0] = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as u64;
    let mut fp = uc.uc_mcontext.gregs[libc::REG_RBP as usize] as usize;
    for f in slot.frames.iter_mut().skip(1) {
        if fp < lo || fp + 16 > hi || (fp & 7) != 0 {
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
    let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
    let mut base: *mut c_void = std::ptr::null_mut();
    let mut size: libc::size_t = 0;
    unsafe {
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            eprintln!("arkfix: bootprof pthread_getattr_np failed: {}", std::io::Error::last_os_error());
            return;
        }
        libc::pthread_attr_getstack(&attr, &mut base, &mut size);
        libc::pthread_attr_destroy(&mut attr);
    }
    let lo = base as usize;
    STACK_LO.store(lo, Ordering::Relaxed);
    STACK_HI.store(lo.saturating_add(size), Ordering::Relaxed);

    if SAMPLES_PTR.load(Ordering::Acquire) == 0 {
        let buf = vec![Sample { phase: 0, frames: [0; DEPTH] }; CAP].into_boxed_slice();
        SAMPLES_PTR.store(Box::into_raw(buf) as *mut Sample as usize, Ordering::Release);
    }
    NEXT.store(0, Ordering::Relaxed);
    PHASE.store(PHASE_STARTUP, Ordering::Release);

    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction = on_boot_sample as *const () as usize;
    act.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
    unsafe { libc::sigemptyset(&mut act.sa_mask) };
    if unsafe { libc::sigaction(prof_signal(), &act, std::ptr::null_mut()) } != 0 {
        eprintln!("arkfix: bootprof sigaction failed: {}", std::io::Error::last_os_error());
        return;
    }

    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::c_int;
    let mut ev: libc::sigevent = unsafe { std::mem::zeroed() };
    ev.sigev_signo = prof_signal();
    ev.sigev_notify = libc::SIGEV_THREAD_ID;
    ev.sigev_notify_thread_id = tid;
    let mut timer: libc::timer_t = std::ptr::null_mut();
    if unsafe { libc::timer_create(libc::CLOCK_MONOTONIC, &mut ev, &mut timer) } != 0 {
        eprintln!("arkfix: bootprof timer_create failed: {}", std::io::Error::last_os_error());
        return;
    }

    ACTIVE.store(true, Ordering::Release);
    let spec = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: PERIOD_NS },
        it_value: libc::timespec { tv_sec: 0, tv_nsec: PERIOD_NS },
    };
    unsafe { libc::timer_settime(timer, 0, &spec, std::ptr::null_mut()) };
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

pub fn set_phase(next: u8) {
    if !ACTIVE.load(Ordering::Relaxed) {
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
    if !ACTIVE.swap(false, Ordering::AcqRel) {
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
