//! Game-thread 1 kHz POSIX-timer sampling profiler (`sampler.start`/`sampler.stop` -> `sampler.txt`).
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{SAMPLER_START, SAMPLER_STOP, SAMPLER_TXT, SERVER_SYMBOL_MAP};
use ark_server_abi::offsets::EXE_END;
use ark_server_abi::watch::Changed;
use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const DEPTH: usize = 48;
const CAP: usize = 1 << 15; // 32 s at 1 kHz
const PERIOD_NS: libc::c_long = 1_000_000;

static mut SAMPLES: [[u64; DEPTH]; CAP] = [[0; DEPTH]; CAP];
static NEXT: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static STACK_LO: AtomicUsize = AtomicUsize::new(0);
static STACK_HI: AtomicUsize = AtomicUsize::new(0);

struct Run {
    timer: libc::timer_t,
    started: std::time::Instant,
    filter: String,
}
unsafe impl Send for Run {}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
static SLOW_NS: AtomicU64 = AtomicU64::new(0);
static FRAME_FIRST: AtomicUsize = AtomicUsize::new(0);
static FRAME_START_NS: AtomicU64 = AtomicU64::new(0);
static SLOW_FRAMES: Mutex<Vec<u64>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn __libc_current_sigrtmin() -> libc::c_int;
}

fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn signal() -> libc::c_int {
    unsafe { __libc_current_sigrtmin() + 9 }
}

extern "C" fn on_sample(_sig: libc::c_int, _info: *mut libc::siginfo_t, uctx: *mut c_void) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let i = NEXT.fetch_add(1, Ordering::Relaxed);
    if i >= CAP || uctx.is_null() {
        return;
    }
    let (lo, hi) = (STACK_LO.load(Ordering::Relaxed), STACK_HI.load(Ordering::Relaxed));
    let uc = unsafe { &*(uctx as *const libc::ucontext_t) };
    let out = unsafe { &mut *std::ptr::addr_of_mut!(SAMPLES[i]) };
    out.fill(0);
    out[0] = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as u64;
    let mut fp = uc.uc_mcontext.gregs[libc::REG_RBP as usize] as usize;
    let mut filled = 1usize;
    for slot in out.iter_mut().skip(1) {
        if fp < lo || fp + 16 > hi || fp % 8 != 0 {
            break;
        }
        let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const u64)) };
        *slot = ret;
        filled += 1;
        if next <= fp {
            break;
        }
        fp = next;
    }
    // When sampling inside `-fomit-frame-pointer` code (PhysX / libc), `rbp` fails to unwind.
    // Scan stack slots above RSP for `ShooterGameServer` `.text` return addresses preceded by a `call`.
    if filled <= 2 {
        let rsp = uc.uc_mcontext.gregs[libc::REG_RSP as usize] as usize;
        if rsp >= lo && rsp + 8 <= hi && rsp % 8 == 0 {
            let max_slots = ((hi - rsp) / 8).min(4096);
            for k in 0..max_slots {
                if filled >= DEPTH {
                    break;
                }
                let cand = unsafe { *((rsp + k * 8) as *const u64) };
                if (0x65_0000..0x3ef_0000).contains(&cand) {
                    let p = cand as usize;
                    let is_call = unsafe {
                        *((p - 5) as *const u8) == 0xe8
                            || (*((p - 2) as *const u8) == 0xff && (*((p - 1) as *const u8) & 0x38) == 0x10)
                            || (*((p - 3) as *const u8) == 0xff && (*((p - 2) as *const u8) & 0x38) == 0x10)
                            || (*((p - 4) as *const u8) == 0xff && (*((p - 3) as *const u8) & 0x38) == 0x10)
                            || (*((p - 6) as *const u8) == 0xff && (*((p - 5) as *const u8) & 0x38) == 0x10)
                    };
                    if is_call {
                        out[filled] = cand;
                        filled += 1;
                    }
                }
            }
        }
    }
}

fn start(dir: &Path, filter: String) -> Result<(), String> {
    let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
    let mut base: *mut c_void = std::ptr::null_mut();
    let mut size: libc::size_t = 0;
    unsafe {
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return Err("pthread_getattr_np failed".into());
        }
        libc::pthread_attr_getstack(&attr, &mut base, &mut size);
        libc::pthread_attr_destroy(&mut attr);
    }
    let base_addr = base as usize;
    STACK_LO.store(base_addr, Ordering::Relaxed);
    STACK_HI.store(base_addr + size, Ordering::Relaxed);

    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction = on_sample as *const () as usize;
    act.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
    unsafe { libc::sigemptyset(&mut act.sa_mask) };
    if unsafe { libc::sigaction(signal(), &act, std::ptr::null_mut()) } != 0 {
        return Err("sigaction failed".into());
    }

    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::c_int;
    let mut ev: libc::sigevent = unsafe { std::mem::zeroed() };
    ev.sigev_signo = signal();
    ev.sigev_notify = libc::SIGEV_THREAD_ID;
    ev.sigev_notify_thread_id = tid;
    let cpu_mode = filter == "cpu" || filter.starts_with("cpu ");
    let filter = if let Some(rest) = filter.strip_prefix("cpu ") {
        rest.trim().to_string()
    } else if filter == "cpu" {
        String::new()
    } else {
        filter
    };
    let clock = if cpu_mode { libc::CLOCK_THREAD_CPUTIME_ID } else { libc::CLOCK_MONOTONIC };
    let period_ns = if cpu_mode { PERIOD_NS / 2 } else { PERIOD_NS };
    let mut timer: libc::timer_t = std::ptr::null_mut();
    if unsafe { libc::timer_create(clock, &mut ev, &mut timer) } != 0 {
        return Err("timer_create failed".into());
    }

    NEXT.store(0, Ordering::Relaxed);
    let slow_ms = filter.strip_prefix("slow ").and_then(|v| v.trim().parse::<u64>().ok());
    SLOW_NS.store(slow_ms.map_or(0, |ms| ms * 1_000_000), Ordering::Relaxed);
    FRAME_FIRST.store(0, Ordering::Relaxed);
    FRAME_START_NS.store(now_ns(), Ordering::Relaxed);
    SLOW_FRAMES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ON.store(true, Ordering::Release);

    let spec = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: period_ns },
        it_value: libc::timespec { tv_sec: 0, tv_nsec: period_ns },
    };
    unsafe { libc::timer_settime(timer, 0, &spec, std::ptr::null_mut()) };
    *RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Run { timer, started: std::time::Instant::now(), filter });
    atomic_write_logged("livemods", &dir.join(SAMPLER_TXT), "sampling\n");
    Ok(())
}

fn load_map() -> Vec<(u64, u64, String)> {
    let mut v: Vec<(u64, u64, String)> = std::fs::read_to_string(SERVER_SYMBOL_MAP)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            Some((u64::from_str_radix(it.next()?, 16).ok()?, u64::from_str_radix(it.next()?, 16).ok()?, it.next()?.to_string()))
        })
        .collect();
    v.sort_by_key(|e| e.0);
    v
}

fn name(map: &[(u64, u64, String)], addr: u64) -> String {
    if addr < EXE_END as u64 {
        let i = map.partition_point(|e| e.0 <= addr);
        if i > 0 && addr < map[i - 1].0 + map[i - 1].1 {
            return map[i - 1].2.clone();
        }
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
        return format!("{lib}+{:#x}", (addr as usize).saturating_sub(info.dli_fbase as usize));
    }
    format!("{addr:#x}")
}

fn stop(dir: &Path) {
    let Some(run) = RUN.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    ON.store(false, Ordering::Release);
    unsafe { libc::timer_delete(run.timer) };
    let secs = run.started.elapsed().as_secs_f64();
    let n = NEXT.load(Ordering::Relaxed).min(CAP);
    let map = load_map();
    let mut names = std::collections::HashMap::<u64, String>::new();
    let mut stacks: Vec<Vec<String>> = Vec::with_capacity(n);
    for i in 0..n {
        let raw = unsafe { *std::ptr::addr_of!(SAMPLES[i]) };
        let frames: Vec<String> = raw
            .iter()
            .enumerate()
            .take_while(|(_, a)| **a != 0)
            .map(|(k, a)| {
                let at = if k == 0 { *a } else { a - 1 };
                names.entry(at).or_insert_with(|| name(&map, at)).clone()
            })
            .collect();
        let slow = SLOW_NS.load(Ordering::Relaxed) != 0;
        if slow || run.filter.is_empty() || frames.iter().any(|f| f == &run.filter) {
            stacks.push(frames);
        }
    }
    let mut out = report(&stacks, n, secs, &run.filter);
    if SLOW_NS.swap(0, Ordering::Relaxed) != 0 {
        let ms: Vec<String> = SLOW_FRAMES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|ns| format!("{:.0}", *ns as f64 / 1e6))
            .collect();
        out = format!("{} slow frames (ms): {}\n{out}", ms.len(), ms.join(" "));
    }
    atomic_write_logged("livemods", &dir.join(SAMPLER_TXT), &out);
}

pub fn report(stacks: &[Vec<String>], taken: usize, secs: f64, filter: &str) -> String {
    use std::collections::{HashMap, HashSet};
    let kept = stacks.len().max(1) as f64;
    let mut own: HashMap<&str, usize> = HashMap::new();
    let mut incl: HashMap<&str, usize> = HashMap::new();
    let mut folded: HashMap<String, usize> = HashMap::new();
    for s in stacks {
        if let Some(top) = s.first() {
            *own.entry(top).or_default() += 1;
        }
        let mut seen = HashSet::new();
        for f in s {
            if seen.insert(f.as_str()) {
                *incl.entry(f).or_default() += 1;
            }
        }
        *folded.entry(s.iter().rev().cloned().collect::<Vec<_>>().join(";")).or_default() += 1;
    }
    let top = |m: HashMap<&str, usize>, k: usize| {
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v.into_iter()
            .take(k)
            .map(|(f, c)| format!("{:6.1}% {c:6} {f}", 100.0 * c as f64 / kept))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut fv: Vec<_> = folded.into_iter().collect();
    fv.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let heavy = fv.into_iter().take(40).map(|(s, c)| format!("{c} {s}")).collect::<Vec<_>>().join("\n");
    format!(
        "samples {taken} over {secs:.2} s (1 ms wall each); {} kept{}\n\n== self\n{}\n\n== including callees\n{}\n\n== heaviest stacks (root first)\n{heavy}\n",
        stacks.len(),
        if filter.is_empty() { String::new() } else { format!(" under {filter}") },
        top(own, 40),
        top(incl, 80),
    )
}

pub fn end_frame() {
    let slow = SLOW_NS.load(Ordering::Relaxed);
    if slow == 0 || !ON.load(Ordering::Acquire) {
        return;
    }
    let now = now_ns();
    let took = now - FRAME_START_NS.swap(now, Ordering::Relaxed);
    if took > slow {
        SLOW_FRAMES.lock().unwrap_or_else(|e| e.into_inner()).push(took);
        FRAME_FIRST.store(NEXT.load(Ordering::Relaxed).min(CAP), Ordering::Relaxed);
    } else {
        NEXT.store(FRAME_FIRST.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

pub fn tick(dir: &Path, ch: &Changed) {
    if ch.has(SAMPLER_START) {
        let go = dir.join(SAMPLER_START);
        if let Ok(filter) = std::fs::read_to_string(&go) {
            let _ = std::fs::remove_file(&go);
            if RUN.lock().unwrap_or_else(|e| e.into_inner()).is_none()
                && let Err(e) = start(dir, filter.trim().to_string())
            {
                atomic_write_logged("livemods", &dir.join(SAMPLER_TXT), &format!("not started: {e}\n"));
            }
        }
    }
    if ch.has(SAMPLER_STOP) && std::fs::remove_file(dir.join(SAMPLER_STOP)).is_ok() {
        stop(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_counts_self_and_callers_once_per_sample() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let stacks = vec![s(&["Write", "Save", "Save", "Tick"]), s(&["Write", "Save", "Tick"]), s(&["Pack", "Save", "Tick"])];
        let r = report(&stacks, 3, 0.003, "Save");
        assert!(r.contains(" 66.7%      2 Write"), "{r}");
        assert!(r.contains("100.0%      3 Save"), "{r}");
        assert!(r.contains("1 Tick;Save;Pack"), "{r}");
    }
}
