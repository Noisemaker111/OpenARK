//! Testmap-only LD_PRELOAD hook keeping off-PC emulated-Steam clients connected past auth-ticket expiry.
#![cfg(target_os = "linux")]
use ark_server_abi::offsets::{
    FAILED_AUTH_CONNECTIONS_NUM, FAILED_AUTH_IDS_NUM, SESSION_TICK_ADDR, SESSION_TICK_PROLOGUE,
};
use arkhook::hook_bytes_into;
use std::sync::atomic::{AtomicUsize, Ordering};

static SESSION_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

extern "C" fn session_tick(this: *mut u8, delta: f32) {
    unsafe {
        let n = this.add(FAILED_AUTH_CONNECTIONS_NUM) as *mut i32;
        if *n > 0 {
            eprintln!("offpc: kept {} client(s) whose Steam ticket failed", *n);
        }
        *n = 0;
        *(this.add(FAILED_AUTH_IDS_NUM) as *mut i32) = 0;
        let orig: extern "C" fn(*mut u8, f32) = std::mem::transmute(SESSION_TICK_ORIG.load(Ordering::Acquire));
        orig(this, delta);
    }
}

extern "C" fn install() {
    let server = std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"));
    if !server || std::env::var("ARKFIX_PROD").is_ok_and(|v| !v.trim().is_empty()) {
        return;
    }
    // Publish SESSION_TICK_ORIG strictly before arming the jump so a concurrent tick never sees 0.
    match unsafe {
        hook_bytes_into(SESSION_TICK_ADDR, SESSION_TICK_PROLOGUE, session_tick as *const () as usize, &SESSION_TICK_ORIG)
    } {
        Ok(_) => eprintln!("offpc: clients with a failed Steam ticket stay connected"),
        Err(e) => eprintln!("offpc: skipped the ticket hook: {e}"),
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;
