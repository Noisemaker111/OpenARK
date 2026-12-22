//! Sampling profiler for threads of this process: about once a millisecond each thread
//! is suspended, its stack walked with the exe's own unwind tables, and every function
//! of the given module on the stack counted. Names come later, from the PDB.
//!
//! Nothing allocates while a thread is suspended (it may hold the heap lock). A walk
//! that stalls anyway is ended by a watchdog that resumes the thread.
//!
//! Kept free of the rest of the crate so the offline check can run it on its own thread.
use std::collections::HashMap;
use std::mem::zeroed;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThreadId, INFINITE, OpenThread, ResumeThread, SetWaitableTimer, Sleep,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME, TIMER_ALL_ACCESS, WaitForSingleObject,
};

const MAX_FRAMES: usize = 96;

/// Per thread: samples taken, and per function (start RVA in the module) how many
/// samples had it anywhere on the stack (inclusive) or as the innermost module frame
/// (exclusive; calls into the OS or driver count for the module function that made them),
/// and per (caller, callee) pair how many samples had the callee directly under the caller.
#[derive(Clone, Default)]
pub struct Counts {
    pub samples: u64,
    pub inclusive: HashMap<u32, u64>,
    pub exclusive: HashMap<u32, u64>,
    pub calls: HashMap<(u32, u32), u64>,
}

impl Counts {
    /// What was added between `earlier` and `self` (nothing, when `earlier` came from a sampler since replaced).
    pub fn since(&self, earlier: &Counts) -> Counts {
        fn diff<K: Copy + Eq + std::hash::Hash>(now: &HashMap<K, u64>, then: &HashMap<K, u64>) -> HashMap<K, u64> {
            now.iter()
                .map(|(k, v)| (*k, v.saturating_sub(then.get(k).copied().unwrap_or(0))))
                .filter(|(_, v)| *v > 0)
                .collect()
        }
        Counts {
            samples: self.samples.saturating_sub(earlier.samples),
            inclusive: diff(&self.inclusive, &earlier.inclusive),
            exclusive: diff(&self.exclusive, &earlier.exclusive),
            calls: diff(&self.calls, &earlier.calls),
        }
    }

    pub fn add_assign(&mut self, other: &Counts) {
        self.samples += other.samples;
        for (&k, &v) in &other.inclusive {
            *self.inclusive.entry(k).or_insert(0) += v;
        }
        for (&k, &v) in &other.exclusive {
            *self.exclusive.entry(k).or_insert(0) += v;
        }
        for (&k, &v) in &other.calls {
            *self.calls.entry(k).or_insert(0) += v;
        }
    }
}

/// A load can start before the worker reaches its wait, so remember the level.
#[derive(Default)]
pub struct SampleGate {
    open: Mutex<bool>,
    changed: Condvar,
    #[cfg(test)]
    events: Option<std::sync::mpsc::Sender<tests::Event>>,
}

impl SampleGate {
    pub fn set(&self, open: bool) {
        let mut state = self.open.lock().unwrap();
        let was_open = std::mem::replace(&mut *state, open);
        if open && !was_open {
            self.changed.notify_all();
        }
    }

    fn wait_until_open(&self, stop: &AtomicBool) -> bool {
        let open = self.open.lock().unwrap();
        #[cfg(test)]
        if !*open && !stop.load(Acquire) {
            if let Some(tx) = &self.events {
                let _ = tx.send(tests::Event::Waiting);
            }
        }
        let _guard = self.changed.wait_while(open, |open| !*open && !stop.load(Acquire)).unwrap();
        !stop.load(Acquire)
    }

    fn can_sample(&self, stop: &AtomicBool) -> bool {
        #[cfg(test)]
        if let Some(tx) = &self.events {
            let _ = tx.send(tests::Event::Timer);
        }
        *self.open.lock().unwrap() && !stop.load(Acquire)
    }
}

pub struct Sampler {
    counts: Arc<Mutex<Vec<Counts>>>,
    stop: Arc<AtomicBool>,
    gate: Option<Arc<SampleGate>>,
    /// Total time the sampled threads spent suspended: the profiler's whole cost to them.
    suspended_ns: Arc<AtomicU64>,
}

#[repr(C, align(16))]
struct Context(CONTEXT);

struct Target {
    handle: HANDLE,
    stack_bottom: u64,
    stack_top: u64,
}
// A thread handle is a kernel handle, usable from any thread.
unsafe impl Send for Target {}

/// One walk: the module functions on the stack, innermost first.
fn walk(t: &Target, base: u64, end: u64, out: &mut [u32; MAX_FRAMES]) -> Option<usize> {
    let mut ctx: Context = unsafe { zeroed() };
    ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
    if unsafe { GetThreadContext(t.handle, &mut ctx.0) } == 0 {
        return None;
    }
    let c = &mut ctx.0;
    let mut n = 0;
    for _ in 0..256 {
        let pc = c.Rip;
        if pc == 0
            || c.Rsp < t.stack_bottom
            || c.Rsp + 8 > t.stack_top
            || (c.Rsp & 7) != 0
            || n == MAX_FRAMES
        {
            break;
        }
        let mut image = 0u64;
        let f = unsafe { RtlLookupFunctionEntry(pc, &mut image, std::ptr::null_mut()) };
        let in_module = (base..end).contains(&pc);
        if in_module {
            let start = if f.is_null() { (pc - base) as u32 } else { unsafe { (*f).BeginAddress } };
            out[n] = start;
            n += 1;
        }
        let rsp = c.Rsp;
        if f.is_null() {
            // Only treat a missing .pdata entry as a leaf frame when PC is inside the target
            // module; unregistered RWX detour trampolines or driver thunks push/sub RSP without
            // unwind tables, so dereferencing *(c.Rsp) there would pull garbage RIP/RSP.
            if !in_module {
                break;
            }
            c.Rip = unsafe { *(c.Rsp as *const u64) };
            c.Rsp += 8;
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, pc, f, c, &mut data, &mut frame, std::ptr::null_mut()) };
        }
        if c.Rsp <= rsp || c.Rsp < t.stack_bottom || c.Rsp > t.stack_top {
            break;
        }
    }
    Some(n)
}

/// The `(stack_bottom, stack_top)` bounds of the thread's stack from `VirtualQuery`. The
/// calling thread can't suspend itself to read its context (it never wakes up), so for
/// it any local's address stands in for the stack pointer.
fn stack_bounds(handle: HANDLE, id: u32) -> Option<(u64, u64)> {
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
    if id == unsafe { GetCurrentThreadId() } {
        let here = 0u8;
        if unsafe { VirtualQuery(&here as *const u8 as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return None;
        }
        let bottom = m.AllocationBase as u64;
        let top = m.BaseAddress as u64 + m.RegionSize as u64;
        return (bottom != 0 && top > bottom).then_some((bottom, top));
    }
    let mut ctx: Context = unsafe { zeroed() };
    ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
    unsafe { SuspendThread(handle) };
    let ok = unsafe { GetThreadContext(handle, &mut ctx.0) } != 0;
    unsafe { ResumeThread(handle) };
    if !ok {
        return None;
    }
    if unsafe { VirtualQuery(ctx.0.Rsp as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return None;
    }
    let bottom = m.AllocationBase as u64;
    let top = m.BaseAddress as u64 + m.RegionSize as u64;
    (bottom != 0 && top > bottom).then_some((bottom, top))
}

impl Sampler {
    /// Samples the given threads (by id) every `period_ms`, counting functions of the
    /// module at `base..end`.
    pub fn start(thread_ids: &[u32], base: u64, end: u64, period_ms: u32) -> Option<Sampler> {
        Self::start_gated(thread_ids, base, end, period_ms, None)
    }

    /// Like [`Sampler::start`], but while `gate` is closed the sampler thread
    /// parks without arming its timer. That makes the sampler cheap enough to
    /// leave running for the whole session and switch on for a synchronous load, where
    /// the game-thread tick that would otherwise start it never returns until the load
    /// is over.
    pub fn start_gated(thread_ids: &[u32], base: u64, end: u64, period_ms: u32, gate: Option<Arc<SampleGate>>) -> Option<Sampler> {
        let mut targets = vec![];
        for &id in thread_ids {
            let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
            if h.is_null() {
                return None;
            }
            let (stack_bottom, stack_top) = stack_bounds(h, id)?;
            targets.push(Target { handle: h, stack_bottom, stack_top });
        }
        let counts = Arc::new(Mutex::new(vec![Counts::default(); targets.len()]));
        let stop = Arc::new(AtomicBool::new(false));
        // Watchdog: when a walk has held a thread suspended for 100 ms, resume it.
        let walking = Arc::new(AtomicU64::new(0));
        let suspended = Arc::new(AtomicU64::new(0));
        let epoch = Instant::now();
        let now_ms = move || epoch.elapsed().as_millis() as u64 + 1;
        let handles: Vec<usize> = targets.iter().map(|t| t.handle as usize).collect();
        {
            let (walking, suspended, stop) = (walking.clone(), suspended.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Acquire) {
                    unsafe { Sleep(20) };
                    let since = walking.load(Acquire);
                    if since != 0 && now_ms().saturating_sub(since) > 100 {
                        let idx = suspended.load(Acquire) as usize;
                        if let Some(&h) = handles.get(idx) {
                            unsafe { ResumeThread(h as HANDLE) };
                        }
                    }
                }
            });
        }
        let (c, s) = (counts.clone(), stop.clone());
        let worker_gate = gate.clone();
        let suspended_ns = Arc::new(AtomicU64::new(0));
        let held = suspended_ns.clone();
        std::thread::spawn(move || {
            let mut frames = [0u32; MAX_FRAMES];
            // A high-resolution timer keeps the period whatever the system timer
            // resolution is (Sleep(1) is 15.6 ms unless someone raised it).
            let timer = unsafe {
                CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)
            };
            let due = -(period_ms as i64) * 10_000;
            while !s.load(Relaxed) {
                if worker_gate.as_ref().is_some_and(|g| !g.wait_until_open(&s)) {
                    break;
                }
                if timer.is_null() {
                    unsafe { Sleep(period_ms) };
                } else {
                    unsafe {
                        SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0);
                        WaitForSingleObject(timer, INFINITE);
                    }
                }
                // A load may have finished while the one-shot timer was armed.
                if worker_gate.as_ref().is_some_and(|g| !g.can_sample(&s)) {
                    continue;
                }
                for (i, t) in targets.iter().enumerate() {
                    suspended.store(i as u64, Release);
                    walking.store(now_ms(), Release);
                    let t0 = Instant::now();
                    if unsafe { SuspendThread(t.handle) } == u32::MAX {
                        walking.store(0, Release);
                        continue;
                    }
                    let n = walk(t, base, end, &mut frames);
                    unsafe { ResumeThread(t.handle) };
                    held.fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
                    walking.store(0, Release);
                    let Some(n) = n else { continue };
                    let mut all = c.lock().unwrap();
                    let counts = &mut all[i];
                    counts.samples += 1;
                    if n > 0 {
                        *counts.exclusive.entry(frames[0]).or_default() += 1;
                    }
                    // A recursive pair counts once per sample, like `inclusive`.
                    for k in 1..n {
                        let pair = (frames[k], frames[k - 1]);
                        if !(1..k).any(|j| (frames[j], frames[j - 1]) == pair) {
                            *counts.calls.entry(pair).or_default() += 1;
                        }
                    }
                    let stack = &mut frames[..n];
                    stack.sort_unstable();
                    let mut last = None;
                    for &f in stack.iter() {
                        if last != Some(f) {
                            *counts.inclusive.entry(f).or_default() += 1;
                        }
                        last = Some(f);
                    }
                }
            }
            for t in &targets {
                unsafe { CloseHandle(t.handle) };
            }
            if !timer.is_null() {
                unsafe { CloseHandle(timer) };
            }
        });
        Some(Sampler { counts, stop, gate, suspended_ns })
    }

    pub fn suspended_ns(&self) -> u64 {
        self.suspended_ns.load(Relaxed)
    }

    pub fn counts(&self) -> Vec<Counts> {
        self.counts.lock().unwrap().clone()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        // Serialize stop with the check before waiting. The gate may be reused by
        // a new sampler, so wake the old worker without opening it.
        let _guard = self.gate.as_ref().map(|g| g.open.lock().unwrap());
        self.stop.store(true, Release);
        if let Some(gate) = &self.gate {
            gate.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    #[derive(Debug, PartialEq)]
    pub(super) enum Event {
        Waiting,
        Timer,
    }

    #[test]
    fn idle_sampler_parks_rearms_and_stops() {
        let (tx, rx) = channel();
        let gate = Arc::new(SampleGate { events: Some(tx), ..Default::default() });
        let tid = unsafe { GetCurrentThreadId() };
        let sampler = Sampler::start_gated(&[tid], 0, 0, 2, Some(gate.clone())).unwrap();
        let deadline = Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(deadline), Ok(Event::Waiting));
        for _ in 0..2 {
            let before = sampler.counts()[0].samples;
            gate.set(true);
            // The second timer return proves the first walk has finished.
            assert_eq!(rx.recv_timeout(deadline), Ok(Event::Timer));
            assert_eq!(rx.recv_timeout(deadline), Ok(Event::Timer));
            assert!(sampler.counts()[0].samples > before);
            gate.set(false);
            // Drain ticks already in flight, then require an untimed wait again.
            let end = Instant::now() + deadline;
            while rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap() == Event::Timer {
                assert!(Instant::now() < end, "sampler kept arming its timer while closed");
            }
        }
        // Only the worker retains a sender after drop. It must exit while closed.
        drop(gate);
        drop(sampler);
        assert_eq!(rx.recv_timeout(deadline), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn gate_remembers_open_before_worker_waits() {
        let gate = SampleGate::default();
        gate.set(true);
        assert!(gate.wait_until_open(&AtomicBool::new(false)));
    }
}
