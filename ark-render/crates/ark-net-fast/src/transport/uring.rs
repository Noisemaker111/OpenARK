//! Direct Linux `io_uring` UDP transport with pre-registered fixed buffers (`IORING_REGISTER_BUFFERS`), fixed socket fd (`IORING_REGISTER_FILES` + `IOSQE_FIXED_FILE`), `SINGLE_ISSUER | DEFER_TASKRUN`, and optional `SQPOLL`.

use crate::framing::{PacketBatch, PacketMeta, PeerAddrV4};
use crate::slab::PacketSlab;
use crate::sys::{
    CMsgHdr, EAGAIN, EINTR, IORING_ENTER_GETEVENTS, IORING_ENTER_SQ_WAKEUP,
    IORING_FEAT_SINGLE_MMAP, IORING_OFF_CQ_RING, IORING_OFF_SQ_RING, IORING_OFF_SQES,
    IORING_OP_RECVMSG, IORING_OP_SENDMSG, IORING_REGISTER_BUFFERS, IORING_REGISTER_FILES,
    IORING_SETUP_DEFER_TASKRUN, IORING_SETUP_SINGLE_ISSUER, IORING_SETUP_SQPOLL,
    IORING_SQ_NEED_WAKEUP, IORING_UNREGISTER_BUFFERS, IORING_UNREGISTER_FILES, IOSQE_FIXED_FILE,
    IPPROTO_UDP, IoUringCqe, IoUringParams, IoUringSqe, IoVec, MAP_FAILED, MAP_POPULATE,
    MAP_SHARED, MSG_DONTWAIT, MsgHdr, PROT_READ, PROT_WRITE, SockAddrIn, UDP_GRO,
    UDP_MAX_GSO_BYTES, UDP_MAX_SEGMENTS, UDP_SEGMENT, close, cmsg_align, cmsg_len, cmsg_space,
    create_udp_socket, io_uring_enter, io_uring_register, io_uring_setup, mmap, munmap,
    socket_gro_enabled, socket_local_addr,
};

const URING_GRO_SLOTS: usize = 8;
const URING_GRO_BUF_SIZE: usize = 65_536;
const URING_CMSG_BUF_LEN: usize = 64;

#[inline]
fn write_gso_cmsg(buf: &mut [u8; URING_CMSG_BUF_LEN], seg_len: u16) -> usize {
    let hdr = CMsgHdr {
        cmsg_len: cmsg_len(size_of::<u16>()),
        cmsg_level: IPPROTO_UDP,
        cmsg_type: UDP_SEGMENT,
    };
    let space = cmsg_space(size_of::<u16>());
    buf[..space].fill(0);
    unsafe {
        std::ptr::copy_nonoverlapping(
            (&hdr as *const CMsgHdr).cast::<u8>(),
            buf.as_mut_ptr(),
            size_of::<CMsgHdr>(),
        );
    }
    let data_off = cmsg_align(size_of::<CMsgHdr>());
    buf[data_off..data_off + 2].copy_from_slice(&seg_len.to_ne_bytes());
    space
}

#[inline]
fn parse_uring_gro_size(msg: &MsgHdr) -> Option<usize> {
    let ctrl_len = msg.msg_controllen;
    if ctrl_len < size_of::<CMsgHdr>() || msg.msg_control.is_null() {
        return None;
    }
    let base = msg.msg_control as *const u8;
    let mut off = 0usize;
    while off + size_of::<CMsgHdr>() <= ctrl_len {
        let hdr = unsafe { std::ptr::read_unaligned(base.add(off).cast::<CMsgHdr>()) };
        if hdr.cmsg_len < size_of::<CMsgHdr>() || off + hdr.cmsg_len > ctrl_len {
            break;
        }
        if hdr.cmsg_level == IPPROTO_UDP && hdr.cmsg_type == UDP_GRO {
            let data_off = off + cmsg_align(size_of::<CMsgHdr>());
            if data_off + size_of::<u16>() <= off + hdr.cmsg_len {
                let seg = unsafe { std::ptr::read_unaligned(base.add(data_off).cast::<u16>()) };
                if seg > 0 {
                    return Some(seg as usize);
                }
            }
        }
        let step = cmsg_align(hdr.cmsg_len);
        if step == 0 {
            break;
        }
        off += step;
    }
    None
}
use crate::transport::{TransportConfig, TransportCounters, TransportKind, UdpTransport};
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::size_of;
use std::sync::atomic::{AtomicU32, Ordering};

/// Low-level mapped Linux `io_uring` instance owning SQ/CQ/SQE memory mappings and ring fd.
pub struct RawIoUring {
    ring_fd: c_int,
    sqpoll: bool,
    sq_ring_ptr: *mut u8,
    sq_ring_sz: usize,
    cq_ring_ptr: *mut u8,
    cq_ring_sz: usize,
    single_mmap: bool,
    sqes_ptr: *mut IoUringSqe,
    sqes_sz: usize,
    // Ring offsets
    sq_head_off: usize,
    sq_tail_off: usize,
    sq_mask: u32,
    sq_flags_off: usize,
    sq_array_off: usize,
    cq_head_off: usize,
    cq_tail_off: usize,
    cq_mask: u32,
    cqes_off: usize,
    // Cached local SQ tail to minimize atomic reads
    local_sq_tail: u32,
    registered_buffers: bool,
    registered_files: bool,
}

unsafe impl Send for RawIoUring {}

impl RawIoUring {
    pub fn new(entries: u32, sqpoll: bool) -> io::Result<Self> {
        let entries = entries.next_power_of_two().max(64);
        let mut params = IoUringParams::default();
        if sqpoll {
            params.flags = IORING_SETUP_SQPOLL;
            params.sq_thread_idle = 2000;
        } else {
            params.flags = IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_DEFER_TASKRUN;
        }

        let mut ring_fd = unsafe { io_uring_setup(entries, &mut params) };
        if ring_fd < 0 && !sqpoll {
            // Graceful fallback on older kernels without SINGLE_ISSUER | DEFER_TASKRUN
            params = IoUringParams::default();
            ring_fd = unsafe { io_uring_setup(entries, &mut params) };
        }
        if ring_fd < 0 {
            return Err(io::Error::last_os_error());
        }

        let sq_ring_sz =
            params.sq_off.array as usize + (params.sq_entries as usize) * size_of::<u32>();
        let cq_ring_sz =
            params.cq_off.cqes as usize + (params.cq_entries as usize) * size_of::<IoUringCqe>();
        let single_mmap = (params.features & IORING_FEAT_SINGLE_MMAP) != 0;
        let sq_map_sz = if single_mmap {
            sq_ring_sz.max(cq_ring_sz)
        } else {
            sq_ring_sz
        };

        let sq_ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                sq_map_sz,
                PROT_READ | PROT_WRITE,
                MAP_SHARED | MAP_POPULATE,
                ring_fd,
                IORING_OFF_SQ_RING,
            )
        };
        if sq_ptr == MAP_FAILED {
            let err = io::Error::last_os_error();
            unsafe { close(ring_fd) };
            return Err(err);
        }

        let cq_ptr = if single_mmap {
            sq_ptr
        } else {
            let p = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    cq_ring_sz,
                    PROT_READ | PROT_WRITE,
                    MAP_SHARED | MAP_POPULATE,
                    ring_fd,
                    IORING_OFF_CQ_RING,
                )
            };
            if p == MAP_FAILED {
                let err = io::Error::last_os_error();
                unsafe {
                    munmap(sq_ptr, sq_map_sz);
                    close(ring_fd);
                }
                return Err(err);
            }
            p
        };

        let sqes_sz = (params.sq_entries as usize) * size_of::<IoUringSqe>();
        let sqes_ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                sqes_sz,
                PROT_READ | PROT_WRITE,
                MAP_SHARED | MAP_POPULATE,
                ring_fd,
                IORING_OFF_SQES,
            )
        };
        if sqes_ptr == MAP_FAILED {
            let err = io::Error::last_os_error();
            unsafe {
                if !single_mmap {
                    munmap(cq_ptr, cq_ring_sz);
                }
                munmap(sq_ptr, sq_map_sz);
                close(ring_fd);
            }
            return Err(err);
        }

        let sq_ring_ptr = sq_ptr.cast::<u8>();
        let cq_ring_ptr = cq_ptr.cast::<u8>();
        let sq_mask = unsafe { *(sq_ring_ptr.add(params.sq_off.ring_mask as usize).cast::<u32>()) };
        let cq_mask = unsafe { *(cq_ring_ptr.add(params.cq_off.ring_mask as usize).cast::<u32>()) };

        // Pre-populate identity mapping in SQ indirection array once (`sq_array[i] = i`).
        let sq_array_ptr = unsafe { sq_ring_ptr.add(params.sq_off.array as usize).cast::<u32>() };
        for i in 0..params.sq_entries {
            unsafe { sq_array_ptr.add(i as usize).write(i) };
        }

        Ok(Self {
            ring_fd,
            sqpoll,
            sq_ring_ptr,
            sq_ring_sz: sq_map_sz,
            cq_ring_ptr,
            cq_ring_sz,
            single_mmap,
            sqes_ptr: sqes_ptr.cast::<IoUringSqe>(),
            sqes_sz,
            sq_head_off: params.sq_off.head as usize,
            sq_tail_off: params.sq_off.tail as usize,
            sq_mask,
            sq_flags_off: params.sq_off.flags as usize,
            sq_array_off: params.sq_off.array as usize,
            cq_head_off: params.cq_off.head as usize,
            cq_tail_off: params.cq_off.tail as usize,
            cq_mask,
            cqes_off: params.cq_off.cqes as usize,
            local_sq_tail: 0,
            registered_buffers: false,
            registered_files: false,
        })
    }

    pub fn register_buffers(&mut self, iovs: &[IoVec]) -> io::Result<()> {
        let rc = unsafe {
            io_uring_register(
                self.ring_fd,
                IORING_REGISTER_BUFFERS,
                iovs.as_ptr().cast(),
                iovs.len() as u32,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        self.registered_buffers = true;
        Ok(())
    }

    pub fn register_files(&mut self, fds: &[c_int]) -> io::Result<()> {
        let rc = unsafe {
            io_uring_register(
                self.ring_fd,
                IORING_REGISTER_FILES,
                fds.as_ptr().cast(),
                fds.len() as u32,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        self.registered_files = true;
        Ok(())
    }

    #[inline]
    fn sq_head(&self) -> &AtomicU32 {
        unsafe { &*(self.sq_ring_ptr.add(self.sq_head_off).cast::<AtomicU32>()) }
    }

    #[inline]
    fn sq_tail(&self) -> &AtomicU32 {
        unsafe { &*(self.sq_ring_ptr.add(self.sq_tail_off).cast::<AtomicU32>()) }
    }

    #[inline]
    fn sq_flags(&self) -> &AtomicU32 {
        unsafe { &*(self.sq_ring_ptr.add(self.sq_flags_off).cast::<AtomicU32>()) }
    }

    #[inline]
    fn cq_head(&self) -> &AtomicU32 {
        unsafe { &*(self.cq_ring_ptr.add(self.cq_head_off).cast::<AtomicU32>()) }
    }

    #[inline]
    fn cq_tail(&self) -> &AtomicU32 {
        unsafe { &*(self.cq_ring_ptr.add(self.cq_tail_off).cast::<AtomicU32>()) }
    }

    #[inline]
    pub fn push_sqe(&mut self, sqe: IoUringSqe) -> bool {
        let head = self.sq_head().load(Ordering::Acquire);
        let cap = self.sq_mask + 1;
        if self.local_sq_tail.wrapping_sub(head) >= cap {
            return false;
        }
        let idx = (self.local_sq_tail & self.sq_mask) as usize;
        unsafe {
            self.sqes_ptr.add(idx).write(sqe);
            let sq_array = self.sq_ring_ptr.add(self.sq_array_off).cast::<u32>();
            sq_array.add(idx).write(idx as u32);
        }
        self.local_sq_tail = self.local_sq_tail.wrapping_add(1);
        true
    }

    /// Commits queued SQEs to the kernel and waits for `min_complete` CQEs.
    /// Returns the number of `io_uring_enter` syscalls actually executed (0 in warm `SQPOLL`!).
    pub fn submit_and_wait(&mut self, to_submit: u32, min_complete: u32) -> io::Result<u64> {
        // Publish SQ tail with Release ordering so kernel sees all written SQEs.
        self.sq_tail().store(self.local_sq_tail, Ordering::Release);

        let mut syscalls = 0u64;
        if self.sqpoll {
            // In SQPOLL mode, check if kernel poll thread went to sleep and needs a wakeup.
            if (self.sq_flags().load(Ordering::Acquire) & IORING_SQ_NEED_WAKEUP) != 0 {
                syscalls += 1;
                loop {
                    let rc = unsafe {
                        io_uring_enter(self.ring_fd, to_submit, 0, IORING_ENTER_SQ_WAKEUP)
                    };
                    if rc >= 0 {
                        break;
                    }
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(EINTR) {
                        continue;
                    }
                    return Err(err);
                }
            }
            // Spin-wait briefly for SQPOLL thread to post CQEs (zero syscalls!).
            let mut spins = 0u32;
            while self.cq_ready() < min_complete {
                spins += 1;
                if spins < 200_000 {
                    std::hint::spin_loop();
                } else {
                    // Fallback kernel wait if SQPOLL stalled
                    syscalls += 1;
                    let rc = unsafe {
                        io_uring_enter(self.ring_fd, 0, min_complete, IORING_ENTER_GETEVENTS)
                    };
                    if rc < 0 {
                        let err = io::Error::last_os_error();
                        if err.raw_os_error() == Some(EINTR) {
                            continue;
                        }
                        return Err(err);
                    }
                }
            }
            return Ok(syscalls);
        }

        // Standard SINGLE_ISSUER | DEFER_TASKRUN mode: 1 single io_uring_enter submits & reaps!
        let mut remaining_submit = to_submit;
        while self.cq_ready() < min_complete || remaining_submit > 0 {
            let need = min_complete.saturating_sub(self.cq_ready());
            let flags = if need > 0 { IORING_ENTER_GETEVENTS } else { 0 };
            syscalls += 1;
            let rc = unsafe { io_uring_enter(self.ring_fd, remaining_submit, need, flags) };
            if rc >= 0 {
                remaining_submit = remaining_submit.saturating_sub(rc as u32);
                if need == 0 && remaining_submit == 0 {
                    break;
                }
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(err);
            }
        }
        Ok(syscalls)
    }

    #[inline]
    pub fn cq_ready(&self) -> u32 {
        let tail = self.cq_tail().load(Ordering::Acquire);
        let head = self.cq_head().load(Ordering::Relaxed);
        tail.wrapping_sub(head)
    }

    #[inline]
    pub fn pop_cqe(&mut self) -> Option<IoUringCqe> {
        let head = self.cq_head().load(Ordering::Relaxed);
        let tail = self.cq_tail().load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let idx = (head & self.cq_mask) as usize;
        let cqe = unsafe {
            let base = self.cq_ring_ptr.add(self.cqes_off).cast::<IoUringCqe>();
            base.add(idx).read()
        };
        self.cq_head().store(head.wrapping_add(1), Ordering::Release);
        Some(cqe)
    }
}

impl Drop for RawIoUring {
    fn drop(&mut self) {
        unsafe {
            if self.registered_buffers {
                let _ = io_uring_register(
                    self.ring_fd,
                    IORING_UNREGISTER_BUFFERS,
                    std::ptr::null(),
                    0,
                );
            }
            if self.registered_files {
                let _ = io_uring_register(
                    self.ring_fd,
                    IORING_UNREGISTER_FILES,
                    std::ptr::null(),
                    0,
                );
            }
            munmap(self.sqes_ptr.cast::<c_void>(), self.sqes_sz);
            if !self.single_mmap {
                munmap(self.cq_ring_ptr.cast::<c_void>(), self.cq_ring_sz);
            }
            munmap(self.sq_ring_ptr.cast::<c_void>(), self.sq_ring_sz);
            close(self.ring_fd);
        }
    }
}

/// High-throughput Linux `io_uring` UDP transport with pre-registered fixed slabs, fixed file table,
/// and optional `UDP_SEGMENT` (GSO) + `UDP_GRO` super-datagram coalescing.
pub struct IoUringTransport {
    fd: c_int,
    /// False for an adopted socket (see `adopt`): drop leaves it open.
    owns_fd: bool,
    local: PeerAddrV4,
    sqpoll: bool,
    use_gso_gro: bool,
    /// Receive through the GRO path: own sockets with GSO/GRO, or adopted ones whose owner enabled GRO.
    gro_rx: bool,
    max_batch: usize,
    ring: RawIoUring,
    /// Pre-registered fixed buffer slab pinned in kernel memory via `IORING_REGISTER_BUFFERS`.
    fixed_slab: PacketSlab,
    /// Pinned descriptor arrays (never reallocated after init).
    tx_msgs: Box<[MsgHdr]>,
    tx_iovs: Box<[IoVec]>,
    tx_addrs: Box<[SockAddrIn]>,
    tx_cmsgs: Box<[[u8; URING_CMSG_BUF_LEN]]>,
    rx_msgs: Box<[MsgHdr]>,
    rx_iovs: Box<[IoVec]>,
    rx_addrs: Box<[SockAddrIn]>,
    // Optional GRO receive slab + spill buffer
    gro_slab: Option<PacketSlab>,
    gro_cmsgs: Box<[[u8; URING_CMSG_BUF_LEN]]>,
    rx_spill_slab: Option<PacketSlab>,
    rx_spill_meta: Vec<PacketMeta>,
    rx_spill_head: usize,
    rx_spill_tail: usize,
    counters: TransportCounters,
}

unsafe impl Send for IoUringTransport {}

impl IoUringTransport {
    pub fn bind(cfg: TransportConfig, sqpoll: bool, use_gso_gro: bool) -> io::Result<Self> {
        let (fd, port) = create_udp_socket(
            cfg.bind_addr.ip_host_order,
            cfg.bind_addr.port,
            cfg.reuse_port,
            use_gso_gro,
            cfg.socket_buf_bytes as c_int,
        )?;
        let local = PeerAddrV4 { ip_host_order: cfg.bind_addr.ip_host_order, port, _pad: 0 };
        Self::on_fd(fd, local, cfg, sqpoll, use_gso_gro, true).inspect_err(|_| unsafe {
            close(fd);
        })
    }

    /// Runs on an existing non-blocking UDP socket the caller keeps owning: no socket option changes,
    /// and drop tears down only the ring (the registered-file reference goes with it), never the socket.
    pub fn adopt(fd: c_int, cfg: TransportConfig, use_gso_gro: bool) -> io::Result<Self> {
        let local = socket_local_addr(fd)?;
        Self::on_fd(fd, local, cfg, false, use_gso_gro, false)
    }

    fn on_fd(fd: c_int, local: PeerAddrV4, cfg: TransportConfig, sqpoll: bool, use_gso_gro: bool, owns_fd: bool) -> io::Result<Self> {
        let max_batch = cfg.max_batch.max(1);
        let ring_entries = (max_batch as u32 * 2).next_power_of_two().max(128);
        let mut ring = RawIoUring::new(ring_entries, sqpoll)?;

        // Pre-allocate and kernel-register a contiguous page-aligned fixed buffer slab.
        let fixed_slab = PacketSlab::new(max_batch * 2, cfg.max_packet_size);
        let reg_iov = [fixed_slab.as_iovec()];
        ring.register_buffers(&reg_iov)?;
        ring.register_files(&[fd])?;

        let (gro_slab, rx_spill_slab, rx_spill_meta) = if use_gso_gro {
            let spill_cap = max_batch.max(UDP_MAX_SEGMENTS * URING_GRO_SLOTS);
            (
                Some(PacketSlab::new(URING_GRO_SLOTS, URING_GRO_BUF_SIZE)),
                Some(PacketSlab::new(spill_cap, cfg.max_packet_size)),
                vec![PacketMeta::default(); spill_cap],
            )
        } else {
            (None, None, Vec::new())
        };

        Ok(Self {
            fd,
            owns_fd,
            local,
            sqpoll,
            use_gso_gro,
            gro_rx: use_gso_gro && (owns_fd || socket_gro_enabled(fd)),
            max_batch,
            ring,
            fixed_slab,
            tx_msgs: vec![MsgHdr::default(); max_batch].into_boxed_slice(),
            tx_iovs: vec![IoVec::default(); max_batch].into_boxed_slice(),
            tx_addrs: vec![SockAddrIn::default(); max_batch].into_boxed_slice(),
            tx_cmsgs: vec![[0u8; URING_CMSG_BUF_LEN]; max_batch].into_boxed_slice(),
            rx_msgs: vec![MsgHdr::default(); max_batch].into_boxed_slice(),
            rx_iovs: vec![IoVec::default(); max_batch].into_boxed_slice(),
            rx_addrs: vec![SockAddrIn::default(); max_batch].into_boxed_slice(),
            gro_slab,
            gro_cmsgs: vec![[0u8; URING_CMSG_BUF_LEN]; URING_GRO_SLOTS].into_boxed_slice(),
            rx_spill_slab,
            rx_spill_meta,
            rx_spill_head: 0,
            rx_spill_tail: 0,
            counters: TransportCounters::default(),
        })
    }

    pub fn raw_fd(&self) -> c_int {
        self.fd
    }

    /// Returns a mutable reference to the kernel-registered fixed TX slot `idx` for zero-copy construction.
    #[inline]
    pub fn fixed_tx_slot_mut(&mut self, idx: usize) -> &mut [u8] {
        debug_assert!(idx < self.max_batch);
        self.fixed_slab.slot_mut(idx)
    }

    fn send_batch_gso(&mut self, batch: &PacketBatch) -> io::Result<usize> {
        let total = batch.len();
        if total == 0 {
            return Ok(0);
        }
        let meta = batch.meta();
        let mut sent_total = 0usize;
        let mut offset = 0usize;

        while offset < total {
            let chunk_end = (offset + self.max_batch).min(total);
            let mut sqe_count = 0usize;
            let mut iov_cursor = 0usize;
            let mut pkt_counts = [0usize; 256];
            let mut i = offset;

            while i < chunk_end && sqe_count < self.max_batch {
                let peer = meta[i].peer;
                let seg_len = meta[i].len as usize;
                let mut run = 1usize;
                let mut run_bytes = seg_len;
                if seg_len > 0 {
                    while i + run < chunk_end && run < UDP_MAX_SEGMENTS {
                        let next_m = meta[i + run];
                        let next_len = next_m.len as usize;
                        if next_m.peer != peer || next_len == 0 || next_len > seg_len {
                            break;
                        }
                        if run_bytes + next_len > UDP_MAX_GSO_BYTES {
                            break;
                        }
                        run_bytes += next_len;
                        run += 1;
                        if next_len < seg_len {
                            break;
                        }
                    }
                }

                let iov_start = iov_cursor;
                for k in 0..run {
                    let (_, data) = batch.packet(i + k);
                    self.tx_iovs[iov_cursor] = IoVec {
                        iov_base: data.as_ptr() as *mut _,
                        iov_len: data.len(),
                    };
                    iov_cursor += 1;
                }
                self.tx_addrs[sqe_count] = peer.to_sockaddr_in();

                let (ctrl_ptr, ctrl_len) = if run >= 2 {
                    let len = write_gso_cmsg(&mut self.tx_cmsgs[sqe_count], seg_len as u16);
                    self.counters.tx_gso_bursts += 1;
                    (self.tx_cmsgs[sqe_count].as_mut_ptr().cast(), len)
                } else {
                    (std::ptr::null_mut(), 0)
                };

                self.tx_msgs[sqe_count] = MsgHdr {
                    msg_name: (&mut self.tx_addrs[sqe_count] as *mut SockAddrIn).cast(),
                    msg_namelen: size_of::<SockAddrIn>() as u32,
                    msg_iov: unsafe { self.tx_iovs.as_mut_ptr().add(iov_start) },
                    msg_iovlen: run,
                    msg_control: ctrl_ptr,
                    msg_controllen: ctrl_len,
                    ..Default::default()
                };

                let sqe = IoUringSqe {
                    opcode: IORING_OP_SENDMSG,
                    flags: IOSQE_FIXED_FILE,
                    fd: 0,
                    addr: (&self.tx_msgs[sqe_count] as *const MsgHdr) as u64,
                    len: 1,
                    op_flags: MSG_DONTWAIT as u32,
                    user_data: sqe_count as u64,
                    ..Default::default()
                };
                assert!(self.ring.push_sqe(sqe), "io_uring SQ overflow on GSO TX");
                pkt_counts[sqe_count] = run;
                sqe_count += 1;
                i += run;
            }

            let syscalls = self.ring.submit_and_wait(sqe_count as u32, sqe_count as u32)?;
            self.counters.tx_syscalls += syscalls;

            for _ in 0..sqe_count {
                let cqe = self.ring.pop_cqe().expect("expected GSO TX CQE");
                let idx = cqe.user_data as usize;
                if cqe.res >= 0 {
                    let pkts = pkt_counts[idx];
                    self.counters.tx_packets += pkts as u64;
                    self.counters.tx_bytes += cqe.res as u64;
                    sent_total += pkts;
                } else if -cqe.res == EAGAIN {
                    self.counters.would_block += 1;
                } else {
                    return Err(io::Error::from_raw_os_error(-cqe.res));
                }
            }
            offset = i;
        }
        Ok(sent_total)
    }

    fn recv_batch_gro(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
        batch.clear();
        let cap = max_packets.min(batch.capacity());
        if cap == 0 {
            return Ok(0);
        }

        while self.rx_spill_head < self.rx_spill_tail && batch.len() < cap {
            let idx = self.rx_spill_head;
            let meta = self.rx_spill_meta[idx];
            if let Some(ref spill) = self.rx_spill_slab {
                let _ = batch.push(meta.peer, &spill.slot(idx)[..meta.len as usize]);
            }
            self.rx_spill_head += 1;
        }
        if self.rx_spill_head == self.rx_spill_tail {
            self.rx_spill_head = 0;
            self.rx_spill_tail = 0;
        }
        if batch.len() >= cap {
            return Ok(batch.len());
        }

        let Some(ref mut gro_slab) = self.gro_slab else {
            return Ok(batch.len());
        };

        let slots = URING_GRO_SLOTS.min(cap).min(self.max_batch);
        for i in 0..slots {
            self.rx_addrs[i] = SockAddrIn::default();
            self.rx_iovs[i] = IoVec {
                iov_base: gro_slab.slot_ptr(i).cast(),
                iov_len: URING_GRO_BUF_SIZE,
            };
            self.rx_msgs[i] = MsgHdr {
                msg_name: (&mut self.rx_addrs[i] as *mut SockAddrIn).cast(),
                msg_namelen: size_of::<SockAddrIn>() as u32,
                msg_iov: &mut self.rx_iovs[i] as *mut IoVec,
                msg_iovlen: 1,
                msg_control: self.gro_cmsgs[i].as_mut_ptr().cast(),
                msg_controllen: URING_CMSG_BUF_LEN,
                ..Default::default()
            };
            let sqe = IoUringSqe {
                opcode: IORING_OP_RECVMSG,
                flags: IOSQE_FIXED_FILE,
                fd: 0,
                addr: (&mut self.rx_msgs[i] as *mut MsgHdr) as u64,
                len: 1,
                op_flags: MSG_DONTWAIT as u32,
                user_data: i as u64,
                ..Default::default()
            };
            assert!(self.ring.push_sqe(sqe), "io_uring SQ overflow on GRO RX");
        }

        let syscalls = self.ring.submit_and_wait(slots as u32, slots as u32)?;
        self.counters.rx_syscalls += syscalls;

        let mut cqe_res = [(-EAGAIN, 0usize); URING_GRO_SLOTS];
        for _ in 0..slots {
            let cqe = self.ring.pop_cqe().expect("expected GRO RX CQE");
            let idx = cqe.user_data as usize;
            if idx < URING_GRO_SLOTS {
                cqe_res[idx] = (cqe.res, idx);
            }
        }

        for &(res, i) in &cqe_res[..slots] {
            if res < 0 {
                if -res == EAGAIN {
                    self.counters.would_block += 1;
                    continue;
                }
                return Err(io::Error::from_raw_os_error(-res));
            }
            let total_len = res as usize;
            let peer = PeerAddrV4::from_sockaddr_in(&self.rx_addrs[i]);
            let gro_seg = parse_uring_gro_size(&self.rx_msgs[i]);
            let raw = &gro_slab.slot(i)[..total_len];

            if let Some(seg_size) = gro_seg.filter(|&s| s > 0 && s < total_len) {
                self.counters.rx_gro_bursts += 1;
                let mut off = 0usize;
                while off < total_len {
                    let end = (off + seg_size).min(total_len);
                    let pkt = &raw[off..end];
                    self.counters.rx_packets += 1;
                    self.counters.rx_bytes += pkt.len() as u64;
                    if batch.len() < cap {
                        let _ = batch.push(peer, pkt);
                    } else if let Some(ref mut spill) = self.rx_spill_slab {
                        if self.rx_spill_tail < spill.slot_count() {
                            let sidx = self.rx_spill_tail;
                            spill.slot_mut(sidx)[..pkt.len()].copy_from_slice(pkt);
                            self.rx_spill_meta[sidx] = PacketMeta {
                                peer,
                                len: pkt.len() as u16,
                                flags: 0,
                                _pad: 0,
                            };
                            self.rx_spill_tail += 1;
                        }
                    }
                    off = end;
                }
            } else {
                self.counters.rx_packets += 1;
                self.counters.rx_bytes += total_len as u64;
                if batch.len() < cap {
                    let _ = batch.push(peer, raw);
                } else if let Some(ref mut spill) = self.rx_spill_slab {
                    if self.rx_spill_tail < spill.slot_count() {
                        let sidx = self.rx_spill_tail;
                        spill.slot_mut(sidx)[..total_len].copy_from_slice(raw);
                        self.rx_spill_meta[sidx] = PacketMeta {
                            peer,
                            len: total_len as u16,
                            flags: 0,
                            _pad: 0,
                        };
                        self.rx_spill_tail += 1;
                    }
                }
            }
        }

        Ok(batch.len())
    }
}

impl Drop for IoUringTransport {
    fn drop(&mut self) {
        if self.owns_fd && self.fd >= 0 {
            unsafe { close(self.fd) };
            self.fd = -1;
        }
    }
}

impl UdpTransport for IoUringTransport {
    fn kind(&self) -> TransportKind {
        if self.sqpoll {
            TransportKind::IoUringSqpoll
        } else if self.use_gso_gro {
            TransportKind::IoUringGsoGro
        } else {
            TransportKind::IoUring
        }
    }

    fn local_addr(&self) -> PeerAddrV4 {
        self.local
    }

    fn counters(&self) -> TransportCounters {
        self.counters
    }

    fn reset_counters(&mut self) {
        self.counters = TransportCounters::default();
    }

    fn send_batch(&mut self, batch: &PacketBatch) -> io::Result<usize> {
        if self.use_gso_gro {
            return self.send_batch_gso(batch);
        }
        let total = batch.len();
        if total == 0 {
            return Ok(0);
        }
        let mut sent_total = 0usize;
        let mut offset = 0usize;

        while offset < total {
            let chunk = (total - offset).min(self.max_batch);
            for i in 0..chunk {
                let (peer, data) = batch.packet(offset + i);
                // Direct pointer to caller's page-aligned `PacketBatch` slab (zero extra copy!)
                self.tx_addrs[i] = peer.to_sockaddr_in();
                self.tx_iovs[i] = IoVec {
                    iov_base: data.as_ptr() as *mut _,
                    iov_len: data.len(),
                };
                self.tx_msgs[i] = MsgHdr {
                    msg_name: (&mut self.tx_addrs[i] as *mut SockAddrIn).cast(),
                    msg_namelen: size_of::<SockAddrIn>() as u32,
                    msg_iov: &mut self.tx_iovs[i] as *mut IoVec,
                    msg_iovlen: 1,
                    ..Default::default()
                };
                let sqe = IoUringSqe {
                    opcode: IORING_OP_SENDMSG,
                    flags: IOSQE_FIXED_FILE,
                    fd: 0, // fixed file index 0
                    addr: (&self.tx_msgs[i] as *const MsgHdr) as u64,
                    len: 1,
                    op_flags: MSG_DONTWAIT as u32,
                    user_data: i as u64,
                    ..Default::default()
                };
                assert!(self.ring.push_sqe(sqe), "io_uring SQ overflow on TX");
            }

            let syscalls = self.ring.submit_and_wait(chunk as u32, chunk as u32)?;
            self.counters.tx_syscalls += syscalls;

            let mut chunk_ok = 0usize;
            for _ in 0..chunk {
                let cqe = self.ring.pop_cqe().expect("expected TX CQE");
                if cqe.res >= 0 {
                    chunk_ok += 1;
                    self.counters.tx_packets += 1;
                    self.counters.tx_bytes += cqe.res as u64;
                } else if -cqe.res == EAGAIN {
                    self.counters.would_block += 1;
                } else {
                    return Err(io::Error::from_raw_os_error(-cqe.res));
                }
            }
            sent_total += chunk_ok;
            offset += chunk;
            if chunk_ok < chunk {
                break;
            }
        }

        Ok(sent_total)
    }

    fn recv_batch(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
        if self.gro_rx {
            return self.recv_batch_gro(batch, max_packets);
        }
        batch.clear();
        let cap = max_packets.min(batch.capacity()).min(self.max_batch);
        if cap == 0 {
            return Ok(0);
        }
        let stride = batch.max_packet_size();

        for i in 0..cap {
            self.rx_addrs[i] = SockAddrIn::default();
            self.rx_iovs[i] = IoVec {
                iov_base: batch.slab_mut().slot_ptr(i).cast(),
                iov_len: stride,
            };
            self.rx_msgs[i] = MsgHdr {
                msg_name: (&mut self.rx_addrs[i] as *mut SockAddrIn).cast(),
                msg_namelen: size_of::<SockAddrIn>() as u32,
                msg_iov: &mut self.rx_iovs[i] as *mut IoVec,
                msg_iovlen: 1,
                ..Default::default()
            };
            let sqe = IoUringSqe {
                opcode: IORING_OP_RECVMSG,
                flags: IOSQE_FIXED_FILE,
                fd: 0,
                addr: (&mut self.rx_msgs[i] as *mut MsgHdr) as u64,
                len: 1,
                op_flags: MSG_DONTWAIT as u32,
                user_data: i as u64,
                ..Default::default()
            };
            assert!(self.ring.push_sqe(sqe), "io_uring SQ overflow on RX");
        }

        let syscalls = self.ring.submit_and_wait(cap as u32, cap as u32)?;
        self.counters.rx_syscalls += syscalls;

        let mut received = 0usize;
        // Track filled slot indices cleanly; with contiguous non-blocking loopback drain,
        // completions may return in submission order, and any trailing -EAGAIN leaves empty slots.
        let mut results = [(0usize, 0i32); 256];
        let cap_clamped = cap.min(results.len());
        for k in 0..cap {
            let cqe = self.ring.pop_cqe().expect("expected RX CQE");
            let idx = cqe.user_data as usize;
            if k < cap_clamped {
                results[k] = (idx, cqe.res);
            }
            if cqe.res >= 0 {
                self.counters.rx_packets += 1;
                self.counters.rx_bytes += cqe.res as u64;
                let peer = PeerAddrV4::from_sockaddr_in(&self.rx_addrs[idx]);
                batch.meta_all_mut()[idx] = PacketMeta {
                    peer,
                    len: cqe.res as u16,
                    flags: 0,
                    _pad: 0,
                };
                received += 1;
            } else if -cqe.res == EAGAIN {
                self.counters.would_block += 1;
                batch.meta_all_mut()[idx] = PacketMeta::default();
            } else {
                return Err(io::Error::from_raw_os_error(-cqe.res));
            }
        }

        // Compact if there were any gaps (e.g., partial batch drain with EAGAIN).
        if received < cap && received > 0 {
            let mut write = 0usize;
            for read in 0..cap {
                let m = batch.meta_all_mut()[read];
                if m.len > 0 {
                    if write != read {
                        let len = m.len as usize;
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                batch.slab().slot_ptr(read),
                                batch.slab_mut().slot_ptr(write),
                                len,
                            );
                        }
                        batch.meta_all_mut()[write] = m;
                    }
                    write += 1;
                }
            }
            debug_assert_eq!(write, received);
        }

        batch.set_len(received);
        Ok(received)
    }
}

/// Fused single-ring dual-socket `io_uring` engine (TX fd = fixed slot 0, RX fd = fixed slot 1).
/// Demonstrates submitting BOTH TX and RX batches in ONE `io_uring_enter` syscall (or 0 under `SQPOLL`),
/// matching a full server tick that drains inbound packets and flushes outbound replication in one kernel crossing!
pub struct FusedIoUringPair {
    tx_fd: c_int,
    rx_fd: c_int,
    pub tx_addr: PeerAddrV4,
    pub rx_addr: PeerAddrV4,
    sqpoll: bool,
    use_gso_gro: bool,
    max_batch: usize,
    ring: RawIoUring,
    /// Keeps kernel-registered fixed buffer slab pinned for the lifetime of `ring`.
    _fixed_slab: PacketSlab,
    tx_msgs: Box<[MsgHdr]>,
    tx_iovs: Box<[IoVec]>,
    tx_addrs: Box<[SockAddrIn]>,
    tx_cmsg: [u8; URING_CMSG_BUF_LEN],
    rx_msgs: Box<[MsgHdr]>,
    rx_iovs: Box<[IoVec]>,
    rx_addrs: Box<[SockAddrIn]>,
    rx_gro_slab: Option<PacketSlab>,
    rx_gro_cmsg: [u8; URING_CMSG_BUF_LEN],
    pub counters: TransportCounters,
}

unsafe impl Send for FusedIoUringPair {}

impl FusedIoUringPair {
    pub fn new(cfg: TransportConfig, sqpoll: bool, use_gso_gro: bool) -> io::Result<Self> {
        let max_batch = cfg.max_batch.max(1);
        let (tx_fd, tx_port) = create_udp_socket(
            cfg.bind_addr.ip_host_order,
            0,
            cfg.reuse_port,
            false,
            cfg.socket_buf_bytes as c_int,
        )?;
        let (rx_fd, rx_port) = match create_udp_socket(
            cfg.bind_addr.ip_host_order,
            0,
            cfg.reuse_port,
            use_gso_gro,
            cfg.socket_buf_bytes as c_int,
        ) {
            Ok(v) => v,
            Err(e) => {
                unsafe { close(tx_fd) };
                return Err(e);
            }
        };

        let entries = (max_batch as u32 * 4).next_power_of_two().max(256);
        let mut ring = match RawIoUring::new(entries, sqpoll) {
            Ok(r) => r,
            Err(e) => {
                unsafe {
                    close(tx_fd);
                    close(rx_fd);
                }
                return Err(e);
            }
        };

        let fixed_slab = PacketSlab::new(max_batch * 2, cfg.max_packet_size);
        let reg_iov = [fixed_slab.as_iovec()];
        ring.register_buffers(&reg_iov)?;
        ring.register_files(&[tx_fd, rx_fd])?;

        Ok(Self {
            tx_fd,
            rx_fd,
            tx_addr: PeerAddrV4 {
                ip_host_order: cfg.bind_addr.ip_host_order,
                port: tx_port,
                _pad: 0,
            },
            rx_addr: PeerAddrV4 {
                ip_host_order: cfg.bind_addr.ip_host_order,
                port: rx_port,
                _pad: 0,
            },
            sqpoll,
            use_gso_gro,
            max_batch,
            ring,
            _fixed_slab: fixed_slab,
            tx_msgs: vec![MsgHdr::default(); max_batch].into_boxed_slice(),
            tx_iovs: vec![IoVec::default(); max_batch].into_boxed_slice(),
            tx_addrs: vec![SockAddrIn::default(); max_batch].into_boxed_slice(),
            tx_cmsg: [0u8; URING_CMSG_BUF_LEN],
            rx_msgs: vec![MsgHdr::default(); max_batch].into_boxed_slice(),
            rx_iovs: vec![IoVec::default(); max_batch].into_boxed_slice(),
            rx_addrs: vec![SockAddrIn::default(); max_batch].into_boxed_slice(),
            rx_gro_slab: if use_gso_gro {
                Some(PacketSlab::new(1, URING_GRO_BUF_SIZE))
            } else {
                None
            },
            rx_gro_cmsg: [0u8; URING_CMSG_BUF_LEN],
            counters: TransportCounters::default(),
        })
    }

    pub fn kind_name(&self) -> &'static str {
        match (self.use_gso_gro, self.sqpoll) {
            (true, true) => "io_uring_fused_gso_sqpoll",
            (true, false) => "io_uring_fused_gso_defer",
            (false, true) => "io_uring_fused_sqpoll",
            (false, false) => "io_uring_fused_defer",
        }
    }

    /// Sends `tx_batch` from `tx_fd` and receives `rx_batch` on `rx_fd` in ONE single `io_uring_enter`
    /// syscall (or 0 syscalls under `SQPOLL`). When `use_gso_gro` is true, submits 1 GSO `SENDMSG`
    /// + 1 GRO `RECVMSG` (2 SQEs total for up to 64 packets -> 1 syscall + 1 sk_buff!).
    pub fn exchange_batch(
        &mut self,
        tx_batch: &PacketBatch,
        rx_batch: &mut PacketBatch,
    ) -> io::Result<(usize, usize)> {
        if self.use_gso_gro {
            return self.exchange_batch_gso_gro(tx_batch, rx_batch);
        }
        let n = tx_batch.len().min(self.max_batch).min(rx_batch.capacity());
        if n == 0 {
            rx_batch.clear();
            return Ok((0, 0));
        }
        rx_batch.clear();
        let stride = rx_batch.max_packet_size();

        // Enqueue `n` TX SENDMSG SQEs first (fixed file 0), then `n` RX RECVMSG SQEs (fixed file 1).
        for i in 0..n {
            let (peer, data) = tx_batch.packet(i);
            self.tx_addrs[i] = peer.to_sockaddr_in();
            self.tx_iovs[i] = IoVec {
                iov_base: data.as_ptr() as *mut _,
                iov_len: data.len(),
            };
            self.tx_msgs[i] = MsgHdr {
                msg_name: (&mut self.tx_addrs[i] as *mut SockAddrIn).cast(),
                msg_namelen: size_of::<SockAddrIn>() as u32,
                msg_iov: &mut self.tx_iovs[i] as *mut IoVec,
                msg_iovlen: 1,
                ..Default::default()
            };
            let sqe = IoUringSqe {
                opcode: IORING_OP_SENDMSG,
                flags: IOSQE_FIXED_FILE,
                fd: 0,
                addr: (&self.tx_msgs[i] as *const MsgHdr) as u64,
                len: 1,
                op_flags: MSG_DONTWAIT as u32,
                user_data: i as u64,
                ..Default::default()
            };
            assert!(self.ring.push_sqe(sqe));
        }

        for i in 0..n {
            self.rx_addrs[i] = SockAddrIn::default();
            self.rx_iovs[i] = IoVec {
                iov_base: rx_batch.slab_mut().slot_ptr(i).cast(),
                iov_len: stride,
            };
            self.rx_msgs[i] = MsgHdr {
                msg_name: (&mut self.rx_addrs[i] as *mut SockAddrIn).cast(),
                msg_namelen: size_of::<SockAddrIn>() as u32,
                msg_iov: &mut self.rx_iovs[i] as *mut IoVec,
                msg_iovlen: 1,
                ..Default::default()
            };
            let sqe = IoUringSqe {
                opcode: IORING_OP_RECVMSG,
                flags: IOSQE_FIXED_FILE,
                fd: 1,
                addr: (&mut self.rx_msgs[i] as *mut MsgHdr) as u64,
                len: 1,
                op_flags: MSG_DONTWAIT as u32,
                user_data: (1u64 << 32) | (i as u64),
                ..Default::default()
            };
            assert!(self.ring.push_sqe(sqe));
        }

        let total_ops = (n * 2) as u32;
        let syscalls = self.ring.submit_and_wait(total_ops, total_ops)?;
        self.counters.tx_syscalls += syscalls;

        let mut sent = 0usize;
        let mut received = 0usize;
        for _ in 0..total_ops {
            let cqe = self.ring.pop_cqe().expect("expected fused CQE");
            let is_rx = (cqe.user_data >> 32) != 0;
            let idx = (cqe.user_data & 0xFFFF_FFFF) as usize;
            if is_rx {
                if cqe.res >= 0 {
                    received += 1;
                    self.counters.rx_packets += 1;
                    self.counters.rx_bytes += cqe.res as u64;
                    rx_batch.meta_all_mut()[idx] = PacketMeta {
                        peer: PeerAddrV4::from_sockaddr_in(&self.rx_addrs[idx]),
                        len: cqe.res as u16,
                        flags: 0,
                        _pad: 0,
                    };
                } else if -cqe.res == EAGAIN {
                    self.counters.would_block += 1;
                } else {
                    return Err(io::Error::from_raw_os_error(-cqe.res));
                }
            } else if cqe.res >= 0 {
                sent += 1;
                self.counters.tx_packets += 1;
                self.counters.tx_bytes += cqe.res as u64;
            } else if -cqe.res == EAGAIN {
                self.counters.would_block += 1;
            } else {
                return Err(io::Error::from_raw_os_error(-cqe.res));
            }
        }
        rx_batch.set_len(received);
        Ok((sent, received))
    }

    fn exchange_batch_gso_gro(
        &mut self,
        tx_batch: &PacketBatch,
        rx_batch: &mut PacketBatch,
    ) -> io::Result<(usize, usize)> {
        let n = tx_batch
            .len()
            .min(self.max_batch)
            .min(UDP_MAX_SEGMENTS)
            .min(rx_batch.capacity());
        if n == 0 {
            rx_batch.clear();
            return Ok((0, 0));
        }
        rx_batch.clear();

        let (peer0, data0) = tx_batch.packet(0);
        let seg_len = data0.len();
        for i in 0..n {
            let (_, data) = tx_batch.packet(i);
            self.tx_iovs[i] = IoVec {
                iov_base: data.as_ptr() as *mut _,
                iov_len: data.len(),
            };
        }
        self.tx_addrs[0] = peer0.to_sockaddr_in();
        let ctrl_len = write_gso_cmsg(&mut self.tx_cmsg, seg_len as u16);
        self.tx_msgs[0] = MsgHdr {
            msg_name: (&mut self.tx_addrs[0] as *mut SockAddrIn).cast(),
            msg_namelen: size_of::<SockAddrIn>() as u32,
            msg_iov: self.tx_iovs.as_mut_ptr(),
            msg_iovlen: n,
            msg_control: self.tx_cmsg.as_mut_ptr().cast(),
            msg_controllen: ctrl_len,
            ..Default::default()
        };

        let gro_slab = self
            .rx_gro_slab
            .as_mut()
            .expect("rx_gro_slab initialized when use_gso_gro=true");
        self.rx_addrs[0] = SockAddrIn::default();
        self.rx_iovs[0] = IoVec {
            iov_base: gro_slab.slot_ptr(0).cast(),
            iov_len: URING_GRO_BUF_SIZE,
        };
        self.rx_msgs[0] = MsgHdr {
            msg_name: (&mut self.rx_addrs[0] as *mut SockAddrIn).cast(),
            msg_namelen: size_of::<SockAddrIn>() as u32,
            msg_iov: &mut self.rx_iovs[0] as *mut IoVec,
            msg_iovlen: 1,
            msg_control: self.rx_gro_cmsg.as_mut_ptr().cast(),
            msg_controllen: URING_CMSG_BUF_LEN,
            ..Default::default()
        };

        // Submit BOTH GSO TX and GRO RX in ONE single io_uring_enter (2 SQEs total for `n` packets!)
        assert!(self.ring.push_sqe(IoUringSqe {
            opcode: IORING_OP_SENDMSG,
            flags: IOSQE_FIXED_FILE,
            fd: 0,
            addr: (&self.tx_msgs[0] as *const MsgHdr) as u64,
            len: 1,
            op_flags: MSG_DONTWAIT as u32,
            user_data: 0,
            ..Default::default()
        }));
        assert!(self.ring.push_sqe(IoUringSqe {
            opcode: IORING_OP_RECVMSG,
            flags: IOSQE_FIXED_FILE,
            fd: 1,
            addr: (&mut self.rx_msgs[0] as *mut MsgHdr) as u64,
            len: 1,
            op_flags: MSG_DONTWAIT as u32,
            user_data: 1,
            ..Default::default()
        }));

        let syscalls = self.ring.submit_and_wait(2, 2)?;
        self.counters.tx_syscalls += syscalls;

        let mut sent = 0usize;
        let mut rx_total_bytes = 0usize;
        for _ in 0..2 {
            let cqe = self.ring.pop_cqe().expect("expected fused GSO/GRO CQE");
            if cqe.user_data == 0 {
                if cqe.res >= 0 {
                    sent = n;
                    self.counters.tx_packets += n as u64;
                    self.counters.tx_bytes += cqe.res as u64;
                    self.counters.tx_gso_bursts += 1;
                } else {
                    return Err(io::Error::from_raw_os_error(-cqe.res));
                }
            } else if cqe.res >= 0 {
                rx_total_bytes = cqe.res as usize;
            } else if -cqe.res != EAGAIN {
                return Err(io::Error::from_raw_os_error(-cqe.res));
            }
        }

        let peer = PeerAddrV4::from_sockaddr_in(&self.rx_addrs[0]);
        let gro_seg = parse_uring_gro_size(&self.rx_msgs[0]).unwrap_or(seg_len);
        let raw = &gro_slab.slot(0)[..rx_total_bytes];
        let mut received = 0usize;
        if rx_total_bytes > 0 {
            if gro_seg > 0 && gro_seg < rx_total_bytes {
                self.counters.rx_gro_bursts += 1;
            }
            let mut off = 0usize;
            while off < rx_total_bytes && rx_batch.len() < rx_batch.capacity() {
                let end = (off + gro_seg).min(rx_total_bytes);
                let pkt = &raw[off..end];
                let _ = rx_batch.push(peer, pkt);
                self.counters.rx_packets += 1;
                self.counters.rx_bytes += pkt.len() as u64;
                received += 1;
                off = end;
            }
        }
        Ok((sent, received))
    }
}

impl Drop for FusedIoUringPair {
    fn drop(&mut self) {
        if self.tx_fd >= 0 {
            unsafe { close(self.tx_fd) };
            self.tx_fd = -1;
        }
        if self.rx_fd >= 0 {
            unsafe { close(self.rx_fd) };
            self.rx_fd = -1;
        }
    }
}
