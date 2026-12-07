//! Game-thread sampling profiler for the Linux server: where a freeze (a world save, a
//! hitch) spends its time, named from `/srv/ark/ShooterGameServer.map`.
//!
//! perf needs root on the VPS, and the Windows server under Wine (tools/bench/vps.sh)
//! costs gigabytes, so the profiler lives in the server: `touch <map>/sampler.start`
//! (optionally holding a function name; only samples under it are reported), do the thing,
//! `touch <map>/sampler.stop`, read `<map>/sampler.txt`. `slow <ms>` in sampler.start keeps
//! only frames (game-mode tick to game-mode tick) longer than that: each fast frame's
//! samples are dropped when it ends, so a run can last as long as the hitches take to come.
//! A POSIX timer interrupts the game
//! thread every millisecond of wall time (so file writes and waits count too); the handler
//! copies the return addresses by walking the frame-pointer chain (the Linux build keeps
//! `push rbp; mov rbp,rsp`) inside the thread's own stack, with no allocation or locks.
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

const DEPTH: usize = 48;
const CAP: usize = 1 << 15; // 32 s at 1 kHz
const PERIOD_NS: i64 = 1_000_000;
const MAP: &str = "/srv/ark/ShooterGameServer.map";
/// The Linux server is not position independent; its code sits below this.
const EXE_END: u64 = 0x0600_0000;

static mut SAMPLES: [[u64; DEPTH]; CAP] = [[0; DEPTH]; CAP];
static NEXT: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static STACK_LO: AtomicUsize = AtomicUsize::new(0);
static STACK_HI: AtomicUsize = AtomicUsize::new(0);

struct Run {
    timer: usize,
    started: std::time::Instant,
    filter: String,
}
static RUN: Mutex<Option<Run>> = Mutex::new(None);
/// `slow <ms>` mode: the threshold (0 = off), where the current frame's samples start,
/// when it started, and how long each kept frame took.
static SLOW_NS: AtomicU64 = AtomicU64::new(0);
static FRAME_FIRST: AtomicUsize = AtomicUsize::new(0);
static FRAME_START_NS: AtomicU64 = AtomicU64::new(0);
static SLOW_FRAMES: Mutex<Vec<u64>> = Mutex::new(Vec::new());

#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u64; 16],
    flags: i32,
    restorer: usize,
}

#[repr(C)]
struct SigEvent {
    value: usize,
    signo: i32,
    notify: i32,
    tid: i32,
    _pad: [i32; 11],
}

#[repr(C)]
struct ITimerSpec {
    interval: [i64; 2],
    value: [i64; 2],
}

#[repr(C)]
struct DlInfo {
    fname: *const i8,
    fbase: usize,
    sname: *const i8,
    saddr: usize,
}

unsafe extern "C" {
    fn sigaction(sig: i32, act: *const SigAction, old: *mut SigAction) -> i32;
    fn timer_create(clock: i32, ev: *mut SigEvent, timer: *mut usize) -> i32;
    fn timer_settime(timer: usize, flags: i32, new: *const ITimerSpec, old: *mut ITimerSpec) -> i32;
    fn timer_delete(timer: usize) -> i32;
    fn syscall(n: i64, ...) -> i64;
    fn pthread_self() -> usize;
    fn pthread_getattr_np(t: usize, attr: *mut [u64; 8]) -> i32;
    fn pthread_attr_getstack(attr: *const [u64; 8], addr: *mut usize, size: *mut usize) -> i32;
    fn pthread_attr_destroy(attr: *mut [u64; 8]) -> i32;
    fn dladdr(addr: usize, info: *mut DlInfo) -> i32;
    fn __libc_current_sigrtmin() -> i32;
    fn clock_gettime(clock: i32, ts: *mut [i64; 2]) -> i32;
}

fn now_ns() -> u64 {
    let mut ts = [0i64; 2];
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    ts[0] as u64 * 1_000_000_000 + ts[1] as u64
}

const SA_SIGINFO: i32 = 4;
const SA_RESTART: i32 = 0x1000_0000;
const SIGEV_THREAD_ID: i32 = 4;
const CLOCK_MONOTONIC: i32 = 1;
const SYS_GETTID: i64 = 186;
/// `ucontext_t.uc_mcontext.gregs` and the RIP/RBP slots in it (x86-64 glibc).
const GREGS: usize = 40;
const REG_RBP: usize = 10;
const REG_RIP: usize = 16;

fn signal() -> i32 {
    unsafe { __libc_current_sigrtmin() + 9 }
}

extern "C" fn on_sample(_sig: i32, _info: usize, uc: usize) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let i = NEXT.fetch_add(1, Ordering::Relaxed);
    if i >= CAP {
        return;
    }
    let (lo, hi) = (STACK_LO.load(Ordering::Relaxed), STACK_HI.load(Ordering::Relaxed));
    let gregs = (uc + GREGS) as *const u64;
    let out = unsafe { &mut *std::ptr::addr_of_mut!(SAMPLES[i]) };
    out.fill(0);
    out[0] = unsafe { *gregs.add(REG_RIP) };
    let mut fp = unsafe { *gregs.add(REG_RBP) } as usize;
    for slot in out.iter_mut().skip(1) {
        if fp < lo || fp + 16 > hi || fp % 8 != 0 {
            break;
        }
        let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const u64)) };
        *slot = ret;
        if next <= fp {
            break;
        }
        fp = next;
    }
}

fn start(dir: &Path, filter: String) -> Result<(), String> {
    let mut attr = [0u64; 8];
    let (mut base, mut size) = (0usize, 0usize);
    unsafe {
        if pthread_getattr_np(pthread_self(), &mut attr) != 0 {
            return Err("pthread_getattr_np failed".into());
        }
        pthread_attr_getstack(&attr, &mut base, &mut size);
        pthread_attr_destroy(&mut attr);
    }
    STACK_LO.store(base, Ordering::Relaxed);
    STACK_HI.store(base + size, Ordering::Relaxed);
    let act = SigAction { handler: on_sample as *const () as usize, mask: [0; 16], flags: SA_SIGINFO | SA_RESTART, restorer: 0 };
    if unsafe { sigaction(signal(), &act, std::ptr::null_mut()) } != 0 {
        return Err("sigaction failed".into());
    }
    let tid = unsafe { syscall(SYS_GETTID) } as i32;
    let mut ev = SigEvent { value: 0, signo: signal(), notify: SIGEV_THREAD_ID, tid, _pad: [0; 11] };
    let mut timer = 0usize;
    if unsafe { timer_create(CLOCK_MONOTONIC, &mut ev, &mut timer) } != 0 {
        return Err("timer_create failed".into());
    }
    NEXT.store(0, Ordering::Relaxed);
    let slow_ms = filter.strip_prefix("slow ").and_then(|v| v.trim().parse::<u64>().ok());
    SLOW_NS.store(slow_ms.map_or(0, |ms| ms * 1_000_000), Ordering::Relaxed);
    FRAME_FIRST.store(0, Ordering::Relaxed);
    FRAME_START_NS.store(now_ns(), Ordering::Relaxed);
    if let Ok(mut v) = SLOW_FRAMES.lock() {
        v.clear();
    }
    ON.store(true, Ordering::Relaxed);
    let spec = ITimerSpec { interval: [0, PERIOD_NS], value: [0, PERIOD_NS] };
    unsafe { timer_settime(timer, 0, &spec, std::ptr::null_mut()) };
    *RUN.lock().map_err(|_| "lock")? = Some(Run { timer, started: std::time::Instant::now(), filter });
    let _ = std::fs::write(dir.join("sampler.txt"), "sampling\n");
    Ok(())
}

/// Function starts and names from the Linux map, sorted by address.
fn load_map() -> Vec<(u64, u64, String)> {
    let mut v: Vec<(u64, u64, String)> = std::fs::read_to_string(MAP)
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
    if addr < EXE_END {
        let i = map.partition_point(|e| e.0 <= addr);
        if i > 0 && addr < map[i - 1].0 + map[i - 1].1 {
            return map[i - 1].2.clone();
        }
        return format!("exe:{addr:#x}");
    }
    let mut info = DlInfo { fname: std::ptr::null(), fbase: 0, sname: std::ptr::null(), saddr: 0 };
    if unsafe { dladdr(addr as usize, &mut info) } != 0 {
        let lib = unsafe { info.fname.as_ref() }.map(|_| unsafe { std::ffi::CStr::from_ptr(info.fname) }.to_string_lossy().rsplit('/').next().unwrap_or("").to_string()).unwrap_or_default();
        if !info.sname.is_null() {
            return format!("{lib}!{}", unsafe { std::ffi::CStr::from_ptr(info.sname) }.to_string_lossy());
        }
        return format!("{lib}+{:#x}", addr as usize - info.fbase);
    }
    format!("{addr:#x}")
}

fn stop(dir: &Path) {
    let Some(run) = RUN.lock().ok().and_then(|mut g| g.take()) else { return };
    ON.store(false, Ordering::Relaxed);
    unsafe { timer_delete(run.timer) };
    let secs = run.started.elapsed().as_secs_f64();
    let n = NEXT.load(Ordering::Relaxed).min(CAP);
    let map = load_map();
    let mut names = std::collections::HashMap::<u64, String>::new();
    let mut stacks: Vec<Vec<String>> = Vec::with_capacity(n);
    for i in 0..n {
        // A return address points just past its call; step back into the call to name it.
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
        let ms: Vec<String> = SLOW_FRAMES.lock().map(|v| v.iter().map(|ns| format!("{:.0}", *ns as f64 / 1e6)).collect()).unwrap_or_default();
        out = format!("{} slow frames (ms): {}\n{out}", ms.len(), ms.join(" "));
    }
    let _ = std::fs::write(dir.join("sampler.txt"), out);
}

/// Self time, time including callees, and the heaviest whole stacks.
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
        v.into_iter().take(k).map(|(f, c)| format!("{:6.1}% {c:6} {f}", 100.0 * c as f64 / kept)).collect::<Vec<_>>().join("\n")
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

/// Ends a frame in `slow` mode: a fast frame's samples are given back. The timer signal
/// lands on this same thread, so at worst one sample taken in here is lost. Called every
/// game-mode tick; off, it is one load.
pub fn end_frame() {
    let slow = SLOW_NS.load(Ordering::Relaxed);
    if slow == 0 || !ON.load(Ordering::Relaxed) {
        return;
    }
    let now = now_ns();
    let took = now - FRAME_START_NS.swap(now, Ordering::Relaxed);
    if took > slow {
        if let Ok(mut v) = SLOW_FRAMES.lock() {
            v.push(took);
        }
        FRAME_FIRST.store(NEXT.load(Ordering::Relaxed).min(CAP), Ordering::Relaxed);
    } else {
        NEXT.store(FRAME_FIRST.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

/// Each livemods pass: `sampler.start` (its text: a function name to keep only stacks
/// under it) starts a run, `sampler.stop` ends it and writes `sampler.txt`.
pub fn tick(dir: &Path, ch: &crate::watch::Changed) {
    if ch.has("sampler.start") {
        let go = dir.join("sampler.start");
        if let Ok(filter) = std::fs::read_to_string(&go) {
            let _ = std::fs::remove_file(&go);
            if RUN.lock().is_ok_and(|g| g.is_none()) {
                if let Err(e) = start(dir, filter.trim().to_string()) {
                    let _ = std::fs::write(dir.join("sampler.txt"), format!("not started: {e}\n"));
                }
            }
        }
    }
    if ch.has("sampler.stop") && std::fs::remove_file(dir.join("sampler.stop")).is_ok() {
        stop(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_counts_self_and_callers_once_per_sample() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // leaf first; "Save" recurses, which must count once per sample
        let stacks = vec![s(&["Write", "Save", "Save", "Tick"]), s(&["Write", "Save", "Tick"]), s(&["Pack", "Save", "Tick"])];
        let r = report(&stacks, 3, 0.003, "Save");
        assert!(r.contains(" 66.7%      2 Write"), "{r}");
        assert!(r.contains("100.0%      3 Save"), "{r}");
        assert!(r.contains("1 Tick;Save;Pack"), "{r}");
    }
}
