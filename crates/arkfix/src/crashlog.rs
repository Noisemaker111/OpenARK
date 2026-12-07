//! Crash-site diagnostics for Linux ARK servers: logs faulting signal, address, RIP,
//! module+offset, and native backtrace to stderr (journalctl) before chaining to the
//! server's own signal handler so crashes never hide behind a bare "Signal 11 caught.".
use std::ffi::{CStr, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

unsafe extern "C" {
    fn backtrace(array: *mut *mut c_void, size: c_int) -> c_int;
    fn backtrace_symbols_fd(array: *const *mut c_void, size: c_int, fd: c_int);
}

static IN_CRASH: AtomicBool = AtomicBool::new(false);
static REAL_SIGACTION: AtomicUsize = AtomicUsize::new(0);

// Saved original handlers registered by ARK for SIGSEGV(11), SIGBUS(7), SIGABRT(6).
static mut PREV_SEGV: libc::sigaction = unsafe { std::mem::zeroed() };
static mut PREV_BUS: libc::sigaction = unsafe { std::mem::zeroed() };
static mut PREV_ABRT: libc::sigaction = unsafe { std::mem::zeroed() };
static HAS_PREV_SEGV: AtomicBool = AtomicBool::new(false);
static HAS_PREV_BUS: AtomicBool = AtomicBool::new(false);
static HAS_PREV_ABRT: AtomicBool = AtomicBool::new(false);

fn write_stderr(s: &[u8]) {
    unsafe {
        let _ = libc::write(2, s.as_ptr() as *const c_void, s.len());
    }
}

fn write_hex(v: usize) {
    let mut buf = [0u8; 18];
    buf[0] = b'0';
    buf[1] = b'x';
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for i in 0..16 {
        buf[2 + i] = HEX[(v >> ((15 - i) * 4)) & 0xf];
    }
    write_stderr(&buf);
}

fn write_u64(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if v == 0 {
        write_stderr(b"0");
        return;
    }
    while v > 0 && i > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    write_stderr(&buf[i..]);
}

extern "C" fn on_crash(sig: c_int, info: *mut libc::siginfo_t, uctx: *mut c_void) {
    if !IN_CRASH.swap(true, Ordering::SeqCst) {
        let addr = if info.is_null() {
            0usize
        } else {
            unsafe { (*info).si_addr() as usize }
        };
        let rip = if uctx.is_null() {
            0usize
        } else {
            unsafe {
                let uc = &*(uctx as *const libc::ucontext_t);
                uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize
            }
        };
        write_stderr(b"arkfix: CRASH sig=");
        write_u64(sig.max(0) as u64);
        write_stderr(b" addr=");
        write_hex(addr);
        write_stderr(b" rip=");
        write_hex(rip);
        if rip != 0 {
            let mut dl: libc::Dl_info = unsafe { std::mem::zeroed() };
            if unsafe { libc::dladdr(rip as *const c_void, &mut dl) } != 0 && !dl.dli_fname.is_null() {
                let fname = unsafe { CStr::from_ptr(dl.dli_fname) }.to_bytes();
                let base = dl.dli_fbase as usize;
                write_stderr(b" (");
                write_stderr(fname);
                write_stderr(b"+");
                write_hex(rip.saturating_sub(base));
                write_stderr(b")");
            }
        }
        write_stderr(b"\n");
        let mut frames: [*mut c_void; 20] = [std::ptr::null_mut(); 20];
        let n = unsafe { backtrace(frames.as_mut_ptr(), frames.len() as c_int) };
        if n > 0 {
            unsafe { backtrace_symbols_fd(frames.as_ptr(), n, 2) };
        }
    }

    // Chain to the server's saved handler if it had one, else re-raise with default action.
    let (has, prev) = match sig {
        libc::SIGSEGV => (HAS_PREV_SEGV.load(Ordering::Acquire), unsafe { PREV_SEGV }),
        libc::SIGBUS => (HAS_PREV_BUS.load(Ordering::Acquire), unsafe { PREV_BUS }),
        libc::SIGABRT => (HAS_PREV_ABRT.load(Ordering::Acquire), unsafe { PREV_ABRT }),
        _ => (false, unsafe { std::mem::zeroed() }),
    };
    if has {
        let sa_fn = prev.sa_sigaction;
        if sa_fn != libc::SIG_DFL && sa_fn != libc::SIG_IGN && sa_fn != (on_crash as *const () as usize) {
            if (prev.sa_flags & libc::SA_SIGINFO) != 0 {
                let f: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = unsafe { std::mem::transmute(sa_fn) };
                f(sig, info, uctx);
                return;
            } else {
                let f: extern "C" fn(c_int) = unsafe { std::mem::transmute(sa_fn) };
                f(sig);
                return;
            }
        }
    }
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

fn real_sigaction() -> Option<unsafe extern "C" fn(c_int, *const libc::sigaction, *mut libc::sigaction) -> c_int> {
    let mut p = REAL_SIGACTION.load(Ordering::Acquire);
    if p == 0 {
        p = unsafe { libc::dlsym(libc::RTLD_NEXT, c"sigaction".as_ptr()) } as usize;
        if p != 0 {
            REAL_SIGACTION.store(p, Ordering::Release);
        }
    }
    if p == 0 {
        None
    } else {
        Some(unsafe { std::mem::transmute(p) })
    }
}

/// Installs our diagnostic crash logger for SIGSEGV, SIGBUS, and SIGABRT.
pub fn install() {
    let Some(real_sa) = real_sigaction() else { return };
    for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT] {
        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = on_crash as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigemptyset(&mut sa.sa_mask);
            if real_sa(sig, &sa, &mut old) == 0 && old.sa_sigaction != (on_crash as *const () as usize) {
                save_prev(sig, old);
            }
        }
    }
}

fn save_prev(sig: c_int, old: libc::sigaction) {
    match sig {
        libc::SIGSEGV => {
            unsafe { PREV_SEGV = old };
            HAS_PREV_SEGV.store(true, Ordering::Release);
        }
        libc::SIGBUS => {
            unsafe { PREV_BUS = old };
            HAS_PREV_BUS.store(true, Ordering::Release);
        }
        libc::SIGABRT => {
            unsafe { PREV_ABRT = old };
            HAS_PREV_ABRT.store(true, Ordering::Release);
        }
        _ => {}
    }
}

/// Interposes `sigaction` so when ShooterGameServer installs its own "Signal 11 caught."
/// handler later during engine init, we record it and keep `on_crash` in front of it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaction(signum: c_int, act: *const libc::sigaction, oldact: *mut libc::sigaction) -> c_int {
    let Some(real_sa) = real_sigaction() else { return -1 };
    if matches!(signum, libc::SIGSEGV | libc::SIGBUS | libc::SIGABRT) && !act.is_null() {
        let incoming = unsafe { *act };
        if incoming.sa_sigaction != (on_crash as *const () as usize) && incoming.sa_sigaction != libc::SIG_DFL && incoming.sa_sigaction != libc::SIG_IGN {
            if !oldact.is_null() {
                let prev = match signum {
                    libc::SIGSEGV if HAS_PREV_SEGV.load(Ordering::Acquire) => unsafe { PREV_SEGV },
                    libc::SIGBUS if HAS_PREV_BUS.load(Ordering::Acquire) => unsafe { PREV_BUS },
                    libc::SIGABRT if HAS_PREV_ABRT.load(Ordering::Acquire) => unsafe { PREV_ABRT },
                    _ => unsafe { std::mem::zeroed() },
                };
                unsafe { *oldact = prev };
            }
            save_prev(signum, incoming);
            let mut wrapped: libc::sigaction = unsafe { std::mem::zeroed() };
            wrapped.sa_sigaction = on_crash as *const () as usize;
            wrapped.sa_flags = libc::SA_SIGINFO | (incoming.sa_flags & libc::SA_ONSTACK);
            unsafe {
                libc::sigemptyset(&mut wrapped.sa_mask);
                return real_sa(signum, &wrapped, std::ptr::null_mut());
            }
        }
    }
    unsafe { real_sa(signum, act, oldact) }
}
