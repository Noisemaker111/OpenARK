//! `samplercheck`: runs the in-game sampling profiler on a thread of this process that
//! spends its time in a known function, called from another known function, and checks
//! the profile says so: the inner one tops the exclusive list, the outer one is seen calling it, and both are on the
//! stack in nearly every sample. The worker starts the sampler on itself, as the game
//! thread does in `-arkbench` (a self-suspend there froze the client, 2026-12-06).
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

#[allow(dead_code)]
#[path = "../src/sampler.rs"]
mod sampler;

static STOP: AtomicBool = AtomicBool::new(false);
static TID: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn inner(x: u64) -> u64 {
    let mut a = x;
    for i in 0..10_000_000u64 {
        a = black_box(a.wrapping_mul(6364136223846793005).wrapping_add(i));
    }
    a
}

#[inline(never)]
fn outer() -> u64 {
    let mut a = 1;
    while !STOP.load(Relaxed) {
        a = inner(black_box(a));
    }
    a
}

fn function_start(addr: usize) -> u32 {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let mut image = 0u64;
    let f = unsafe { RtlLookupFunctionEntry(addr as u64, &mut image, std::ptr::null_mut()) };
    assert!(!f.is_null(), "no unwind entry for {addr:#x}");
    unsafe { (*f).BeginAddress }
}

fn main() {
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as u64;
    let size = unsafe {
        let pe = base + *((base + 0x3c) as *const u32) as u64;
        *((pe + 24 + 56) as *const u32) as u64
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        TID.store(me, Relaxed);
        tx.send(sampler::Sampler::start(&[me], base, base + size, 1).expect("start sampler")).unwrap();
        black_box(outer());
    });
    let s = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("Sampler::start on its own thread returned");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let c = s.counts().remove(0);
    drop(s);
    STOP.store(true, Relaxed);
    worker.join().unwrap();

    let (inner_at, outer_at) = (function_start(inner as fn(u64) -> u64 as usize), function_start(outer as fn() -> u64 as usize));
    let top = c.exclusive.iter().max_by_key(|(_, n)| **n).map(|(f, n)| (*f, *n)).unwrap_or_default();
    let share = |n: u64| n as f64 * 100.0 / c.samples.max(1) as f64;
    let on_stack = |f: u32| share(c.inclusive.get(&f).copied().unwrap_or(0));
    println!("{} samples in 1.5 s", c.samples);
    println!("top exclusive: {:#x} ({:.0}%), inner is {inner_at:#x}", top.0, share(top.1));
    println!("on the stack: inner {:.0}%, outer {:.0}%", on_stack(inner_at), on_stack(outer_at));
    let pair = share(c.calls.get(&(outer_at, inner_at)).copied().unwrap_or(0));
    println!("outer calling inner: {pair:.0}%");
    let ok = c.samples > 300 && top.0 == inner_at && on_stack(inner_at) > 90.0 && on_stack(outer_at) > 90.0 && pair > 90.0;
    println!("{}", if ok { "ok" } else { "BAD" });
    std::process::exit(!ok as i32);
}
