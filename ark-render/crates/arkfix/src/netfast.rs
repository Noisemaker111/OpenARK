//! `ARKFIX_FAST_UDP`: serves ShooterGameServer's own `recvfrom`/`sendto` (FSocketBSD) from `ark-net-fast` batched engines on the same socket.
//!
//! `UIpNetDriver::TickDispatch` calls `FSocketBSD::RecvFrom` (576-byte buffer, flags 0) until it fails
//! or 500 packets per tick, one `recvfrom` syscall per datagram; every `LowLevelSend` inside
//! `UNetDriver::TickFlush` is one `sendto`. With the toggle on, the exe's `recvfrom`/`sendto` GOT slots
//! point here: receives are served from one `recvmmsg`/`io_uring` batch, sends queue and leave in one
//! batched call when `TickFlush` returns. The socket, its options and every byte on the wire are
//! unchanged (the transports adopt the server's fd; nothing is re-bound, GRO is never switched on).
//!
//! Fail-closed: an unknown mode, a GOT slot that holds something unexpected, a socket that is not a
//! non-blocking IPv4 datagram socket, or an engine that will not start all leave the stock path in
//! place. Without the `TickFlush` hook, sends stay unbatched. Hot-swap: `deactivate` restores both GOT
//! slots first, then flushes and drops every engine (ring fds and mappings go; the socket stays).
//!
//! Modes: `1`/`mmsg` (recvmmsg/sendmmsg), `gso` (+ UDP_SEGMENT TX), `uring` (io_uring fixed buffers),
//! `uring-gso`, `baseline` (same syscalls as stock, for A/B). Unset, `0` or `off`: stock path.
//! On a testmap, `state/fast-udp.mode` overrides the environment on activation, including hot-swap.
use ark_net_fast::{ArkNetEngine, PeerAddrV4, TransportConfig, TransportKind};
use std::ffi::{c_int, c_void};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

pub const MAX_BATCH: usize = 64;
pub const MAX_PACKET: usize = 2048;
const SOCKADDR_IN_LEN: libc::socklen_t = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;

/// `ARKFIX_FAST_UDP` value -> transport, `Ok(None)` for off. Unknown values are an error (stay off).
pub fn parse_mode(v: Option<&str>) -> Result<Option<TransportKind>, String> {
    let Some(raw) = v else { return Ok(None) };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" => Ok(None),
        "1" | "on" | "true" | "mmsg" => Ok(Some(TransportKind::BatchedMmsg)),
        "gso" => Ok(Some(TransportKind::BatchedGsoGro)),
        "uring" | "io_uring" => Ok(Some(TransportKind::IoUring)),
        "uring-gso" | "io_uring_gso" => Ok(Some(TransportKind::IoUringGsoGro)),
        "baseline" => Ok(Some(TransportKind::Baseline)),
        other => Err(format!("unknown ARKFIX_FAST_UDP={other:?} (use mmsg, gso, uring, uring-gso, baseline or 0)")),
    }
}

fn configured_mode(env: Option<&str>, testmap_state: Option<&Path>) -> Result<Option<TransportKind>, String> {
    if let Some(state) = testmap_state {
        let path = state.join("fast-udp.mode");
        match std::fs::read_to_string(&path) {
            Ok(mode) => return parse_mode(Some(&mode)),
            Err(err) if err.kind() == ErrorKind::NotFound => (),
            Err(err) => return Err(format!("read {}: {err}", path.display())),
        }
    }
    parse_mode(env)
}

fn set_errno(e: c_int) {
    unsafe { *libc::__errno_location() = e };
}

fn thread_token() -> usize {
    thread_local!(static TOKEN: u8 = const { 0 });
    TOKEN.with(|t| t as *const u8 as usize)
}

/// Socket inode: changes when the fd number is closed and reused, or `dup2`ed over (handover).
fn socket_ino(fd: c_int) -> Option<u64> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &mut st) } == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK).then_some(st.st_ino)
}

fn sockopt_int(fd: c_int, opt: c_int) -> Option<c_int> {
    let mut v: c_int = 0;
    let mut len = std::mem::size_of::<c_int>() as libc::socklen_t;
    (unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, opt, (&mut v as *mut c_int).cast(), &mut len) } == 0).then_some(v)
}

/// Only non-blocking IPv4 datagram sockets: the batch engines never block, so a blocking socket
/// would see EAGAIN where the stock call waits.
pub fn adoptable(fd: c_int) -> bool {
    let nonblock = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    nonblock >= 0
        && nonblock & libc::O_NONBLOCK != 0
        && sockopt_int(fd, libc::SO_TYPE) == Some(libc::SOCK_DGRAM)
        && sockopt_int(fd, libc::SO_DOMAIN) == Some(libc::AF_INET)
}

struct Slot {
    fd: c_int,
    ino: u64,
    /// Thread that created the engine (io_uring rings are single-issuer); other threads pass through.
    owner: usize,
    /// `None`: not adoptable or the engine would not start; this fd stays on the stock path.
    engine: Option<ArkNetEngine>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetStats {
    pub adopted: u64,
    pub rejected: u64,
    pub rx_served: u64,
    pub tx_queued: u64,
    pub passthrough: u64,
    pub flush_errors: u64,
    pub replaced_sockets: u64,
}

/// Per-process fast-UDP state; the GOT hooks drive one global instance, tests drive their own.
pub struct Net {
    kind: TransportKind,
    tx_batching: bool,
    slots: Vec<Slot>,
    pub stats: NetStats,
}

impl Net {
    pub fn new(kind: TransportKind, tx_batching: bool) -> Self {
        Self { kind, tx_batching, slots: Vec::new(), stats: NetStats::default() }
    }

    fn slot(&mut self, fd: c_int) -> Option<&mut ArkNetEngine> {
        let me = thread_token();
        let idx = match self.slots.iter().position(|s| s.fd == fd) {
            Some(i) => i,
            None => {
                let ino = socket_ino(fd)?;
                let engine = if adoptable(fd) {
                    let cfg = TransportConfig { max_batch: MAX_BATCH, max_packet_size: MAX_PACKET, ..Default::default() };
                    match ArkNetEngine::adopt(self.kind, fd, cfg) {
                        Ok(e) => {
                            self.stats.adopted += 1;
                            eprintln!("arkfix: fast UDP adopted fd {fd} ({}, port {})", self.kind, e.local_addr().port);
                            Some(e)
                        }
                        Err(err) => {
                            self.stats.rejected += 1;
                            eprintln!("arkfix: fast UDP left fd {fd} on recvfrom/sendto ({} failed: {err})", self.kind);
                            None
                        }
                    }
                } else {
                    self.stats.rejected += 1;
                    None
                };
                self.slots.push(Slot { fd, ino, owner: me, engine });
                self.slots.len() - 1
            }
        };
        let s = &mut self.slots[idx];
        if s.owner != me {
            return None;
        }
        s.engine.as_mut()
    }

    /// Sends whatever this fd has queued, so a pass-through call cannot overtake it.
    fn flush_fd(&mut self, fd: c_int) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.fd == fd)
            && let Some(e) = s.engine.as_mut()
            && e.tx_queued() > 0
            && e.flush_tx().is_err()
        {
            self.stats.flush_errors += 1;
        }
    }

    /// # Safety
    /// Same contract as `recvfrom(2)`.
    pub unsafe fn recvfrom(&mut self, fd: c_int, buf: *mut c_void, len: usize, flags: c_int, src: *mut libc::sockaddr, addrlen: *mut libc::socklen_t) -> isize {
        if flags & !libc::MSG_DONTWAIT == 0 && (!buf.is_null() || len == 0) {
            let out: &mut [u8] = if len == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), len) } };
            if let Some(e) = self.slot(fd) {
                return match e.rx_pop_one(out) {
                    Ok(Some((peer, n))) => {
                        self.stats.rx_served += 1;
                        unsafe { write_peer(src, addrlen, peer) };
                        n as isize
                    }
                    Ok(None) => {
                        set_errno(libc::EAGAIN);
                        -1
                    }
                    Err(err) => {
                        set_errno(err.raw_os_error().unwrap_or(libc::EIO));
                        -1
                    }
                };
            }
        }
        self.stats.passthrough += 1;
        unsafe { libc::recvfrom(fd, buf, len, flags, src, addrlen) }
    }

    /// # Safety
    /// Same contract as `sendto(2)`.
    pub unsafe fn sendto(&mut self, fd: c_int, buf: *const c_void, len: usize, flags: c_int, dst: *const libc::sockaddr, addrlen: libc::socklen_t) -> isize {
        let peer = unsafe { read_peer(dst, addrlen) };
        if self.tx_batching
            && flags & !(libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) == 0
            && len <= MAX_PACKET
            && (!buf.is_null() || len == 0)
            && let Some(peer) = peer
            && let Some(e) = self.slot(fd)
        {
            let data: &[u8] = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) } };
            return match e.tx_push_one(peer, data) {
                Ok(n) => {
                    self.stats.tx_queued += 1;
                    n as isize
                }
                Err(err) => {
                    set_errno(err.raw_os_error().unwrap_or(libc::EIO));
                    -1
                }
            };
        }
        self.flush_fd(fd);
        self.stats.passthrough += 1;
        unsafe { libc::sendto(fd, buf, len, flags, dst, addrlen) }
    }

    /// End of `UNetDriver::TickFlush`: drop engines whose fd now names another socket, then send
    /// every queued datagram in one batched call per socket.
    pub fn end_of_flush(&mut self) {
        let before = self.slots.len();
        self.slots.retain(|s| socket_ino(s.fd) == Some(s.ino));
        self.stats.replaced_sockets += (before - self.slots.len()) as u64;
        for s in &mut self.slots {
            if let Some(e) = s.engine.as_mut()
                && e.tx_queued() > 0
                && e.flush_tx().is_err()
            {
                self.stats.flush_errors += 1;
            }
        }
    }

    #[cfg(test)]
    fn engine_stats(&self, fd: c_int) -> Option<ark_net_fast::ArkNetStats> {
        self.slots.iter().find(|s| s.fd == fd)?.engine.as_ref().map(|e| e.stats())
    }

    /// Flushes and drops every engine (ring fds, mappings); adopted sockets stay open. Returns the
    /// datagrams that were received from the kernel but never asked for (lost with the engine).
    pub fn teardown(&mut self) -> usize {
        self.end_of_flush();
        for slot in &self.slots {
            if let Some(engine) = &slot.engine {
                let stats = engine.stats();
                eprintln!(
                    "arkfix: fast UDP stats port={} mode={} rx_packets={} rx_syscalls={} rx_prefetch_hits={} tx_packets={} tx_syscalls={} tx_gso_bursts={} tx_flushes={}",
                    engine.local_addr().port, self.kind, stats.rx_packets, stats.rx_syscalls, stats.rx_prefetch_hits,
                    stats.tx_packets, stats.tx_syscalls, stats.tx_gso_bursts, stats.tx_batched_flushes
                );
            }
        }
        let stranded = self.slots.iter().filter_map(|s| s.engine.as_ref()).map(|e| e.rx_queued()).sum();
        self.slots.clear();
        stranded
    }
}

unsafe fn write_peer(src: *mut libc::sockaddr, addrlen: *mut libc::socklen_t, peer: PeerAddrV4) {
    if src.is_null() || addrlen.is_null() {
        return;
    }
    let sin = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: peer.port.to_be(),
        sin_addr: libc::in_addr { s_addr: peer.ip_host_order.to_be() },
        sin_zero: [0; 8],
    };
    let n = (unsafe { *addrlen }).min(SOCKADDR_IN_LEN) as usize;
    unsafe {
        std::ptr::copy_nonoverlapping((&sin as *const libc::sockaddr_in).cast::<u8>(), src.cast::<u8>(), n);
        *addrlen = SOCKADDR_IN_LEN;
    }
}

unsafe fn read_peer(dst: *const libc::sockaddr, addrlen: libc::socklen_t) -> Option<PeerAddrV4> {
    if dst.is_null() || addrlen < SOCKADDR_IN_LEN || unsafe { (*dst).sa_family } != libc::AF_INET as libc::sa_family_t {
        return None;
    }
    let sin = unsafe { std::ptr::read_unaligned(dst.cast::<libc::sockaddr_in>()) };
    Some(PeerAddrV4 { ip_host_order: u32::from_be(sin.sin_addr.s_addr), port: u16::from_be(sin.sin_port), _pad: 0 })
}

// ---------------------------------------------------------------------------
// GOT slots
// ---------------------------------------------------------------------------

/// A GOT slot we may take over holds the exe's own lazy PLT stub (never called yet) or the libc symbol.
pub fn got_value_expected(v: usize, libc_fn: usize, exe_lo: usize, exe_hi: usize) -> bool {
    (libc_fn != 0 && v == libc_fn) || (exe_lo..exe_hi).contains(&v)
}

/// Swaps `hook` into `slot` if it holds an expected value; returns the value it replaced.
///
/// # Safety
/// `slot` must be a writable, 8-byte aligned GOT entry (or any `AtomicUsize` in tests).
pub unsafe fn patch_slot(slot: usize, hook: usize, expected: impl Fn(usize) -> bool) -> Result<usize, String> {
    let a = unsafe { &*(slot as *const AtomicUsize) };
    let cur = a.load(Ordering::Acquire);
    if !expected(cur) {
        return Err(format!("GOT slot {slot:#x} holds {cur:#x}, not the PLT stub or libc"));
    }
    a.compare_exchange(cur, hook, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|now| format!("GOT slot {slot:#x} changed under us ({now:#x})"))
}

/// Puts `saved` back only if `slot` still holds our `hook` (never clobbers a later patch).
///
/// # Safety
/// As [`patch_slot`].
pub unsafe fn unpatch_slot(slot: usize, hook: usize, saved: usize) -> bool {
    let a = unsafe { &*(slot as *const AtomicUsize) };
    a.compare_exchange(hook, saved, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

// ---------------------------------------------------------------------------
// Live install (exe GOT + TickFlush)
// ---------------------------------------------------------------------------

static NET: Mutex<Option<Net>> = Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RECVFROM_SAVED: AtomicUsize = AtomicUsize::new(0);
static SENDTO_SAVED: AtomicUsize = AtomicUsize::new(0);
pub(crate) static TICK_FLUSH_ORIG: AtomicUsize = AtomicUsize::new(0);
static TICK_FLUSH_CALLS: AtomicU64 = AtomicU64::new(0);

fn with_net<R>(f: impl FnOnce(&mut Net) -> R) -> Option<R> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let mut g = NET.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().map(f)
}

unsafe extern "C" fn hook_recvfrom(fd: c_int, buf: *mut c_void, len: usize, flags: c_int, src: *mut libc::sockaddr, addrlen: *mut libc::socklen_t) -> isize {
    with_net(|n| unsafe { n.recvfrom(fd, buf, len, flags, src, addrlen) }).unwrap_or_else(|| unsafe { libc::recvfrom(fd, buf, len, flags, src, addrlen) })
}

unsafe extern "C" fn hook_sendto(fd: c_int, buf: *const c_void, len: usize, flags: c_int, dst: *const libc::sockaddr, addrlen: libc::socklen_t) -> isize {
    with_net(|n| unsafe { n.sendto(fd, buf, len, flags, dst, addrlen) }).unwrap_or_else(|| unsafe { libc::sendto(fd, buf, len, flags, dst, addrlen) })
}

extern "C" fn tick_flush(driver: usize, delta_s: f32) {
    let orig: extern "C" fn(usize, f32) = unsafe { std::mem::transmute(TICK_FLUSH_ORIG.load(Ordering::Acquire)) };
    orig(driver, delta_s);
    TICK_FLUSH_CALLS.fetch_add(1, Ordering::Relaxed);
    with_net(|n| n.end_of_flush());
}

fn libc_sym(name: &std::ffi::CStr) -> usize {
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as usize }
}

/// Reads the UDP mode and takes over the exe's `recvfrom` (and, with the `TickFlush` hook,
/// `sendto`) GOT slots. Returns the number of hooks installed (0 when off or anything failed).
pub fn install() -> u32 {
    use ark_server_abi::offsets::{EXE_END, NET_DRIVER_TICK_FLUSH, NET_DRIVER_TICK_FLUSH_PROLOGUE, RECVFROM_GOT, SENDTO_GOT};
    let testmap_state = std::env::var_os("ARKFIX_TESTMAP")
        .filter(|name| !name.is_empty() && std::env::var_os("ARKFIX_PROD").is_none())
        .and_then(|_| ark_contracts::paths::resolve_state_dir());
    let mode = std::env::var("ARKFIX_FAST_UDP").ok();
    let kind = match configured_mode(mode.as_deref(), testmap_state.as_deref()) {
        Ok(Some(k)) => k,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("arkfix: fast UDP off: {e}");
            return 0;
        }
    };
    let tx = unsafe {
        crate::hotswap::attach_hook(
            NET_DRIVER_TICK_FLUSH,
            &crate::hook::Prologue(NET_DRIVER_TICK_FLUSH_PROLOGUE),
            tick_flush as *const () as usize,
            &TICK_FLUSH_ORIG,
        )
    };
    if let Err(e) = &tx {
        eprintln!("arkfix: fast UDP sends stay unbatched (TickFlush hook: {e})");
    }
    *NET.lock().unwrap_or_else(|e| e.into_inner()) = Some(Net::new(kind, tx.is_ok()));
    ACTIVE.store(true, Ordering::Release);
    let mut hooks = u32::from(tx.is_ok());
    let rx_fn = libc_sym(c"recvfrom");
    match unsafe { patch_slot(RECVFROM_GOT, hook_recvfrom as *const () as usize, |v| got_value_expected(v, rx_fn, 0x40_0000, EXE_END)) } {
        Ok(saved) => {
            RECVFROM_SAVED.store(saved, Ordering::Release);
            hooks += 1;
        }
        Err(e) => {
            eprintln!("arkfix: fast UDP off: {e}");
            deactivate();
            return 0;
        }
    }
    if tx.is_ok() {
        let tx_fn = libc_sym(c"sendto");
        match unsafe { patch_slot(SENDTO_GOT, hook_sendto as *const () as usize, |v| got_value_expected(v, tx_fn, 0x40_0000, EXE_END)) } {
            Ok(saved) => {
                SENDTO_SAVED.store(saved, Ordering::Release);
                hooks += 1;
            }
            Err(e) => {
                // Queued sends would never be produced; batching just stays off for TX.
                eprintln!("arkfix: fast UDP sends stay unbatched: {e}");
                if let Some(n) = NET.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    n.tx_batching = false;
                }
            }
        }
    }
    eprintln!("arkfix: fast UDP on ({kind}): recvfrom batched{}", if SENDTO_SAVED.load(Ordering::Relaxed) != 0 { ", sendto batched until TickFlush returns" } else { "" });
    hooks
}

/// Hot-swap / shutdown: give the GOT back first so no call can reach this generation, then flush and
/// drop every engine. The `TickFlush` hook is detached by the host right after.
pub fn deactivate() {
    use ark_server_abi::offsets::{RECVFROM_GOT, SENDTO_GOT};
    let rx_saved = RECVFROM_SAVED.swap(0, Ordering::AcqRel);
    let rx_restored = (rx_saved != 0).then(|| unsafe { unpatch_slot(RECVFROM_GOT, hook_recvfrom as *const () as usize, rx_saved) });
    let tx_saved = SENDTO_SAVED.swap(0, Ordering::AcqRel);
    let tx_restored = (tx_saved != 0).then(|| unsafe { unpatch_slot(SENDTO_GOT, hook_sendto as *const () as usize, tx_saved) });
    ACTIVE.store(false, Ordering::Release);
    if let Some(mut n) = NET.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let stranded = n.teardown();
        eprintln!(
            "arkfix: fast UDP off: {} sockets released, {} datagrams served, {} sends batched, {} stranded in the RX batch, flush_errors={}, passthrough={}, GOT restored recvfrom={rx_restored:?} sendto={tx_restored:?}",
            n.stats.adopted, n.stats.rx_served, n.stats.tx_queued, stranded, n.stats.flush_errors, n.stats.passthrough
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;

    /// io_uring rings and fd counts are process-wide; tests that count them run one at a time.
    static NET_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn mode_parsing_is_fail_closed() {
        assert_eq!(parse_mode(None), Ok(None));
        for off in ["", "0", "off", "FALSE", " 0 "] {
            assert_eq!(parse_mode(Some(off)), Ok(None), "{off:?}");
        }
        assert_eq!(parse_mode(Some("1")), Ok(Some(TransportKind::BatchedMmsg)));
        assert_eq!(parse_mode(Some("mmsg")), Ok(Some(TransportKind::BatchedMmsg)));
        assert_eq!(parse_mode(Some("gso")), Ok(Some(TransportKind::BatchedGsoGro)));
        assert_eq!(parse_mode(Some("URING")), Ok(Some(TransportKind::IoUring)));
        assert_eq!(parse_mode(Some("uring-gso")), Ok(Some(TransportKind::IoUringGsoGro)));
        assert_eq!(parse_mode(Some("baseline")), Ok(Some(TransportKind::Baseline)));
        assert!(parse_mode(Some("sqpoll")).is_err());
        assert!(parse_mode(Some("yes please")).is_err());
    }

    #[test]
    fn testmap_mode_is_reread_on_activation() {
        let dir = std::env::temp_dir().join(format!("arkfix-fast-udp-mode-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let env = Some("mmsg");
        let path = dir.join("fast-udp.mode");
        assert_eq!(configured_mode(env, Some(&dir)), Ok(Some(TransportKind::BatchedMmsg)));
        std::fs::write(&path, "uring-gso\n").unwrap();
        assert_eq!(configured_mode(env, Some(&dir)), Ok(Some(TransportKind::IoUringGsoGro)));
        assert_eq!(configured_mode(env, None), Ok(Some(TransportKind::BatchedMmsg)));
        std::fs::write(&path, "off\n").unwrap();
        assert_eq!(configured_mode(env, Some(&dir)), Ok(None));
        std::fs::write(&path, "typo\n").unwrap();
        assert!(configured_mode(env, Some(&dir)).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn got_patch_only_takes_expected_slots_and_restores_exactly() {
        let slot = AtomicUsize::new(0x64_7000); // lazy PLT stub inside the exe
        let addr = &slot as *const AtomicUsize as usize;
        let expect = |v: usize| got_value_expected(v, 0x7f00_1234, 0x40_0000, 0x600_0000);
        let saved = unsafe { patch_slot(addr, 0xdead_beef, expect) }.unwrap();
        assert_eq!(saved, 0x64_7000);
        assert_eq!(slot.load(Ordering::Relaxed), 0xdead_beef);
        // Already ours (or anyone else's): refuse instead of chaining.
        assert!(unsafe { patch_slot(addr, 0xdead_beef, expect) }.is_err());
        assert!(unsafe { unpatch_slot(addr, 0xdead_beef, saved) });
        assert_eq!(slot.load(Ordering::Relaxed), 0x64_7000);
        // Resolved libc value is also fine to take; a foreign hook is not.
        slot.store(0x7f00_1234, Ordering::Relaxed);
        assert_eq!(unsafe { patch_slot(addr, 0xbeef, expect) }, Ok(0x7f00_1234));
        slot.store(0x7f99_0000, Ordering::Relaxed); // someone patched after us
        assert!(!unsafe { unpatch_slot(addr, 0xbeef, 0x7f00_1234) });
        assert_eq!(slot.load(Ordering::Relaxed), 0x7f99_0000);
        assert!(unsafe { patch_slot(addr, 0xbeef, expect) }.is_err());
    }

    fn nb_socket() -> UdpSocket {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_nonblocking(true).unwrap();
        s
    }

    fn payload(i: usize) -> Vec<u8> {
        // Deterministic sizes 1..=1200 (UE packets are <= 576; larger ones exercise truncation-free paths).
        let len = 1 + (i * 7919 + 13) % 1200;
        (0..len).map(|j| ((i * 31 + j * 17) ^ (i >> 3)) as u8).collect()
    }

    unsafe fn net_recv(net: &mut Net, fd: c_int, buf: &mut [u8]) -> Result<(usize, std::net::SocketAddrV4), i32> {
        let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        let mut sl = SOCKADDR_IN_LEN;
        let n = unsafe { net.recvfrom(fd, buf.as_mut_ptr().cast(), buf.len(), 0, (&mut sa as *mut libc::sockaddr_in).cast(), &mut sl) };
        if n < 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
        }
        assert_eq!(sl, SOCKADDR_IN_LEN);
        let ip = std::net::Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
        Ok((n as usize, std::net::SocketAddrV4::new(ip, u16::from_be(sa.sin_port))))
    }

    unsafe fn net_send(net: &mut Net, fd: c_int, data: &[u8], to: std::net::SocketAddrV4) -> isize {
        let sa = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: to.port().to_be(),
            sin_addr: libc::in_addr { s_addr: u32::from(*to.ip()).to_be() },
            sin_zero: [0; 8],
        };
        unsafe { net.sendto(fd, data.as_ptr().cast(), data.len(), 0, (&sa as *const libc::sockaddr_in).cast(), SOCKADDR_IN_LEN) }
    }

    fn v4(s: &UdpSocket) -> std::net::SocketAddrV4 {
        match s.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        }
    }

    /// Loopback round trip through one backend: every datagram arrives once, in order, byte-exact,
    /// with the right source, and the echo leaves only when TickFlush returns.
    fn round_trip(kind: TransportKind) -> (ark_net_fast::ArkNetStats, NetStats) {
        const N: usize = 3000;
        const BURST: usize = 50;
        let server = nb_socket();
        let client = nb_socket();
        let (sfd, saddr, caddr) = (server.as_raw_fd(), v4(&server), v4(&client));
        let mut net = Net::new(kind, true);
        let mut buf = vec![0u8; 2048];
        let mut got = 0usize;
        for burst in 0..N / BURST {
            for i in burst * BURST..(burst + 1) * BURST {
                client.send_to(&payload(i), saddr).unwrap();
            }
            // TickDispatch: read until EAGAIN, echo each datagram back (LowLevelSend).
            loop {
                match unsafe { net_recv(&mut net, sfd, &mut buf) } {
                    Ok((n, from)) => {
                        assert_eq!(from, caddr, "{kind}: source address");
                        assert_eq!(&buf[..n], payload(got).as_slice(), "{kind}: datagram {got} corrupted");
                        assert_eq!(unsafe { net_send(&mut net, sfd, &buf[..n], caddr) }, n as isize);
                        got += 1;
                    }
                    Err(e) => {
                        assert_eq!(e, libc::EAGAIN, "{kind}: empty socket must read as EAGAIN");
                        break;
                    }
                }
            }
            assert_eq!(got, (burst + 1) * BURST, "{kind}: dropped datagrams");
            // Batched: nothing has left before TickFlush returns (bursts of 50 < watermark 64).
            let mut probe = [0u8; 8];
            assert!(client.recv_from(&mut probe).is_err(), "{kind}: echo left before TickFlush");
            net.end_of_flush();
            let mut echo = vec![0u8; 2048];
            for i in burst * BURST..(burst + 1) * BURST {
                let (n, from) = loop {
                    match client.recv_from(&mut echo) {
                        Ok(v) => break v,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::yield_now(),
                        Err(e) => panic!("{kind}: client recv: {e}"),
                    }
                };
                assert_eq!(from, std::net::SocketAddr::V4(saddr));
                assert_eq!(&echo[..n], payload(i).as_slice(), "{kind}: echo {i} corrupted");
            }
        }
        let st = net.engine_stats(sfd).expect("adopted");
        assert_eq!(st.rx_packets, N as u64);
        assert_eq!(st.tx_packets, N as u64);
        let ns = net.stats;
        assert_eq!(net.teardown(), 0);
        // The server's socket is still open and still works on the stock path.
        client.send_to(b"after", saddr).unwrap();
        let mut b = [0u8; 16];
        let n = loop {
            match server.recv_from(&mut b) {
                Ok((n, _)) => break n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        };
        assert_eq!(&b[..n], b"after");
        (st, ns)
    }

    #[test]
    fn every_backend_round_trips_byte_exact_on_the_servers_own_socket() {
        let _g = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for kind in [TransportKind::Baseline, TransportKind::BatchedMmsg, TransportKind::BatchedGsoGro, TransportKind::IoUring, TransportKind::IoUringGsoGro] {
            let (st, ns) = round_trip(kind);
            assert_eq!(ns.adopted, 1, "{kind}");
            assert_eq!(ns.passthrough, 0, "{kind}");
            assert_eq!(ns.flush_errors, 0, "{kind}");
            if kind != TransportKind::Baseline {
                // 3000 datagrams in 60 bursts: one receive batch + one EAGAIN probe per burst.
                assert!(st.rx_syscalls <= 2 * 60 + 10, "{kind}: rx syscalls {}", st.rx_syscalls);
            }
            if matches!(kind, TransportKind::BatchedMmsg | TransportKind::IoUring) {
                // One batched send per TickFlush (GSO kinds split by segment size, so they vary).
                assert!(st.tx_syscalls <= 60 * 2, "{kind}: tx syscalls {}", st.tx_syscalls);
            }
            eprintln!("{kind}: rx {} pkts / {} syscalls, tx {} pkts / {} syscalls", st.rx_packets, st.rx_syscalls, st.tx_packets, st.tx_syscalls);
        }
    }

    #[test]
    fn ue_sized_buffer_truncates_like_the_kernel() {
        let _g = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let server = nb_socket();
        let client = nb_socket();
        let mut net = Net::new(TransportKind::BatchedMmsg, true);
        let big: Vec<u8> = (0..1000).map(|i| i as u8).collect();
        client.send_to(&big, v4(&server)).unwrap();
        client.send_to(b"next", v4(&server)).unwrap();
        let mut ue_buf = vec![0u8; 576];
        let (n, _) = unsafe { net_recv(&mut net, server.as_raw_fd(), &mut ue_buf) }.unwrap();
        // recvfrom(2) without MSG_TRUNC: the first 576 bytes, rest of that datagram discarded.
        assert_eq!(n, 576);
        assert_eq!(&ue_buf[..], &big[..576]);
        let (n, _) = unsafe { net_recv(&mut net, server.as_raw_fd(), &mut ue_buf) }.unwrap();
        assert_eq!(&ue_buf[..n], b"next");
    }

    #[test]
    fn anything_unusual_falls_back_to_the_stock_calls() {
        let _g = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut buf = [0u8; 64];
        // Blocking socket: never adopted (the engines cannot block), stock recvfrom serves it.
        let blocking = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = nb_socket();
        client.send_to(b"blk", v4(&blocking)).unwrap();
        let mut net = Net::new(TransportKind::BatchedMmsg, true);
        let (n, from) = unsafe { net_recv(&mut net, blocking.as_raw_fd(), &mut buf) }.unwrap();
        assert_eq!((&buf[..n], from), (&b"blk"[..], v4(&client)));
        assert_eq!((net.stats.adopted, net.stats.rejected, net.stats.passthrough), (0, 1, 1));
        // A backend that will not start (SQPOLL is refused for adopted sockets): stock path, still correct.
        let s = nb_socket();
        let mut net = Net::new(TransportKind::IoUringSqpoll, true);
        client.send_to(b"sq", v4(&s)).unwrap();
        let (n, _) = loop {
            match unsafe { net_recv(&mut net, s.as_raw_fd(), &mut buf) } {
                Ok(v) => break v,
                Err(e) if e == libc::EAGAIN => std::thread::yield_now(),
                Err(e) => panic!("errno {e}"),
            }
        };
        assert_eq!(&buf[..n], b"sq");
        assert_eq!(net.stats.adopted, 0);
        // Unusual flags (MSG_PEEK) and unknown destinations pass through after the queue is flushed.
        let s = nb_socket();
        let mut net = Net::new(TransportKind::BatchedMmsg, true);
        assert_eq!(unsafe { net_send(&mut net, s.as_raw_fd(), b"q1", v4(&client)) }, 2);
        let n = unsafe { net.sendto(s.as_raw_fd(), b"raw".as_ptr().cast(), 3, 0, std::ptr::null(), 0) };
        assert_eq!(n, -1); // stock sendto on an unconnected socket without a destination
        let mut cb = [0u8; 8];
        let n = loop {
            match client.recv_from(&mut cb) {
                Ok((n, _)) => break n,
                Err(_) => std::thread::yield_now(),
            }
        };
        assert_eq!(&cb[..n], b"q1", "queued datagram flushed before the pass-through call");
        client.send_to(b"pk", v4(&s)).unwrap();
        let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        let mut sl = SOCKADDR_IN_LEN;
        let n = loop {
            let n = unsafe { net.recvfrom(s.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_PEEK, (&mut sa as *mut libc::sockaddr_in).cast(), &mut sl) };
            if n >= 0 {
                break n;
            }
            std::thread::yield_now();
        };
        assert_eq!(&buf[..n as usize], b"pk");
        // No TickFlush hook: sends are never queued.
        let mut net = Net::new(TransportKind::BatchedMmsg, false);
        assert_eq!(unsafe { net_send(&mut net, s.as_raw_fd(), b"now", v4(&client)) }, 3);
        let n = loop {
            match client.recv_from(&mut cb) {
                Ok((n, _)) => break n,
                Err(_) => std::thread::yield_now(),
            }
        };
        assert_eq!(&cb[..n], b"now");
    }

    fn uring_fds() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
            .filter(|l| l.to_string_lossy().contains("io_uring"))
            .count()
    }

    #[test]
    fn hot_swap_teardown_releases_every_ring_and_keeps_the_sockets() {
        let _g = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = uring_fds();
        let socks: Vec<UdpSocket> = (0..3).map(|_| nb_socket()).collect();
        let client = nb_socket();
        let mut net = Net::new(TransportKind::IoUring, true);
        let mut buf = [0u8; 64];
        for s in &socks {
            client.send_to(b"x", v4(s)).unwrap();
            let _ = unsafe { net_recv(&mut net, s.as_raw_fd(), &mut buf) };
            assert_eq!(unsafe { net_send(&mut net, s.as_raw_fd(), b"y", v4(&client)) }, 1);
        }
        assert_eq!(net.stats.adopted, 3);
        assert_eq!(uring_fds(), base + 3, "one ring per adopted socket");
        // Generation N deactivates: queued sends go out, rings close, sockets stay.
        assert_eq!(net.teardown(), 0);
        drop(net);
        assert_eq!(uring_fds(), base, "leaked io_uring fds");
        for s in &socks {
            assert!(unsafe { libc::fcntl(s.as_raw_fd(), libc::F_GETFD) } >= 0, "adopted socket was closed");
        }
        let mut got = 0;
        while got < 3 {
            if client.recv_from(&mut buf).is_ok() {
                got += 1;
            }
        }
        // Generation N+1 adopts the same sockets again from scratch.
        let mut net = Net::new(TransportKind::IoUring, true);
        client.send_to(b"z", v4(&socks[0])).unwrap();
        let (n, _) = loop {
            match unsafe { net_recv(&mut net, socks[0].as_raw_fd(), &mut buf) } {
                Ok(v) => break v,
                Err(_) => std::thread::yield_now(),
            }
        };
        assert_eq!(&buf[..n], b"z");
        net.teardown();
        drop(net);
        assert_eq!(uring_fds(), base);
    }

    #[test]
    fn replaced_socket_under_the_same_fd_is_dropped_not_reused() {
        let _g = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let a = nb_socket();
        let b = nb_socket();
        let client = nb_socket();
        let mut net = Net::new(TransportKind::BatchedMmsg, true);
        let mut buf = [0u8; 16];
        client.send_to(b"a", v4(&a)).unwrap();
        while unsafe { net_recv(&mut net, a.as_raw_fd(), &mut buf) }.is_err() {}
        // Handover-style dup2: fd number of `a` now names `b`'s socket.
        assert!(unsafe { libc::dup2(b.as_raw_fd(), a.as_raw_fd()) } >= 0);
        net.end_of_flush();
        assert_eq!(net.stats.replaced_sockets, 1);
        client.send_to(b"b", v4(&b)).unwrap();
        let (n, _) = loop {
            match unsafe { net_recv(&mut net, a.as_raw_fd(), &mut buf) } {
                Ok(v) => break v,
                Err(_) => std::thread::yield_now(),
            }
        };
        assert_eq!(&buf[..n], b"b");
        assert_eq!(net.stats.adopted, 2);
    }
}
