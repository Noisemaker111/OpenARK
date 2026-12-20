//! `net-record.req` in a testmap's state dir: records every UDP datagram the server reads or writes
//! on its game port (`ark_contracts::net_record`), the truth the native server's net layer is
//! checked against (module 3, `openark net record`). Testmaps only (`ARKFIX_TESTMAP` set,
//! `ARKFIX_PROD` unset), at every mask. While recording, the exe's `recvfrom`/`sendto`/`sendmsg` GOT slots
//! (the ones fast UDP uses; refused while it holds them) point here: each call goes to libc as
//! before and a game-port datagram is copied into a buffer that the game-mode tick appends to
//! `net-record.bin`. `net-record.stop`, arkfix deactivation or [`MAX_BYTES`] end it, and the GOT
//! goes back first. Between requests it costs one failed `rename` every 2 s on the game thread.
//! `net-layout.req` writes `net-layout.txt` (`ark_server_abi::netlayout`): the class net caches,
//! rep layouts and NetGUIDs that decode the recording's payloads, taken while the player is still
//! connected (a connection's class caches go with it). `type-layout.req` writes `type-layout.txt`
//! (`ark_server_abi::typelayout`): every native class's and struct's Linux layout, for the
//! generated PDB map (`openark map linux`). `difftest.req` starts a function-level differential test
//! (difftest.rs, `openark difftest`).
use ark_contracts::difftest::DIFFTEST_REQ;
use ark_contracts::kv::atomic_write;
use ark_contracts::net_layout::{NET_LAYOUT_DONE, NET_LAYOUT_REQ, NET_LAYOUT_TXT};
use ark_contracts::type_layout::{TYPE_LAYOUT_DONE, TYPE_LAYOUT_REQ, TYPE_LAYOUT_TXT};
use ark_contracts::net_record::{header, push_record, IN, NET_RECORD_BIN, NET_RECORD_DONE, NET_RECORD_REQ, NET_RECORD_STOP, OUT};
use ark_contracts::paths::resolve_state_dir;
use game_toolkit::call::fn_addr;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_secs(2);
/// A recording stops itself here (a long session is ~100 MB).
pub const MAX_BYTES: u64 = 1 << 30;

static START: OnceLock<Instant> = OnceLock::new();
static NEXT_CHECK_MS: AtomicU64 = AtomicU64::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static REC: Mutex<Option<Rec>> = Mutex::new(None);
static RX_SAVED: AtomicUsize = AtomicUsize::new(0);
static TX_SAVED: AtomicUsize = AtomicUsize::new(0);
static MSG_SAVED: AtomicUsize = AtomicUsize::new(0);

type RecvFromFn = unsafe extern "C" fn(c_int, *mut c_void, usize, c_int, *mut libc::sockaddr, *mut libc::socklen_t) -> isize;
type SendToFn = unsafe extern "C" fn(c_int, *const c_void, usize, c_int, *const libc::sockaddr, libc::socklen_t) -> isize;
type SendMsgFn = unsafe extern "C" fn(c_int, *const libc::msghdr, c_int) -> isize;

fn msg_hook() -> usize {
    fn_addr(rec_sendmsg as SendMsgFn)
}

fn rx_hook() -> usize {
    fn_addr(rec_recvfrom as RecvFromFn)
}

fn tx_hook() -> usize {
    fn_addr(rec_sendto as SendToFn)
}

/// One recording in progress.
pub struct Rec {
    frames: String,
    port: u16,
    t0: Instant,
    buf: Vec<u8>,
    /// fd -> whether it is bound to the game port.
    fds: HashMap<c_int, bool>,
    file: Option<std::fs::File>,
    path: PathBuf,
    pub n: [u64; 2],
    pub bytes: [u64; 2],
    pub written: u64,
    /// Datagrams on other sockets (not the game port), per direction.
    pub other: [u64; 2],
}

impl Rec {
    pub fn new(port: u16, path: &Path, file: Option<std::fs::File>) -> Self {
        Self { port, t0: Instant::now(), buf: header(port), fds: HashMap::new(), file, path: path.to_path_buf(), n: [0; 2], bytes: [0; 2], written: 0, other: [0; 2],
            frames: "frame\tworld\tconnection\tinPacket\toutPacket\tticks\tqueuedBytes\telapsedNs\n".into() }
    }

    /// Copies one datagram if `fd` is the game port's socket (`local_port` asks the socket once).
    pub fn add(&mut self, fd: c_int, dir: u8, peer: ([u8; 4], u16), data: &[u8], local_port: impl Fn(c_int) -> Option<u16>) {
        let port = self.port;
        let i = usize::from(dir == OUT);
        if !*self.fds.entry(fd).or_insert_with(|| local_port(fd) == Some(port)) {
            self.other[i] += 1;
            return;
        }
        self.n[i] += 1;
        self.bytes[i] += data.len() as u64;
        push_record(&mut self.buf, self.t0.elapsed().as_nanos() as u64, dir, peer.0, peer.1, data);
    }

    /// Takes what is buffered, to write outside the lock.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

/// The port a socket is bound to, IPv4 or IPv6: the server's binary has both socket kinds
/// (`socket(AF_INET6, ..)` 0x21da9c7 next to `AF_INET` 0x21dbc42), and an IPv4-only check here
/// once dropped every datagram the server sent.
fn local_port(fd: c_int) -> Option<u16> {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let r = unsafe { libc::getsockname(fd, (&raw mut a).cast(), &mut len) };
    (r == 0).then(|| unsafe { peer_of((&raw const a).cast()) }.1).filter(|p| *p != 0)
}

/// `sockaddr_in`, or `sockaddr_in6` (an IPv4-mapped address as its IPv4 bytes) -> (address bytes,
/// port); zeros for anything else.
unsafe fn peer_of(sa: *const libc::sockaddr) -> ([u8; 4], u16) {
    if sa.is_null() {
        return ([0; 4], 0);
    }
    match i32::from(unsafe { (*sa).sa_family }) {
        libc::AF_INET => {
            let a = unsafe { &*sa.cast::<libc::sockaddr_in>() };
            (a.sin_addr.s_addr.to_ne_bytes(), u16::from_be(a.sin_port))
        }
        libc::AF_INET6 => {
            let a = unsafe { &*sa.cast::<libc::sockaddr_in6>() };
            let b = a.sin6_addr.s6_addr;
            let v4 = if b[..10].iter().all(|x| *x == 0) && b[10] == 0xff && b[11] == 0xff { [b[12], b[13], b[14], b[15]] } else { [0; 4] };
            (v4, u16::from_be(a.sin6_port))
        }
        _ => ([0; 4], 0),
    }
}

fn record(fd: c_int, dir: u8, peer: ([u8; 4], u16), data: &[u8]) {
    if let Some(r) = REC.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        r.add(fd, dir, peer, data, local_port);
    }
}

unsafe extern "C" fn rec_recvfrom(fd: c_int, buf: *mut c_void, len: usize, flags: c_int, src: *mut libc::sockaddr, addrlen: *mut libc::socklen_t) -> isize {
    let n = unsafe { libc::recvfrom(fd, buf, len, flags, src, addrlen) };
    if n > 0 && n as usize <= len && ON.load(Ordering::Acquire) {
        record(fd, IN, unsafe { peer_of(src) }, unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), n as usize) });
    }
    n
}

unsafe extern "C" fn rec_sendto(fd: c_int, buf: *const c_void, len: usize, flags: c_int, dst: *const libc::sockaddr, addrlen: libc::socklen_t) -> isize {
    let n = unsafe { libc::sendto(fd, buf, len, flags, dst, addrlen) };
    if n > 0 && ON.load(Ordering::Acquire) {
        record(fd, OUT, unsafe { peer_of(dst) }, unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), n as usize) });
    }
    n
}

// One successful sendmsg is one UDP datagram. Its header and payload can be
// separate iovecs. Never read an empty vector's pointer or bytes beyond n.
unsafe extern "C" fn rec_sendmsg(fd: c_int, msg: *const libc::msghdr, flags: c_int) -> isize {
    let n = unsafe { libc::sendmsg(fd, msg, flags) };
    if n <= 0 || n > u16::MAX as isize || !ON.load(Ordering::Acquire) {
        return n;
    }
    let m = unsafe { &*msg };
    if m.msg_name.is_null() || m.msg_namelen < std::mem::size_of::<libc::sockaddr_in>() as u32 || m.msg_iovlen == 0 {
        return n;
    }
    let address = m.msg_name.cast::<libc::sockaddr>();
    if i32::from(unsafe { (*address).sa_family }) == libc::AF_INET6
        && m.msg_namelen < std::mem::size_of::<libc::sockaddr_in6>() as u32 {
        return n;
    }
    let peer = unsafe { peer_of(address) };
    let mut data = Vec::with_capacity(n as usize);
    for v in unsafe { std::slice::from_raw_parts(m.msg_iov, m.msg_iovlen) } {
        let len = v.iov_len.min(n as usize - data.len());
        if len != 0 {
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(v.iov_base.cast::<u8>(), len) });
        }
        if data.len() == n as usize {
            record(fd, OUT, peer, &data);
            break;
        }
    }
    n
}

fn libc_sym(name: &std::ffi::CStr) -> usize {
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as usize }
}

fn testmap() -> bool {
    std::env::var_os("ARKFIX_TESTMAP").is_some_and(|n| !n.is_empty()) && std::env::var_os("ARKFIX_PROD").is_none()
}

/// The game port a request names.
pub fn parse_port(body: &str) -> Option<u16> {
    body.trim().parse().ok().filter(|p| *p != 0)
}

/// From `AGameMode::Tick`, on the game thread.
pub fn on_tick() {
    if ON.load(Ordering::Acquire) {
        // SAFETY: on_tick is driven by the stock GameMode::Tick hook.
        if let Some((frame, world, key, input, output, ticks, queued)) = unsafe { ark_server_abi::net_drop::single_client_frame() }
            && let Some(r) = REC.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            use std::fmt::Write as _;
            let ns = r.t0.elapsed().as_nanos();
            let _ = writeln!(r.frames, "{frame}\t{world}\t{key}\t{input}\t{output}\t{ticks}\t{queued}\t{ns}");
        }
        flush();
    }
    let now_ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now_ms < NEXT_CHECK_MS.load(Ordering::Relaxed) {
        return;
    }
    NEXT_CHECK_MS.store(now_ms + CHECK_EVERY.as_millis() as u64, Ordering::Relaxed);
    if !testmap() {
        return;
    }
    let Some(dir) = resolve_state_dir() else { return };
    if take(&dir, NET_RECORD_STOP).is_some() {
        stop("asked");
    }
    if let Some(body) = take(&dir, NET_RECORD_REQ) {
        start(&dir, &body);
    }
    if take(&dir, NET_LAYOUT_REQ).is_some() {
        layout(&dir);
    }
    if take(&dir, TYPE_LAYOUT_REQ).is_some() {
        types(&dir);
    }
    if let Some(body) = take(&dir, DIFFTEST_REQ) {
        crate::difftest::start(&body);
    }
    crate::difftest::poll(&dir);
}

/// Writes every native class's and struct's Linux layout (`ark_server_abi::typelayout`), which the
/// generated PDB map (`openark map linux`) takes its Linux offsets from.
fn types(dir: &Path) {
    let t0 = Instant::now();
    let w = unsafe { ark_server_abi::typelayout::dump_server() };
    let out = dir.join(TYPE_LAYOUT_TXT);
    match atomic_write(&out, &w.text) {
        Ok(()) => eprintln!(
            "{TYPE_LAYOUT_DONE}{} classes and structs, {} properties, {:.1} MB in {} ms -> {}",
            w.structs,
            w.props,
            w.text.len() as f64 / 1e6,
            t0.elapsed().as_millis(),
            out.display()
        ),
        Err(e) => eprintln!("{TYPE_LAYOUT_DONE}not written: {e}"),
    }
}

/// Writes the net layouts the server holds now.
fn layout(dir: &Path) {
    let t0 = Instant::now();
    let w = match unsafe { ark_server_abi::netlayout::dump_server() } {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{NET_LAYOUT_DONE}refused, {e}");
            return;
        }
    };
    let out = dir.join(NET_LAYOUT_TXT);
    match atomic_write(&out, &w.text) {
        Ok(()) => eprintln!(
            "{NET_LAYOUT_DONE}{} NetGUIDs, {} class caches, {} rep layouts ({} commands), {} mismatched, {:.1} MB in {} ms -> {}",
            w.guids,
            w.classes,
            w.layouts,
            w.cmds,
            w.mismatched,
            w.text.len() as f64 / 1e6,
            t0.elapsed().as_millis(),
            out.display()
        ),
        Err(e) => eprintln!("{NET_LAYOUT_DONE}not written: {e}"),
    }
}

/// Takes a request file (the rename is the check), returning its text.
fn take(dir: &Path, name: &str) -> Option<String> {
    let (req, taken) = (dir.join(name), dir.join(format!("{name}.taken")));
    std::fs::rename(&req, &taken).ok()?;
    let body = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    Some(body)
}

fn start(dir: &Path, body: &str) {
    use ark_server_abi::offsets::{EXE_END, RECVFROM_GOT, SENDMSG_GOT, SENDTO_GOT};
    use crate::netfast::{got_value_expected, patch_slot, unpatch_slot};
    if ON.load(Ordering::Acquire) {
        eprintln!("arkfix: net record: already recording");
        return;
    }
    let Some(port) = parse_port(body) else {
        eprintln!("arkfix: net record: refused, the request names no game port ({body:?})");
        return;
    };
    let path = dir.join(NET_RECORD_BIN);
    let file = match std::fs::File::create(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("arkfix: net record: refused, {}: {e}", path.display());
            return;
        }
    };
    *REC.lock().unwrap_or_else(|e| e.into_inner()) = Some(Rec::new(port, &path, Some(file)));
    let (rx_fn, tx_fn) = (libc_sym(c"recvfrom"), libc_sym(c"sendto"));
    let rx = unsafe { patch_slot(RECVFROM_GOT, rx_hook(), |v| got_value_expected(v, rx_fn, 0x40_0000, EXE_END)) };
    let rx_saved = match rx {
        Ok(s) => s,
        Err(e) => {
            *REC.lock().unwrap_or_else(|e| e.into_inner()) = None;
            eprintln!("arkfix: net record: refused (is fast UDP on?): {e}");
            return;
        }
    };
    match unsafe { patch_slot(SENDTO_GOT, tx_hook(), |v| got_value_expected(v, tx_fn, 0x40_0000, EXE_END)) } {
        Ok(s) => TX_SAVED.store(s, Ordering::Release),
        Err(e) => {
            unsafe { unpatch_slot(RECVFROM_GOT, rx_hook(), rx_saved) };
            *REC.lock().unwrap_or_else(|e| e.into_inner()) = None;
            eprintln!("arkfix: net record: refused (is fast UDP on?): {e}");
            return;
        }
    }
    let sendmsg = libc_sym(c"sendmsg");
    match unsafe { patch_slot(SENDMSG_GOT, msg_hook(), |v| got_value_expected(v, sendmsg, 0x40_0000, EXE_END)) } {
        Ok(s) => MSG_SAVED.store(s, Ordering::Release),
        Err(e) => {
            unsafe {
                unpatch_slot(SENDTO_GOT, tx_hook(), TX_SAVED.swap(0, Ordering::AcqRel));
                unpatch_slot(RECVFROM_GOT, rx_hook(), rx_saved);
            }
            *REC.lock().unwrap_or_else(|e| e.into_inner()) = None;
            eprintln!("arkfix: net record: refused (sendmsg): {e}");
            return;
        }
    }
    RX_SAVED.store(rx_saved, Ordering::Release);
    ON.store(true, Ordering::Release);
    eprintln!("arkfix: net record: recording port {port} -> {}", path.display());
}

/// Appends what is buffered; stops at [`MAX_BYTES`].
fn flush() {
    let (data, mut file, total) = {
        let mut g = REC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = g.as_mut() else { return };
        let data = r.take();
        r.written += data.len() as u64;
        (data, r.file.take(), r.written)
    };
    if let Some(f) = file.as_mut()
        && !data.is_empty()
        && let Err(e) = f.write_all(&data)
    {
        eprintln!("arkfix: net record: write failed: {e}");
    }
    if let Some(r) = REC.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        r.file = file;
    }
    if total >= MAX_BYTES {
        stop("size cap");
    }
}

/// Gives the GOT back, writes the rest and logs the totals.
fn stop(why: &str) {
    use ark_server_abi::offsets::{RECVFROM_GOT, SENDMSG_GOT, SENDTO_GOT};
    use crate::netfast::unpatch_slot;
    if !ON.swap(false, Ordering::AcqRel) {
        return;
    }
    let rx = unsafe { unpatch_slot(RECVFROM_GOT, rx_hook(), RX_SAVED.swap(0, Ordering::AcqRel)) };
    let tx = unsafe { unpatch_slot(SENDTO_GOT, tx_hook(), TX_SAVED.swap(0, Ordering::AcqRel)) };
    let msg = unsafe { unpatch_slot(SENDMSG_GOT, msg_hook(), MSG_SAVED.swap(0, Ordering::AcqRel)) };
    flush();
    let Some(r) = REC.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    if let Err(e) = atomic_write(&r.path.with_file_name("net-frames.tsv"), &r.frames) {
        eprintln!("arkfix: net record: frame timeline write failed: {e}");
    }
    let mb = |b: u64| b as f64 / 1e6;
    eprintln!(
        "{NET_RECORD_DONE} ({why}): {} in ({:.1} MB), {} out ({:.1} MB), {:.1} MB written in {:.0} s -> {} (other sockets: {} in, {} out; GOT restored recvfrom={rx} sendto={tx} sendmsg={msg})",
        r.n[0],
        mb(r.bytes[0]),
        r.n[1],
        mb(r.bytes[1]),
        mb(r.written),
        r.t0.elapsed().as_secs_f64(),
        r.path.display(),
        r.other[0],
        r.other[1]
    );
}

/// Hot swap or shutdown: the GOT must stop pointing into this generation.
pub fn deactivate() {
    stop("arkfix deactivated");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::net_record::parse;

    #[test]
    fn scatter_send_records_one_message_exactly_as_the_peer_received_it() {
        use std::net::UdpSocket;
        use std::os::fd::AsRawFd;
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        addr.sin_family = libc::AF_INET as _;
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        addr.sin_port = port.to_be();
        let mut parts = [
            libc::iovec { iov_base: b"header".as_ptr().cast_mut().cast(), iov_len: 6 },
            libc::iovec { iov_base: std::ptr::null_mut(), iov_len: 0 },
            libc::iovec { iov_base: b"body".as_ptr().cast_mut().cast(), iov_len: 4 },
        ];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_name = (&raw mut addr).cast();
        msg.msg_namelen = std::mem::size_of_val(&addr) as _;
        msg.msg_iov = parts.as_mut_ptr();
        msg.msg_iovlen = parts.len();
        *REC.lock().unwrap() = Some(Rec::new(tx.local_addr().unwrap().port(), Path::new("unused"), None));
        ON.store(true, Ordering::Release);
        let failed = unsafe { rec_sendmsg(-1, &msg, 0) };
        let sent = unsafe { rec_sendmsg(tx.as_raw_fd(), &msg, 0) };
        ON.store(false, Ordering::Release);
        let recorded = parse(&REC.lock().unwrap().take().unwrap().take()).unwrap();
        assert_eq!((failed, sent), (-1, 10));
        let mut buf = [0; 32];
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"headerbody");
        assert_eq!(recorded.datagrams.len(), 1);
        let d = &recorded.datagrams[0];
        assert_eq!((d.dir, d.peer_ip, d.peer_port), (OUT, [127,0,0,1], port));
        assert_eq!(d.data, &buf[..n]);
    }

    #[test]
    fn ipv6_sockets_and_mapped_peers_count_as_the_game_port() {
        let mut a: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
        a.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        a.sin6_port = 7777u16.to_be();
        a.sin6_addr.s6_addr = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 2];
        assert_eq!(unsafe { peer_of((&raw const a).cast()) }, ([10, 0, 0, 2], 7777));
        a.sin6_addr.s6_addr[15] = 0;
        a.sin6_addr.s6_addr[10] = 0;
        assert_eq!(unsafe { peer_of((&raw const a).cast()) }, ([0; 4], 7777), "a real IPv6 peer keeps its port");
        let mut v4: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        v4.sin_family = libc::AF_INET as libc::sa_family_t;
        v4.sin_port = 27015u16.to_be();
        v4.sin_addr.s_addr = u32::from_ne_bytes([1, 2, 3, 4]);
        assert_eq!(unsafe { peer_of((&raw const v4).cast()) }, ([1, 2, 3, 4], 27015));
        // A real socket bound to an IPv6 port answers like an IPv4 one.
        let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0) };
        if fd >= 0 {
            let mut any: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            any.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            let bound = unsafe { libc::bind(fd, (&raw const any).cast(), std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t) } == 0;
            if bound {
                assert!(local_port(fd).is_some_and(|p| p != 0));
            }
            unsafe { libc::close(fd) };
        }
    }

    #[test]
    fn only_the_game_ports_datagrams_are_recorded_in_order() {
        let mut r = Rec::new(7777, Path::new("/tmp/x"), None);
        let ports = |fd: c_int| Some(if fd == 5 { 7777 } else { 27015 });
        r.add(5, IN, ([10, 0, 0, 2], 50000), &[1, 2], ports);
        r.add(6, IN, ([10, 0, 0, 3], 1), &[9], ports);
        r.add(5, OUT, ([10, 0, 0, 2], 50000), &[3], ports);
        assert_eq!((r.n, r.bytes), ([1, 1], [2, 1]));
        let rec = parse(&r.take()).unwrap();
        assert_eq!(rec.port, 7777);
        let got: Vec<_> = rec.datagrams.iter().map(|d| (d.dir, d.peer_port, d.data.clone())).collect();
        assert_eq!(got, vec![(IN, 50000, vec![1, 2]), (OUT, 50000, vec![3])]);
        assert!(r.take().is_empty(), "taken once");
        assert_eq!(r.other, [1, 0]);
        assert_eq!(parse_port(" 7777\n"), Some(7777));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("x"), None);
    }
}
