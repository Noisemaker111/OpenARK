//! Background-prepared standby handover: stages fixed-port sockets, gates on inotify, and swaps via dup2.
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY};
use ark_server_abi::offsets::{
    FMEMORY_FREE, LEVEL_ACTORS, SORT_ACTOR_LIST, WORLD_FLAGS, WORLD_PERSISTENT_LEVEL,
};
use ark_server_abi::ue::{FString, TArray, make_fstring};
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

pub const HANDOVER_LIVE: &str = "live";

const FMEMORY_REALLOC_ADDR: usize = 0x1affe70;
const STEAM_B_LOGGED_ON_SLOT: usize = 8;
const STEAM_GET_STEAM_ID_SLOT: usize = 10;

/// Sanity check for a Steam GameServer / AnonGameServer `CSteamID`
/// (universe 1..=4, account type 3 = GameServer or 4 = AnonGameServer, non-zero account id).
pub(crate) fn is_valid_steam_server_id(id: u64) -> bool {
    let universe = (id >> 56) & 0xff;
    let acct_type = (id >> 52) & 0xf;
    let acct_id = id & 0xffff_ffff;
    (1..=4).contains(&universe) && matches!(acct_type, 3 | 4) && acct_id != 0
}

fn query_steam_owning_id() -> Option<u64> {
    type SteamGameServerFn = unsafe extern "C" fn() -> *mut c_void;
    type FlatGetSteamIdFn = unsafe extern "C" fn(*mut c_void) -> u64;
    type BLoggedOnFn = unsafe extern "C" fn(*mut c_void) -> bool;
    type GetSteamIdFn = unsafe extern "C" fn(*mut c_void) -> u64;

    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"SteamGameServer".as_ptr()) };
    if sym.is_null() {
        return None;
    }
    let get_gs: SteamGameServerFn = unsafe { std::mem::transmute(sym) };
    let gs = unsafe { get_gs() };
    if gs.is_null() {
        return None;
    }

    let flat = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"SteamAPI_ISteamGameServer_GetSteamID".as_ptr()) };
    if !flat.is_null() {
        let flat_fn: FlatGetSteamIdFn = unsafe { std::mem::transmute(flat) };
        let id = unsafe { flat_fn(gs) };
        return is_valid_steam_server_id(id).then_some(id);
    }

    let vt = unsafe { *(gs as *const *const usize) };
    if vt.is_null() {
        return None;
    }
    let logged_on_ptr = unsafe { *vt.add(STEAM_B_LOGGED_ON_SLOT) };
    let get_id_ptr = unsafe { *vt.add(STEAM_GET_STEAM_ID_SLOT) };
    if logged_on_ptr == 0 || get_id_ptr == 0 {
        return None;
    }
    let b_logged_on: BLoggedOnFn = unsafe { std::mem::transmute(logged_on_ptr) };
    if !unsafe { b_logged_on(gs) } {
        return None;
    }
    let get_id: GetSteamIdFn = unsafe { std::mem::transmute(get_id_ptr) };
    let id = unsafe { get_id(gs) };
    is_valid_steam_server_id(id).then_some(id)
}

pub(crate) fn format_handover_ready(pid: u32, owning_id: Option<u64>) -> String {
    match owning_id {
        Some(id) => format!("pid={pid}\nowning_id={id}\n"),
        None => format!("pid={pid}\n"),
    }
}

pub(crate) fn format_handover_live(pid: u32, owning_id: Option<u64>, resume_ms: f64) -> String {
    match owning_id {
        Some(id) => format!("pid={pid}\nowning_id={id}\nresume_ms={resume_ms:.1}\n"),
        None => format!("pid={pid}\nresume_ms={resume_ms:.1}\n"),
    }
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
    let ready_owning = query_steam_owning_id();
    let body = format_handover_ready(std::process::id(), ready_owning);
    if let Err(e) = atomic_write(&dir.join(HANDOVER_READY), &body) {
        eprintln!("arkfix: handover could not write ready marker: {e}");
        std::process::exit(1);
    }
    eprintln!(
        "arkfix: handover ready at {} (boot {:.1} s, owning_id={}); waiting for go",
        point.label(),
        since_boot_ms() / 1000.0,
        ready_owning.map(|v| v.to_string()).unwrap_or_else(|| "none".into())
    );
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
    let resume_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let live_owning = query_steam_owning_id().or(ready_owning);
    let live_body = format_handover_live(std::process::id(), live_owning, resume_ms);
    let _ = atomic_write(&dir.join(HANDOVER_LIVE), &live_body);
    eprintln!("arkfix: handover resumed at {} after {resume_ms:.1} ms", point.label());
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

struct RouteInitGuard;

impl RouteInitGuard {
    fn enter() -> Self {
        crate::loadfix::enter_route_actor_init();
        Self
    }
}

impl Drop for RouteInitGuard {
    fn drop(&mut self) {
        crate::loadfix::exit_route_actor_init();
    }
}

/// Runs `route` over ONLY the newly appended delta actor slice `[old_num..new_num]` inside
/// `actors` by temporarily swapping `actors` to a freshly allocated buffer containing
/// `[old_num..new_num]`, then restoring the original backing array and merging back any slot
/// mutations or child actors spawned during `RouteActorInitialize`.
///
/// Never places an interior pointer into `actors.data`, so `Level->Actors.Add()` reallocations
/// inside `BeginPlay` remain safe. Returns `(delta_actors_initialized, extra_spawned)`.
unsafe fn run_delta_slice_route_init<Alloc, Free, Route>(
    actors: *mut TArray<usize>,
    old_num: i32,
    mut alloc: Alloc,
    mut free: Free,
    mut route: Route,
) -> (usize, usize)
where
    Alloc: FnMut(*mut c_void, usize) -> *mut c_void,
    Free: FnMut(*mut c_void),
    Route: FnMut(*mut TArray<usize>),
{
    let orig_data = unsafe { (*actors).data };
    let orig_num = unsafe { (*actors).num };
    let orig_max = unsafe { (*actors).max };
    if old_num <= 0 || orig_num <= old_num || orig_data.is_null() {
        route(actors);
        return (orig_num.max(0) as usize, 0);
    }

    let delta_len = (orig_num - old_num) as usize;
    let temp_cap = delta_len.saturating_add(256).max(64);
    let temp_raw = alloc(std::ptr::null_mut(), temp_cap * std::mem::size_of::<usize>()) as *mut usize;
    if temp_raw.is_null() {
        route(actors);
        return (orig_num as usize, 0);
    }

    unsafe {
        std::ptr::copy_nonoverlapping(orig_data.add(old_num as usize), temp_raw, delta_len);
        (*actors).data = temp_raw;
        (*actors).num = delta_len as i32;
        (*actors).max = temp_cap as i32;
    }

    route(actors);

    let after_data = unsafe { (*actors).data };
    let after_num = unsafe { (*actors).num }.max(0) as usize;

    unsafe {
        (*actors).data = orig_data;
        (*actors).num = orig_num;
        (*actors).max = orig_max;
    }

    let mut extra_spawned = 0usize;
    if !after_data.is_null() {
        let copy_back = after_num.min(delta_len);
        if copy_back > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(after_data, (*actors).data.add(old_num as usize), copy_back);
            }
        }
        if after_num < delta_len {
            unsafe { (*actors).num = old_num + after_num as i32 };
        } else if after_num > delta_len {
            extra_spawned = after_num - delta_len;
            let needed = (orig_num as usize).saturating_add(extra_spawned);
            if needed > unsafe { (*actors).max } as usize {
                let new_cap = needed.saturating_add(64);
                let grown = alloc(
                    unsafe { (*actors).data } as *mut c_void,
                    new_cap * std::mem::size_of::<usize>(),
                ) as *mut usize;
                if !grown.is_null() {
                    unsafe {
                        (*actors).data = grown;
                        (*actors).max = new_cap as i32;
                    }
                } else {
                    extra_spawned = (unsafe { (*actors).max } as usize).saturating_sub(orig_num as usize);
                }
            }
            if extra_spawned > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        after_data.add(delta_len),
                        (*actors).data.add(orig_num as usize),
                        extra_spawned,
                    );
                    (*actors).num = orig_num + extra_spawned as i32;
                }
            }
        }
        if after_data != unsafe { (*actors).data } {
            free(after_data as *mut c_void);
        }
    }

    (delta_len, extra_spawned)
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
    let actors_ptr = if persistent_level != 0 {
        (persistent_level + LEVEL_ACTORS) as *mut TArray<usize>
    } else {
        std::ptr::null_mut()
    };
    let old_actors_num = if !actors_ptr.is_null() {
        unsafe { (*actors_ptr).num }
    } else {
        0
    };

    let flags_ptr = (world + WORLD_FLAGS) as *mut u32;
    let live_flags = unsafe { *flags_ptr };
    let warm_flags = LOAD_WORLD_FLAGS.load(Ordering::Acquire);

    let t0 = Instant::now();
    unsafe { *flags_ptr = warm_flags };
    let (_buf, fs) = make_fstring(&delta);
    let ok = load_fn(world, &fs as *const FString as usize);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let (delta_in, extra_spawned) = if ok && !actors_ptr.is_null() {
        let _guard = RouteInitGuard::enter();
        let realloc_fn: extern "C" fn(*mut c_void, usize, u32) -> *mut c_void =
            unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
        let free_fn: extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(FMEMORY_FREE) };
        unsafe {
            run_delta_slice_route_init(
                actors_ptr,
                old_actors_num,
                |ptr, bytes| realloc_fn(ptr, bytes, 0),
                |ptr| free_fn(ptr),
                |_| route_fn(persistent_level),
            )
        }
    } else {
        (0, 0)
    };
    let init_ms = t1.elapsed().as_secs_f64() * 1000.0;
    unsafe { *flags_ptr = live_flags };

    let t2 = Instant::now();
    if ok && persistent_level != 0 {
        sort_fn(persistent_level);
    }
    let sort_ms = t2.elapsed().as_secs_f64() * 1000.0;

    crate::invalidate_tick_caches();
    eprintln!(
        "arkfix: handover delta applied ({delta}): load={load_ms:.1} ms, init={init_ms:.1} ms (slice={delta_in}, +{extra_spawned} spawned, warm_base={old_actors_num}), sort={sort_ms:.1} ms, ok={ok}"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_steam_gameserver_ids_and_formats_ready_live_markers() {
        // Public universe (1), AnonGameServer (4), non-zero account id
        let anon_gs: u64 = (1u64 << 56) | (4u64 << 52) | 0x0012_3456;
        // Public universe (1), Persistent GameServer (3), non-zero account id
        let pers_gs: u64 = (1u64 << 56) | (3u64 << 52) | 0x00ab_cdef;
        // Individual player account (1) -> must be rejected as server OWNINGID
        let player_id: u64 = (1u64 << 56) | (1u64 << 52) | 0x0012_3456;

        assert!(is_valid_steam_server_id(anon_gs));
        assert!(is_valid_steam_server_id(pers_gs));
        assert!(!is_valid_steam_server_id(player_id));
        assert!(!is_valid_steam_server_id(0));
        assert!(!is_valid_steam_server_id((1u64 << 56) | (4u64 << 52)));

        assert_eq!(
            format_handover_ready(4242, Some(anon_gs)),
            format!("pid=4242\nowning_id={anon_gs}\n")
        );
        assert_eq!(format_handover_ready(4242, None), "pid=4242\n");
        assert_eq!(
            format_handover_live(4242, Some(anon_gs), 342.6),
            format!("pid=4242\nowning_id={anon_gs}\nresume_ms=342.6\n")
        );
    }

    #[test]
    fn delta_slice_route_init_only_visits_new_actors_and_merges_spawned_children() {
        // Use libc::realloc / libc::free to simulate UE4 FMemory::Realloc / FMemory::Free.
        let init_cap = 8usize;
        let orig_buf = unsafe { libc::malloc(init_cap * std::mem::size_of::<usize>()) as *mut usize };
        assert!(!orig_buf.is_null());
        // Warm actors [0..4] = 100..104; delta actors [4..6] = 200, 201.
        let seed = [100usize, 101, 102, 103, 200, 201];
        for (i, &v) in seed.iter().enumerate() {
            unsafe { *orig_buf.add(i) = v };
        }
        let mut arr = TArray { data: orig_buf, num: 6, max: init_cap as i32 };
        let mut visited: Vec<usize> = Vec::new();

        let (delta_in, spawned) = unsafe {
            run_delta_slice_route_init(
                &mut arr as *mut TArray<usize>,
                4,
                |ptr, bytes| unsafe { libc::realloc(ptr, bytes) },
                |ptr| unsafe { libc::free(ptr) },
                |a| unsafe {
                    let slice = std::slice::from_raw_parts_mut((*a).data, (*a).num as usize);
                    visited.extend_from_slice(slice);
                    // Simulate actor 201 destroying itself (null slot) and actor 200 spawning 3 child actors.
                    slice[1] = 0;
                    for child in [300usize, 301, 302] {
                        let idx = (*a).num as usize;
                        *(*a).data.add(idx) = child;
                        (*a).num += 1;
                    }
                },
            )
        };

        assert_eq!(visited, vec![200, 201], "warm actors [0..4] must NOT be re-scanned");
        assert_eq!(delta_in, 2);
        assert_eq!(spawned, 3);
        assert_eq!(arr.num, 9);
        let final_slice = unsafe { std::slice::from_raw_parts(arr.data, arr.num as usize) };
        assert_eq!(final_slice, &[100, 101, 102, 103, 200, 0, 300, 301, 302]);

        assert!(arr.max as usize >= 9);
        unsafe { libc::free(arr.data as *mut c_void) };
    }
}
