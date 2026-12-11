//! Zero-dependency Linux x86_64 kernel ABI definitions for sockets, recvmmsg/sendmmsg, UDP_SEGMENT/UDP_GRO, and io_uring (verified against Linux 6.8 headers).

#![allow(dead_code, non_camel_case_types)]

use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::io;
use std::mem::size_of;

// Linux x86_64 syscall numbers (verified from /usr/include/x86_64-linux-gnu/asm/unistd_64.h)
pub const SYS_IO_URING_SETUP: c_long = 425;
pub const SYS_IO_URING_ENTER: c_long = 426;
pub const SYS_IO_URING_REGISTER: c_long = 427;

// Socket constants
pub const AF_INET: c_int = 2;
pub const SOCK_DGRAM: c_int = 2;
pub const SOCK_NONBLOCK: c_int = 0x800;
pub const SOCK_CLOEXEC: c_int = 0x80000;

pub const SOL_SOCKET: c_int = 1;
pub const SO_REUSEADDR: c_int = 2;
pub const SO_SNDBUF: c_int = 7;
pub const SO_RCVBUF: c_int = 8;
pub const SO_REUSEPORT: c_int = 15;

pub const IPPROTO_UDP: c_int = 17;
pub const UDP_SEGMENT: c_int = 103;
pub const UDP_GRO: c_int = 104;
pub const UDP_MAX_SEGMENTS: usize = 64;
pub const UDP_MAX_GSO_BYTES: usize = 65_507;

pub const MSG_DONTWAIT: c_int = 0x40;
pub const MSG_WAITFORONE: c_int = 0x10000;

pub const EAGAIN: i32 = 11;
pub const EINTR: i32 = 4;
pub const EINVAL: i32 = 22;
pub const ENOBUFS: i32 = 105;

// mmap constants
pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const MAP_SHARED: c_int = 0x01;
pub const MAP_POPULATE: c_int = 0x08000;
pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

// clock_gettime constants
pub const CLOCK_MONOTONIC: c_int = 1;
pub const CLOCK_THREAD_CPUTIME_ID: c_int = 3;

// io_uring setup flags
pub const IORING_SETUP_SQPOLL: u32 = 1 << 1;
pub const IORING_SETUP_SUBMIT_ALL: u32 = 1 << 7;
pub const IORING_SETUP_COOP_TASKRUN: u32 = 1 << 8;
pub const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;
pub const IORING_SETUP_DEFER_TASKRUN: u32 = 1 << 13;

// io_uring SQE flags
pub const IOSQE_FIXED_FILE: u8 = 1 << 0;

// io_uring opcodes (verified from /usr/include/linux/io_uring.h)
pub const IORING_OP_NOP: u8 = 0;
pub const IORING_OP_SENDMSG: u8 = 9;
pub const IORING_OP_RECVMSG: u8 = 10;
pub const IORING_OP_SEND: u8 = 26;
pub const IORING_OP_RECV: u8 = 27;
pub const IORING_OP_SEND_ZC: u8 = 47;
pub const IORING_OP_SENDMSG_ZC: u8 = 48;

// io_uring mmap offsets
pub const IORING_OFF_SQ_RING: i64 = 0;
pub const IORING_OFF_CQ_RING: i64 = 0x0800_0000;
pub const IORING_OFF_SQES: i64 = 0x1000_0000;

// io_uring SQ ring flags
pub const IORING_SQ_NEED_WAKEUP: u32 = 1 << 0;
pub const IORING_SQ_CQ_OVERFLOW: u32 = 1 << 1;
pub const IORING_SQ_TASKRUN: u32 = 1 << 2;

// io_uring_enter flags
pub const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
pub const IORING_ENTER_SQ_WAKEUP: u32 = 1 << 1;

// io_uring features
pub const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;

// io_uring_register opcodes
pub const IORING_REGISTER_BUFFERS: u32 = 0;
pub const IORING_UNREGISTER_BUFFERS: u32 = 1;
pub const IORING_REGISTER_FILES: u32 = 2;
pub const IORING_UNREGISTER_FILES: u32 = 3;
pub const IORING_REGISTER_PROBE: u32 = 8;

pub const IO_URING_OP_SUPPORTED: u16 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TimeSpec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SockAddrIn {
    pub sin_family: u16,
    pub sin_port: u16,
    pub sin_addr: u32,
    pub sin_zero: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoVec {
    pub iov_base: *mut c_void,
    pub iov_len: usize,
}

impl Default for IoVec {
    fn default() -> Self {
        Self {
            iov_base: std::ptr::null_mut(),
            iov_len: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MsgHdr {
    pub msg_name: *mut c_void,
    pub msg_namelen: u32,
    pub _pad0: u32,
    pub msg_iov: *mut IoVec,
    pub msg_iovlen: usize,
    pub msg_control: *mut c_void,
    pub msg_controllen: usize,
    pub msg_flags: c_int,
    pub _pad1: c_int,
}

impl Default for MsgHdr {
    fn default() -> Self {
        Self {
            msg_name: std::ptr::null_mut(),
            msg_namelen: 0,
            _pad0: 0,
            msg_iov: std::ptr::null_mut(),
            msg_iovlen: 0,
            msg_control: std::ptr::null_mut(),
            msg_controllen: 0,
            msg_flags: 0,
            _pad1: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MMsgHdr {
    pub msg_hdr: MsgHdr,
    pub msg_len: c_uint,
    pub _pad: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CMsgHdr {
    pub cmsg_len: usize,
    pub cmsg_level: c_int,
    pub cmsg_type: c_int,
}

#[inline]
pub const fn cmsg_align(len: usize) -> usize {
    (len + size_of::<usize>() - 1) & !(size_of::<usize>() - 1)
}

#[inline]
pub const fn cmsg_space(len: usize) -> usize {
    cmsg_align(len) + cmsg_align(size_of::<CMsgHdr>())
}

#[inline]
pub const fn cmsg_len(len: usize) -> usize {
    cmsg_align(size_of::<CMsgHdr>()) + len
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoSqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub flags: u32,
    pub dropped: u32,
    pub array: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoCqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub overflow: u32,
    pub cqes: u32,
    pub flags: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoUringParams {
    pub sq_entries: u32,
    pub cq_entries: u32,
    pub flags: u32,
    pub sq_thread_cpu: u32,
    pub sq_thread_idle: u32,
    pub features: u32,
    pub wq_fd: u32,
    pub resv: [u32; 3],
    pub sq_off: IoSqringOffsets,
    pub cq_off: IoCqringOffsets,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoUringSqe {
    pub opcode: u8,
    pub flags: u8,
    pub ioprio: u16,
    pub fd: i32,
    pub off: u64,
    pub addr: u64,
    pub len: u32,
    pub op_flags: u32,
    pub user_data: u64,
    pub buf_index: u16,
    pub personality: u16,
    pub splice_fd_in: i32,
    pub addr3: u64,
    pub __pad2: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoUringCqe {
    pub user_data: u64,
    pub res: i32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoUringProbeOp {
    pub op: u8,
    pub resv: u8,
    pub flags: u16,
    pub resv2: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoUringProbe64 {
    pub last_op: u8,
    pub ops_len: u8,
    pub resv: u16,
    pub resv2: [u32; 3],
    pub ops: [IoUringProbeOp; 64],
}

impl Default for IoUringProbe64 {
    fn default() -> Self {
        Self {
            last_op: 0,
            ops_len: 0,
            resv: 0,
            resv2: [0; 3],
            ops: [IoUringProbeOp::default(); 64],
        }
    }
}

// Compile-time ABI layout verification against Linux 6.8 x86_64
const _: () = {
    assert!(size_of::<SockAddrIn>() == 16);
    assert!(size_of::<IoVec>() == 16);
    assert!(size_of::<MsgHdr>() == 56);
    assert!(size_of::<MMsgHdr>() == 64);
    assert!(size_of::<CMsgHdr>() == 16);
    assert!(size_of::<IoSqringOffsets>() == 40);
    assert!(size_of::<IoCqringOffsets>() == 40);
    assert!(size_of::<IoUringParams>() == 120);
    assert!(size_of::<IoUringSqe>() == 64);
    assert!(size_of::<IoUringCqe>() == 16);
};

unsafe extern "C" {
    pub fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    pub fn bind(fd: c_int, addr: *const SockAddrIn, addrlen: u32) -> c_int;
    pub fn connect(fd: c_int, addr: *const SockAddrIn, addrlen: u32) -> c_int;
    pub fn getsockname(fd: c_int, addr: *mut SockAddrIn, addrlen: *mut u32) -> c_int;
    pub fn setsockopt(
        fd: c_int,
        level: c_int,
        optname: c_int,
        optval: *const c_void,
        optlen: u32,
    ) -> c_int;
    pub fn getsockopt(
        fd: c_int,
        level: c_int,
        optname: c_int,
        optval: *mut c_void,
        optlen: *mut u32,
    ) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn recvfrom(
        fd: c_int,
        buf: *mut c_void,
        len: usize,
        flags: c_int,
        src_addr: *mut SockAddrIn,
        addrlen: *mut u32,
    ) -> isize;
    pub fn sendto(
        fd: c_int,
        buf: *const c_void,
        len: usize,
        flags: c_int,
        dest_addr: *const SockAddrIn,
        addrlen: u32,
    ) -> isize;
    pub fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
    pub fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;
    pub fn sendmmsg(fd: c_int, msgvec: *mut MMsgHdr, vlen: c_uint, flags: c_int) -> c_int;
    pub fn recvmmsg(
        fd: c_int,
        msgvec: *mut MMsgHdr,
        vlen: c_uint,
        flags: c_int,
        timeout: *mut TimeSpec,
    ) -> c_int;
    pub fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, length: usize) -> c_int;
    pub fn clock_gettime(clk_id: c_int, tp: *mut TimeSpec) -> c_int;
    pub fn syscall(num: c_long, ...) -> c_long;
}

#[inline]
pub unsafe fn io_uring_setup(entries: u32, params: *mut IoUringParams) -> c_int {
    unsafe { syscall(SYS_IO_URING_SETUP, entries as c_ulong, params) as c_int }
}

#[inline]
pub unsafe fn io_uring_enter(
    fd: c_int,
    to_submit: u32,
    min_complete: u32,
    flags: u32,
) -> c_int {
    unsafe {
        syscall(
            SYS_IO_URING_ENTER,
            fd as c_ulong,
            to_submit as c_ulong,
            min_complete as c_ulong,
            flags as c_ulong,
            std::ptr::null::<c_void>(),
            0usize,
        ) as c_int
    }
}

#[inline]
pub unsafe fn io_uring_register(
    fd: c_int,
    opcode: u32,
    arg: *const c_void,
    nr_args: u32,
) -> c_int {
    unsafe {
        syscall(
            SYS_IO_URING_REGISTER,
            fd as c_ulong,
            opcode as c_ulong,
            arg,
            nr_args as c_ulong,
        ) as c_int
    }
}

#[inline]
pub fn thread_cpu_time_ns() -> u64 {
    let mut ts = TimeSpec::default();
    let rc = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if rc == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    } else {
        0
    }
}

/// Creates a bound non-blocking IPv4 UDP socket on `addr`, optionally enabling
/// `SO_REUSEPORT`, `UDP_GRO`, and maximizing `SO_RCVBUF`/`SO_SNDBUF`.
pub fn create_udp_socket(
    ip_host_order: u32,
    port_host_order: u16,
    reuse_port: bool,
    enable_gro: bool,
    buf_bytes: c_int,
) -> io::Result<(c_int, u16)> {
    let fd = unsafe { socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let one: c_int = 1;
    unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_REUSEADDR,
            (&one as *const c_int).cast(),
            size_of::<c_int>() as u32,
        );
        if reuse_port {
            let _ = setsockopt(
                fd,
                SOL_SOCKET,
                SO_REUSEPORT,
                (&one as *const c_int).cast(),
                size_of::<c_int>() as u32,
            );
        }
        if buf_bytes > 0 {
            let _ = setsockopt(
                fd,
                SOL_SOCKET,
                SO_RCVBUF,
                (&buf_bytes as *const c_int).cast(),
                size_of::<c_int>() as u32,
            );
            let _ = setsockopt(
                fd,
                SOL_SOCKET,
                SO_SNDBUF,
                (&buf_bytes as *const c_int).cast(),
                size_of::<c_int>() as u32,
            );
        }
        if enable_gro {
            let _ = setsockopt(
                fd,
                IPPROTO_UDP,
                UDP_GRO,
                (&one as *const c_int).cast(),
                size_of::<c_int>() as u32,
            );
        }
    }

    let addr = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: port_host_order.to_be(),
        sin_addr: ip_host_order.to_be(),
        sin_zero: [0; 8],
    };
    if unsafe { bind(fd, &addr, size_of::<SockAddrIn>() as u32) } < 0 {
        let err = io::Error::last_os_error();
        unsafe { close(fd) };
        return Err(err);
    }

    let mut bound = SockAddrIn::default();
    let mut len = size_of::<SockAddrIn>() as u32;
    if unsafe { getsockname(fd, &mut bound, &mut len) } < 0 {
        let err = io::Error::last_os_error();
        unsafe { close(fd) };
        return Err(err);
    }

    Ok((fd, u16::from_be(bound.sin_port)))
}

/// Whether `UDP_GRO` is on for `fd`. An adopted socket without it receives plain datagrams, so the
/// batched plain receive path (not the 8-slot GRO path) is the right one for it.
pub fn socket_gro_enabled(fd: c_int) -> bool {
    let mut v: c_int = 0;
    let mut len = size_of::<c_int>() as u32;
    (unsafe { getsockopt(fd, IPPROTO_UDP, UDP_GRO, (&mut v as *mut c_int).cast(), &mut len) }) == 0 && v != 0
}

/// Bound IPv4 address of an existing socket (for transports that adopt a caller-owned fd).
pub fn socket_local_addr(fd: c_int) -> io::Result<crate::framing::PeerAddrV4> {
    let mut bound = SockAddrIn::default();
    let mut len = size_of::<SockAddrIn>() as u32;
    if unsafe { getsockname(fd, &mut bound, &mut len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if bound.sin_family != AF_INET as u16 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "not an IPv4 socket"));
    }
    Ok(crate::framing::PeerAddrV4 { ip_host_order: u32::from_be(bound.sin_addr), port: u16::from_be(bound.sin_port), _pad: 0 })
}

#[inline]
pub fn query_socket_buf_sizes(fd: c_int) -> (usize, usize) {
    let mut rcv: c_int = 0;
    let mut snd: c_int = 0;
    let mut len = size_of::<c_int>() as u32;
    unsafe {
        let _ = getsockopt(fd, SOL_SOCKET, SO_RCVBUF, (&mut rcv as *mut c_int).cast(), &mut len);
        len = size_of::<c_int>() as u32;
        let _ = getsockopt(fd, SOL_SOCKET, SO_SNDBUF, (&mut snd as *mut c_int).cast(), &mut len);
    }
    (rcv.max(0) as usize, snd.max(0) as usize)
}
