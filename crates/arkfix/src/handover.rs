//! Background-prepared process handover for Linux ARK dedicated servers.
//!
//! When `ARKFIX_HANDOVER_DIR` is set, a standby server runs all slow startup work
//! (PrimalGameData, mods, map & 272 sublevels) while the old server keeps serving
//! players. During warm-up, `bind()` redirects the server's fixed ports (game, raw,
//! query, RCON) to ephemeral `0.0.0.0:0` ports so there is zero port conflict and zero
//! stolen packets. Right before `AShooterGameMode::LoadWorld` reads the `.ark` save,
//! the standby writes `<dir>/ready` and waits for `<dir>/go`. When the panel finishes
//! `SaveWorld` on the old server and stops it, it writes `<dir>/go`; the standby wakes
//! within 5 ms, restores normal priority, atomically swaps every staged socket onto its
//! real port via `dup2`, and loads the fresh save directly from the OS page cache.
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static STANDBY: AtomicBool = AtomicBool::new(false);
static GATE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
static BOOT_START: OnceLock<Instant> = OnceLock::new();

#[derive(Clone)]
struct StagedSocket {
    addr: libc::sockaddr_in,
    addrlen: libc::socklen_t,
    sock_type: libc::c_int,
    protocol: libc::c_int,
    listen_backlog: Option<libc::c_int>,
}

static STAGED: Mutex<Option<HashMap<libc::c_int, StagedSocket>>> = Mutex::new(None);

type BindFn = unsafe extern "C" fn(libc::c_int, *const libc::sockaddr, libc::socklen_t) -> libc::c_int;
type ListenFn = unsafe extern "C" fn(libc::c_int, libc::c_int) -> libc::c_int;
type GetSockNameFn = unsafe extern "C" fn(libc::c_int, *mut libc::sockaddr, *mut libc::socklen_t) -> libc::c_int;
type CloseFn = unsafe extern "C" fn(libc::c_int) -> libc::c_int;

static REAL_BIND: OnceLock<BindFn> = OnceLock::new();
static REAL_LISTEN: OnceLock<ListenFn> = OnceLock::new();
static REAL_GETSOCKNAME: OnceLock<GetSockNameFn> = OnceLock::new();
static REAL_CLOSE: OnceLock<CloseFn> = OnceLock::new();

fn real_bind() -> BindFn {
    *REAL_BIND.get_or_init(|| unsafe { std::mem::transmute(libc::dlsym(libc::RTLD_NEXT, c"bind".as_ptr())) })
}
fn real_listen() -> ListenFn {
    *REAL_LISTEN.get_or_init(|| unsafe { std::mem::transmute(libc::dlsym(libc::RTLD_NEXT, c"listen".as_ptr())) })
}
fn real_getsockname() -> GetSockNameFn {
    *REAL_GETSOCKNAME.get_or_init(|| unsafe { std::mem::transmute(libc::dlsym(libc::RTLD_NEXT, c"getsockname".as_ptr())) })
}
fn real_close() -> CloseFn {
    *REAL_CLOSE.get_or_init(|| unsafe { std::mem::transmute(libc::dlsym(libc::RTLD_NEXT, c"close".as_ptr())) })
}

static GATE_AT_TICK: AtomicBool = AtomicBool::new(false);

pub fn gate_dir() -> Option<&'static PathBuf> {
    GATE_DIR
        .get_or_init(|| {
            if !crate::is_server() {
                return None;
            }
            let p = std::env::var_os("ARKFIX_HANDOVER_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
            if p.is_some() {
                let at_tick = std::env::var("ARKFIX_HANDOVER_AT").is_ok_and(|v| v.eq_ignore_ascii_case("tick"));
                GATE_AT_TICK.store(at_tick, Ordering::Relaxed);
                STANDBY.store(true, Ordering::Release);
            }
            let _ = BOOT_START.set(Instant::now());
            p
        })
        .as_ref()
}

pub fn init() {
    let _ = BOOT_START.set(Instant::now());
    if let Some(dir) = gate_dir() {
        eprintln!("arkfix: handover standby active (gate {})", dir.display());
    }
}

pub fn boot_timing() -> bool {
    gate_dir().is_some() || std::env::var_os("ARKFIX_BOOT_TIMING").is_some_and(|v| !v.is_empty() && v != "0")
}

pub fn since_boot_ms() -> f64 {
    BOOT_START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn is_standby() -> bool {
    // Ensure gate_dir() ran even if bind() happens before constructor finishes.
    if GATE_DIR.get().is_none() {
        let _ = gate_dir();
    }
    STANDBY.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind(fd: libc::c_int, addr: *const libc::sockaddr, addrlen: libc::socklen_t) -> libc::c_int {
    let orig = real_bind();
    if !is_standby() || addr.is_null() || (addrlen as usize) < std::mem::size_of::<libc::sockaddr_in>() {
        return unsafe { orig(fd, addr, addrlen) };
    }
    let family = unsafe { (*addr).sa_family } as libc::c_int;
    if family != libc::AF_INET {
        return unsafe { orig(fd, addr, addrlen) };
    }
    let sin = unsafe { *(addr as *const libc::sockaddr_in) };
    let port = u16::from_be(sin.sin_port);
    if port == 0 {
        return unsafe { orig(fd, addr, addrlen) };
    }
    let mut sock_type: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    if unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, &mut sock_type as *mut _ as *mut c_void, &mut len) } != 0 {
        return unsafe { orig(fd, addr, addrlen) };
    }
    if sock_type != libc::SOCK_DGRAM && sock_type != libc::SOCK_STREAM {
        return unsafe { orig(fd, addr, addrlen) };
    }
    let mut protocol: libc::c_int = 0;
    let mut plen = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let _ = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PROTOCOL, &mut protocol as *mut _ as *mut c_void, &mut plen) };

    let mut ephemeral = sin;
    ephemeral.sin_addr.s_addr = 0; // INADDR_ANY
    ephemeral.sin_port = 0;
    let rc = unsafe { orig(fd, &ephemeral as *const libc::sockaddr_in as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t) };
    if rc == 0 {
        if let Ok(mut g) = STAGED.lock() {
            g.get_or_insert_with(HashMap::new).insert(
                fd,
                StagedSocket { addr: sin, addrlen, sock_type, protocol, listen_backlog: None },
            );
        }
        let kind = if sock_type == libc::SOCK_STREAM { "tcp" } else { "udp" };
        eprintln!("arkfix: handover staged fd={fd} ({kind}:{port}) -> ephemeral");
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn listen(fd: libc::c_int, backlog: libc::c_int) -> libc::c_int {
    let orig = real_listen();
    if is_standby() {
        if let Ok(mut g) = STAGED.lock() {
            if let Some(s) = g.as_mut().and_then(|m| m.get_mut(&fd)) {
                s.listen_backlog = Some(backlog);
            }
        }
    }
    unsafe { orig(fd, backlog) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getsockname(fd: libc::c_int, addr: *mut libc::sockaddr, addrlen: *mut libc::socklen_t) -> libc::c_int {
    let orig = real_getsockname();
    if is_standby() && !addr.is_null() && !addrlen.is_null() {
        if let Ok(g) = STAGED.lock() {
            if let Some(s) = g.as_ref().and_then(|m| m.get(&fd)) {
                let copy = (s.addrlen as usize).min(unsafe { *addrlen } as usize);
                unsafe {
                    std::ptr::copy_nonoverlapping(&s.addr as *const libc::sockaddr_in as *const u8, addr as *mut u8, copy);
                    *addrlen = s.addrlen;
                }
                return 0;
            }
        }
    }
    unsafe { orig(fd, addr, addrlen) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn close(fd: libc::c_int) -> libc::c_int {
    let orig = real_close();
    if STANDBY.load(Ordering::Acquire) {
        if let Ok(mut g) = STAGED.lock() {
            if let Some(m) = g.as_mut() {
                m.remove(&fd);
            }
        }
    }
    unsafe { orig(fd) }
}

/// Atomically swaps every staged socket fd onto its real port via `dup2`.
fn activate_sockets() -> Result<(), String> {
    let t0 = Instant::now();
    STANDBY.store(false, Ordering::Release);
    let staged: Vec<(libc::c_int, StagedSocket)> = STAGED
        .lock()
        .map_err(|_| "staged socket lock poisoned".to_string())?
        .take()
        .map(|m| m.into_iter().collect())
        .unwrap_or_default();
    let orig_bind = real_bind();
    let orig_listen = real_listen();
    let orig_close = real_close();
    for (fd, s) in staged {
        let port = u16::from_be(s.addr.sin_port);
        let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        let get_opt = |opt: libc::c_int| -> Option<libc::c_int> {
            let mut val: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            (unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, opt, &mut val as *mut _ as *mut c_void, &mut len) } == 0).then_some(val)
        };
        let rcvbuf = get_opt(libc::SO_RCVBUF);
        let sndbuf = get_opt(libc::SO_SNDBUF);
        let broadcast = get_opt(libc::SO_BROADCAST);

        let fresh = unsafe { libc::socket(libc::AF_INET, s.sock_type, s.protocol) };
        if fresh < 0 {
            return Err(format!("socket() for port {port} failed: {}", std::io::Error::last_os_error()));
        }
        let one: libc::c_int = 1;
        unsafe {
            libc::setsockopt(fresh, libc::SOL_SOCKET, libc::SO_REUSEADDR, &one as *const _ as *const c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t);
            if let Some(v) = rcvbuf {
                libc::setsockopt(fresh, libc::SOL_SOCKET, libc::SO_RCVBUF, &v as *const _ as *const c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t);
            }
            if let Some(v) = sndbuf {
                libc::setsockopt(fresh, libc::SOL_SOCKET, libc::SO_SNDBUF, &v as *const _ as *const c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t);
            }
            if let Some(v) = broadcast {
                libc::setsockopt(fresh, libc::SOL_SOCKET, libc::SO_BROADCAST, &v as *const _ as *const c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t);
            }
            if fl >= 0 && (fl & libc::O_NONBLOCK) != 0 {
                let cur = libc::fcntl(fresh, libc::F_GETFL);
                if cur >= 0 {
                    libc::fcntl(fresh, libc::F_SETFL, cur | libc::O_NONBLOCK);
                }
            }
        }
        let mut bound = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if unsafe { orig_bind(fresh, &s.addr as *const libc::sockaddr_in as *const libc::sockaddr, s.addrlen) } == 0 {
                bound = true;
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EADDRINUSE) {
                unsafe { orig_close(fresh) };
                return Err(format!("bind(port {port}) failed: {err}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !bound {
            unsafe { orig_close(fresh) };
            return Err(format!("bind(port {port}) stayed EADDRINUSE for 2 s"));
        }
        if let Some(backlog) = s.listen_backlog {
            if unsafe { orig_listen(fresh, backlog) } != 0 {
                let err = std::io::Error::last_os_error();
                unsafe { orig_close(fresh) };
                return Err(format!("listen(port {port}) failed: {err}"));
            }
        }
        if unsafe { libc::dup2(fresh, fd) } < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { orig_close(fresh) };
            return Err(format!("dup2(port {port} -> fd {fd}) failed: {err}"));
        }
        if fd_flags >= 0 && (fd_flags & libc::FD_CLOEXEC) != 0 {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        unsafe { orig_close(fresh) };
        eprintln!("arkfix: handover activated fd={fd} on port {port}");
    }
    eprintln!("arkfix: handover sockets active in {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}

/// Blocks at the chosen standby gate (`LoadWorld` for zero-loss populated maps, or
/// first `GameMode::Tick` for <1 s empty-map switch-over), writes `<dir>/ready`, waits
/// for `<dir>/go`, restores normal priority, and swaps all staged sockets via `dup2`.
fn wait_at_gate(where_at: &str) {
    let Some(dir) = gate_dir() else { return };
    if !STANDBY.load(Ordering::Acquire) {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    let ready = dir.join("ready");
    let ready_tmp = dir.join("ready.tmp");
    let go = dir.join("go");
    let abort = dir.join("abort");
    let body = format!("{}\n", std::process::id());
    if std::fs::write(&ready_tmp, &body).is_ok() {
        let _ = std::fs::rename(&ready_tmp, &ready);
    }
    eprintln!("arkfix: handover ready at {where_at} (boot {:.1} s); waiting for go", since_boot_ms() / 1000.0);
    while !go.exists() {
        if abort.exists() {
            eprintln!("arkfix: handover aborted while waiting");
            std::process::exit(0);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let t0 = Instant::now();
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 0) };
    if let Err(e) = activate_sockets() {
        eprintln!("arkfix: handover socket activation failed: {e}");
        let _ = std::fs::write(dir.join("error"), format!("{e}\n"));
        std::process::exit(1);
    }
    eprintln!("arkfix: handover resumed at {where_at} after {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
}

pub fn wait_at_load_world() {
    if !GATE_AT_TICK.load(Ordering::Relaxed) {
        wait_at_gate("LoadWorld");
    }
}

pub fn wait_at_first_tick() {
    if GATE_AT_TICK.load(Ordering::Relaxed) {
        wait_at_gate("first Tick");
    }
}
