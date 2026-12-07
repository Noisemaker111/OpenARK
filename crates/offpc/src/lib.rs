#![cfg(target_os = "linux")]
//! Loaded (LD_PRELOAD) only into testmaps made with `ark testmap up --offpc-client`, never
//! into a live map, and independent of the arkfix build a testmap runs, so a staging copy
//! keeps the off-PC client through every arkfix being staged.
//!
//! The off-PC test client (tools/bench/winclient.sh) logs in through an emulated Steam,
//! whose auth ticket Steam rejects. `AShooterGameSession::OnCheckAuthTokenComplete` then
//! lists the connection in `FailedAuthTokenClientConnections`, and the next session Tick
//! closes it (the client saw ConnectionLost ~3–8 s after spawning, 2026-12-07). Here the
//! lists are emptied before each Tick, so nobody is dropped for a failed ticket.

use arkhook::{Prologue, hook};
use std::sync::atomic::{AtomicUsize, Ordering};

static SESSION_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
const SESSION_TICK_ADDR: usize = 0xec4960; // AShooterGameSession::Tick (vtable slot 189 on Linux)
const FAILED_AUTH_CONNECTIONS_NUM: usize = 0x4d0; // FailedAuthTokenClientConnections.ArrayNum
const FAILED_AUTH_IDS_NUM: usize = 0x4e0; // FailedAuthTokenClientUniqueIDs.ArrayNum

extern "C" fn session_tick(this: *mut u8, delta: f32) {
    unsafe {
        let n = this.add(FAILED_AUTH_CONNECTIONS_NUM) as *mut i32;
        if *n > 0 {
            eprintln!("offpc: kept {} client(s) whose Steam ticket failed", *n);
        }
        *n = 0;
        *(this.add(FAILED_AUTH_IDS_NUM) as *mut i32) = 0;
        let orig: extern "C" fn(*mut u8, f32) = std::mem::transmute(SESSION_TICK_ORIG.load(Ordering::Relaxed));
        orig(this, delta);
    }
}

extern "C" fn install() {
    let server = std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"));
    // A live map never preloads this; refuse anyway if one ever did.
    if !server || std::env::var("ARKFIX_PROD").is_ok_and(|v| !v.trim().is_empty()) {
        return;
    }
    match unsafe { hook(SESSION_TICK_ADDR, &Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]), session_tick as *const () as usize) } {
        Ok(original) => {
            SESSION_TICK_ORIG.store(original, Ordering::Relaxed);
            eprintln!("offpc: clients with a failed Steam ticket stay connected");
        }
        Err(e) => eprintln!("offpc: skipped the ticket hook: {e}"),
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;
