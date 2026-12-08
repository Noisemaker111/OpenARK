//! Background-prepared standby handover: stages fixed-port sockets, gates on inotify, and swaps via dup2.
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY};
use ark_server_abi::offsets::{SORT_ACTOR_LIST, WORLD_FLAGS, WORLD_PERSISTENT_LEVEL};
use ark_server_abi::ue::{FString, make_fstring};
use ark_server_abi::watch::DirWatch;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatePoint {
    LoadWorld,
    FirstTick,
}

impl GatePoint {
    fn label(self) -> &'static str {
        match self {
            GatePoint::LoadWorld => "LoadWorld",
            GatePoint::FirstTick => "first Tick",
        }
    }
}

static STANDBY: AtomicBool = AtomicBool::new(false);
static GATE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
static BOOT_START: OnceLock<Instant> = OnceLock::new();

/// Lock-free table of fixed-port bound socket fds so `SIGUSR2` closes them in <0.1 ms before `_exit(0)`.
const MAX_BOUND_FDS: usize = 16;
static BOUND_FDS: [AtomicI32; MAX_BOUND_FDS] = [const { AtomicI32::new(-1) }; MAX_BOUND_FDS];

fn track_bound_fd(fd: libc::c_int) {
    if fd < 0 {
        return;
    }
    for slot in &BOUND_FDS {
        if slot.load(Ordering::Relaxed) == fd {
            return;
        }
    }
    for slot in &BOUND_FDS {
        if slot.compare_exchange(-1, fd, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            return;
        }
    }
}

fn untrack_bound_fd(fd: libc::c_int) {
    if fd < 0 {
        return;
    }
    for slot in &BOUND_FDS {
        let _ = slot.compare_exchange(fd, -1, Ordering::AcqRel, Ordering::Relaxed);
    }
}

extern "C" fn on_fast_handover_exit(_: libc::c_int) {
    for slot in &BOUND_FDS {
        let fd = slot.swap(-1, Ordering::AcqRel);
        if fd >= 0 {
            unsafe { libc::syscall(libc::SYS_close, fd) };
        }
    }
    unsafe { libc::_exit(0) };
}

static CAPTURED_WORLD: AtomicUsize = AtomicUsize::new(0);
static LOAD_WORLD_FLAGS: AtomicU32 = AtomicU32::new(0);
static WARM_REDIRECTED: AtomicBool = AtomicBool::new(false);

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
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_fast_handover_exit as *const () as usize;
        sa.sa_flags = 0;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGUSR2, &sa, std::ptr::null_mut());
    }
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

pub(crate) fn is_standby() -> bool {
    if GATE_DIR.get().is_none() {
        let _ = gate_dir();
    }
    STANDBY.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind(fd: libc::c_int, addr: *const libc::sockaddr, addrlen: libc::socklen_t) -> libc::c_int {
    let orig = real_bind();
    if addr.is_null() || (addrlen as usize) < std::mem::size_of::<libc::sockaddr_in>() {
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
    if !is_standby() {
        let rc = unsafe { orig(fd, addr, addrlen) };
        if rc == 0 {
            track_bound_fd(fd);
        }
        return rc;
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
    ephemeral.sin_addr.s_addr = 0;
    ephemeral.sin_port = 0;
    let rc = unsafe {
        orig(
            fd,
            &ephemeral as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        let mut g = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        g.get_or_insert_with(HashMap::new)
            .insert(fd, StagedSocket { addr: sin, addrlen, sock_type, protocol, listen_backlog: None });
        let kind = if sock_type == libc::SOCK_STREAM { "tcp" } else { "udp" };
        eprintln!("arkfix: handover staged fd={fd} ({kind}:{port}) -> ephemeral");
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn listen(fd: libc::c_int, backlog: libc::c_int) -> libc::c_int {
    let orig = real_listen();
    if is_standby() {
        let mut g = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = g.as_mut().and_then(|m| m.get_mut(&fd)) {
            s.listen_backlog = Some(backlog);
        }
    }
    unsafe { orig(fd, backlog) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getsockname(fd: libc::c_int, addr: *mut libc::sockaddr, addrlen: *mut libc::socklen_t) -> libc::c_int {
    let orig = real_getsockname();
    if is_standby() && !addr.is_null() && !addrlen.is_null() {
        let g = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = g.as_ref().and_then(|m| m.get(&fd)) {
            let copy = (s.addrlen as usize).min(unsafe { *addrlen } as usize);
            unsafe {
                std::ptr::copy_nonoverlapping(&s.addr as *const libc::sockaddr_in as *const u8, addr as *mut u8, copy);
                *addrlen = s.addrlen;
            }
            return 0;
        }
    }
    unsafe { orig(fd, addr, addrlen) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn close(fd: libc::c_int) -> libc::c_int {
    let orig = real_close();
    untrack_bound_fd(fd);
    if STANDBY.load(Ordering::Acquire) {
        let mut g = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.as_mut() {
            m.remove(&fd);
        }
    }
    unsafe { orig(fd) }
}

fn activate_sockets() -> Result<(), String> {
    let t0 = Instant::now();
    STANDBY.store(false, Ordering::Release);
    let staged: Vec<(libc::c_int, StagedSocket)> = STAGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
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
            libc::setsockopt(
                fresh,
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                &one as *const _ as *const c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            if let Some(v) = rcvbuf {
                libc::setsockopt(
                    fresh,
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    &v as *const _ as *const c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
            if let Some(v) = sndbuf {
                libc::setsockopt(
                    fresh,
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    &v as *const _ as *const c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
            if let Some(v) = broadcast {
                libc::setsockopt(
                    fresh,
                    libc::SOL_SOCKET,
                    libc::SO_BROADCAST,
                    &v as *const _ as *const c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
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
            std::thread::sleep(Duration::from_millis(1));
        }
        if !bound {
            unsafe { orig_close(fresh) };
            return Err(format!("bind(port {port}) stayed EADDRINUSE for 2 s"));
        }
        if let Some(backlog) = s.listen_backlog
            && unsafe { orig_listen(fresh, backlog) } != 0
        {
            let err = std::io::Error::last_os_error();
            unsafe { orig_close(fresh) };
            return Err(format!("listen(port {port}) failed: {err}"));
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
        track_bound_fd(fd);
        eprintln!("arkfix: handover activated fd={fd} on port {port}");
    }
    eprintln!("arkfix: handover sockets active in {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}

fn wait_at_gate(point: GatePoint) {
    let Some(dir) = gate_dir() else { return };
    if !STANDBY.load(Ordering::Acquire) {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("arkfix: handover could not create gate dir {}: {e}", dir.display());
        std::process::exit(1);
    }
    let body = format!("{}\n", std::process::id());
    if let Err(e) = atomic_write(&dir.join(HANDOVER_READY), &body) {
        eprintln!("arkfix: handover could not write ready marker: {e}");
        std::process::exit(1);
    }
    eprintln!("arkfix: handover ready at {} (boot {:.1} s); waiting for go", point.label(), since_boot_ms() / 1000.0);
    let signal = DirWatch::wait_for_file(dir, &[HANDOVER_GO, HANDOVER_ABORT]);
    if signal == HANDOVER_ABORT {
        eprintln!("arkfix: handover aborted while waiting");
        std::process::exit(0);
    }
    let t0 = Instant::now();
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 0) };
    if let Err(e) = activate_sockets() {
        eprintln!("arkfix: handover socket activation failed: {e}");
        let _ = atomic_write(&dir.join(HANDOVER_ERROR), &format!("{e}\n"));
        std::process::exit(1);
    }
    if point == GatePoint::FirstTick
        && let Err(e) = apply_delta_save()
    {
        eprintln!("arkfix: handover delta load failed: {e}");
        let _ = atomic_write(&dir.join(HANDOVER_ERROR), &format!("{e}\n"));
        std::process::exit(1);
    }
    crate::hotswap::write_boot_receipt_now();
    eprintln!("arkfix: handover resumed at {} after {:.1} ms", point.label(), t0.elapsed().as_secs_f64() * 1000.0);
}

pub fn on_load_from_file(world: usize, map_file: usize, orig: extern "C" fn(usize, usize) -> bool) -> bool {
    if world != 0 {
        CAPTURED_WORLD.store(world, Ordering::Release);
        let flags = unsafe { *((world + WORLD_FLAGS) as *const u32) };
        LOAD_WORLD_FLAGS.store(flags, Ordering::Release);
    }
    if is_standby()
        && !WARM_REDIRECTED.swap(true, Ordering::AcqRel)
        && let Ok(warm) = std::env::var("ARKFIX_HANDOVER_WARM")
        && !warm.is_empty()
        && std::path::Path::new(&warm).exists()
    {
        let t0 = Instant::now();
        let (_buf, fs) = make_fstring(&warm);
        let ok = orig(world, &fs as *const FString as usize);
        eprintln!(
            "arkfix: handover warm LoadFromFile({warm}) -> {ok} ({:.1} ms)",
            t0.elapsed().as_secs_f64() * 1000.0
        );
        return ok;
    }
    orig(world, map_file)
}

fn apply_delta_save() -> Result<(), String> {
    let Ok(delta) = std::env::var("ARKFIX_HANDOVER_DELTA") else { return Ok(()) };
    if delta.is_empty() {
        return Ok(());
    }
    if !std::path::Path::new(&delta).exists() {
        return Err(format!("delta save missing at {delta}"));
    }
    let world = CAPTURED_WORLD.load(Ordering::Acquire);
    if world == 0 {
        return Err("UWorld pointer not captured during warm-up".into());
    }
    let load_orig_addr = crate::load_from_file_orig();
    let route_orig_addr = crate::route_actor_init_orig();
    if load_orig_addr == 0 || route_orig_addr == 0 {
        return Err("LoadFromFile or RouteActorInitialize hook not active".into());
    }
    let load_fn: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(load_orig_addr) };
    let route_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(route_orig_addr) };
    let sort_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(SORT_ACTOR_LIST) };

    let persistent_level = unsafe { *((world + WORLD_PERSISTENT_LEVEL) as *const usize) };
    let flags_ptr = (world + WORLD_FLAGS) as *mut u32;
    let live_flags = unsafe { *flags_ptr };
    let warm_flags = LOAD_WORLD_FLAGS.load(Ordering::Acquire);

    let t0 = Instant::now();
    unsafe { *flags_ptr = warm_flags };
    let (_buf, fs) = make_fstring(&delta);
    let ok = load_fn(world, &fs as *const FString as usize);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    if ok && persistent_level != 0 {
        route_fn(persistent_level);
    }
    let init_ms = t1.elapsed().as_secs_f64() * 1000.0;
    unsafe { *flags_ptr = live_flags };

    let t2 = Instant::now();
    if ok && persistent_level != 0 {
        sort_fn(persistent_level);
    }
    let sort_ms = t2.elapsed().as_secs_f64() * 1000.0;

    crate::invalidate_tick_caches();
    eprintln!(
        "arkfix: handover delta applied ({delta}): load={load_ms:.1} ms, init={init_ms:.1} ms, sort={sort_ms:.1} ms, ok={ok}"
    );
    if !ok {
        return Err(format!("UWorld::LoadFromFile({delta}) returned false"));
    }
    Ok(())
}

pub fn wait_at_load_world() {
    if !GATE_AT_TICK.load(Ordering::Relaxed) {
        wait_at_gate(GatePoint::LoadWorld);
    }
}

pub fn wait_at_first_tick() {
    if GATE_AT_TICK.load(Ordering::Relaxed) {
        wait_at_gate(GatePoint::FirstTick);
    }
}
