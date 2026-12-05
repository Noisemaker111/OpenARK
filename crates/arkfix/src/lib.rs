//! Fixes for the Linux ARK dedicated server, loaded into every map (the panel's start
//! script puts this library in LD_PRELOAD). Each fix replaces one hot function with a
//! version that does less work and the same thing, found with tools/bench/profile-linux.sh
//! and kept only when tools/bench/bench.sh measures the gain. A fix whose function's
//! first bytes don't match (another server build) is skipped and logged.

mod hook;

use hook::{Prologue, hook};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

/// Every fix checks this and runs the original function when it's off, so the bench can
/// compare stock and fixed on the same running map (tools/bench: `fixes 0|1`).
#[unsafe(no_mangle)]
pub static arkfix_enabled: AtomicBool = AtomicBool::new(true);

struct Fix {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    replacement: usize,
    original: &'static AtomicUsize,
}

// FUnixPlatformMisc::NumberOfCores: every call checks the CPU affinity and then opens,
// reads and closes /sys/devices/system/cpu/cpuN/topology/core_id for each CPU, and the
// engine calls it every tick from the game thread (9.5% of it with 30 players on The
// Island, 12 file opens per call on a 12-core box). The machine's core count doesn't
// change while the server runs: work it out once.
static CORES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CORES: AtomicI32 = AtomicI32::new(0);
extern "C" fn number_of_cores() -> i32 {
    // SAFETY: the original NumberOfCores, which takes nothing and returns an int.
    let original: extern "C" fn() -> i32 = unsafe { std::mem::transmute(CORES_ORIGINAL.load(Ordering::Relaxed)) };
    let n = CORES.load(Ordering::Relaxed);
    if !arkfix_enabled.load(Ordering::Relaxed) {
        return original();
    }
    if n > 0 {
        return n;
    }
    // ARKFIX_CORES sizes the engine's thread pools for a box shared by several maps.
    let n = std::env::var("ARKFIX_CORES").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or_else(|| original());
    CORES.store(n, Ordering::Relaxed);
    n
}

fn fixes() -> [Fix; 1] {
    [Fix {
        name: "NumberOfCores reads the CPU topology once instead of every tick",
        addr: 0x1b7c5a0,
        // push rbp; mov rbp,rsp; push r15
        prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
        replacement: number_of_cores as *const () as usize,
        original: &CORES_ORIGINAL,
    }]
}

fn is_server() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"))
}

extern "C" fn install() {
    if !is_server() {
        return;
    }
    for f in fixes() {
        // SAFETY: each fix's address, first bytes and replacement signature come from the
        // server build they were measured on; `hook` refuses other code.
        match unsafe { hook(f.addr, &f.prologue, f.replacement) } {
            Ok(original) => {
                f.original.store(original, Ordering::Relaxed);
                eprintln!("arkfix: {}", f.name);
            }
            Err(e) => eprintln!("arkfix: skipped \"{}\": {e}", f.name),
        }
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;
