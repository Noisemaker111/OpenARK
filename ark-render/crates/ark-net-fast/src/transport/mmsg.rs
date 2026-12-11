//! Batched Linux UDP transport using `recvmmsg`/`sendmmsg` (64–256 packets/syscall) plus optional zero-copy scatter-gather `UDP_SEGMENT` (GSO) TX & `UDP_GRO` RX splitting.

use crate::framing::{PacketBatch, PacketMeta, PeerAddrV4};
use crate::slab::PacketSlab;
use crate::sys::{
    CMsgHdr, EAGAIN, EINTR, IPPROTO_UDP, IoVec, MMsgHdr, MSG_DONTWAIT, MsgHdr, SockAddrIn,
    UDP_GRO, UDP_MAX_GSO_BYTES, UDP_MAX_SEGMENTS, UDP_SEGMENT, close, cmsg_align, cmsg_len,
    cmsg_space, create_udp_socket, recvmmsg, sendmmsg, sendmsg, socket_gro_enabled, socket_local_addr,
};
use crate::transport::{TransportConfig, TransportCounters, TransportKind, UdpTransport};
use std::ffi::{c_int, c_uint};
use std::io;
use std::mem::size_of;

const GRO_SLOTS: usize = 8;
const GRO_BUF_SIZE: usize = 65_536;
const CMSG_BUF_LEN: usize = 64;

/// Zero-allocation batched `recvmmsg`/`sendmmsg` UDP transport with optional `UDP_SEGMENT` GSO + `UDP_GRO`.
pub struct BatchedMmsgTransport {
    fd: c_int,
    /// False for an adopted socket (see `adopt`): drop leaves it open.
    owns_fd: bool,
    local: PeerAddrV4,
    use_gso_gro: bool,
    /// Receive through the GRO path: own sockets with GSO/GRO, or adopted ones whose owner enabled GRO.
    gro_rx: bool,
    max_batch: usize,
    counters: TransportCounters,
    // Pre-allocated descriptor arrays (zero per-call heap allocations)
    tx_msgs: Vec<MMsgHdr>,
    tx_iovs: Vec<IoVec>,
    tx_addrs: Vec<SockAddrIn>,
    rx_msgs: Vec<MMsgHdr>,
    rx_iovs: Vec<IoVec>,
    rx_addrs: Vec<SockAddrIn>,
    // GSO scatter-gather scratch (up to 64 iovecs per GSO super-datagram)
    gso_iovs: Vec<IoVec>,
    // GRO receive super-buffer slab + control buffers (only used when `use_gso_gro == true`)
    gro_slab: Option<PacketSlab>,
    gro_msgs: Vec<MMsgHdr>,
    gro_iovs: Vec<IoVec>,
    gro_addrs: Vec<SockAddrIn>,
    gro_cmsgs: Vec<[u8; CMSG_BUF_LEN]>,
    // Leftover split packets when a GRO super-datagram exceeds caller's `max_packets`
    rx_spill_slab: Option<PacketSlab>,
    rx_spill_meta: Vec<PacketMeta>,
    rx_spill_head: usize,
    rx_spill_tail: usize,
}

unsafe impl Send for BatchedMmsgTransport {}

impl BatchedMmsgTransport {
    pub fn bind(cfg: TransportConfig, use_gso_gro: bool) -> io::Result<Self> {
        let (fd, port) = create_udp_socket(
            cfg.bind_addr.ip_host_order,
            cfg.bind_addr.port,
            cfg.reuse_port,
            use_gso_gro,
            cfg.socket_buf_bytes as c_int,
        )?;
        let local = PeerAddrV4 { ip_host_order: cfg.bind_addr.ip_host_order, port, _pad: 0 };
        Ok(Self::on_fd(fd, local, cfg, use_gso_gro, true))
    }

    /// Runs on an existing non-blocking UDP socket the caller keeps owning (e.g. the game server's own
    /// socket): no socket option changes, and drop never closes it. `UDP_GRO` stays as the owner set it,
    /// so GSO applies to TX only unless the owner enabled GRO.
    pub fn adopt(fd: c_int, cfg: TransportConfig, use_gso_gro: bool) -> io::Result<Self> {
        let local = socket_local_addr(fd)?;
        Ok(Self::on_fd(fd, local, cfg, use_gso_gro, false))
    }

    fn on_fd(fd: c_int, local: PeerAddrV4, cfg: TransportConfig, use_gso_gro: bool, owns_fd: bool) -> Self {
        let max_batch = cfg.max_batch.max(1);
        let (gro_slab, gro_msgs, gro_iovs, gro_addrs, gro_cmsgs, rx_spill_slab, rx_spill_meta) =
            if use_gso_gro {
                let slab = PacketSlab::new(GRO_SLOTS, GRO_BUF_SIZE);
                let spill_cap = max_batch.max(UDP_MAX_SEGMENTS * GRO_SLOTS);
                (
                    Some(slab),
                    vec![MMsgHdr::default(); GRO_SLOTS],
                    vec![IoVec::default(); GRO_SLOTS],
                    vec![SockAddrIn::default(); GRO_SLOTS],
                    vec![[0u8; CMSG_BUF_LEN]; GRO_SLOTS],
                    Some(PacketSlab::new(spill_cap, cfg.max_packet_size)),
                    vec![PacketMeta::default(); spill_cap],
                )
            } else {
                (None, Vec::new(), Vec::new(), Vec::new(), Vec::new(), None, Vec::new())
            };

        Self {
            fd,
            owns_fd,
            local,
            use_gso_gro,
            gro_rx: use_gso_gro && (owns_fd || socket_gro_enabled(fd)),
            max_batch,
            counters: TransportCounters::default(),
            tx_msgs: vec![MMsgHdr::default(); max_batch],
            tx_iovs: vec![IoVec::default(); max_batch],
            tx_addrs: vec![SockAddrIn::default(); max_batch],
            rx_msgs: vec![MMsgHdr::default(); max_batch],
            rx_iovs: vec![IoVec::default(); max_batch],
            rx_addrs: vec![SockAddrIn::default(); max_batch],
            gso_iovs: vec![IoVec::default(); UDP_MAX_SEGMENTS],
            gro_slab,
            gro_msgs,
            gro_iovs,
            gro_addrs,
            gro_cmsgs,
            rx_spill_slab,
            rx_spill_meta,
            rx_spill_head: 0,
            rx_spill_tail: 0,
        }
    }

    pub fn raw_fd(&self) -> c_int {
        self.fd
    }

    fn send_batch_plain(&mut self, batch: &PacketBatch) -> io::Result<usize> {
        let total = batch.len();
        if total == 0 {
            return Ok(0);
        }
        let mut offset = 0usize;
        while offset < total {
            let chunk = (total - offset).min(self.max_batch);
            for i in 0..chunk {
                let (peer, data) = batch.packet(offset + i);
                self.tx_addrs[i] = peer.to_sockaddr_in();
                self.tx_iovs[i] = IoVec {
                    iov_base: data.as_ptr() as *mut _,
                    iov_len: data.len(),
                };
                self.tx_msgs[i] = MMsgHdr {
                    msg_hdr: MsgHdr {
                        msg_name: (&mut self.tx_addrs[i] as *mut SockAddrIn).cast(),
                        msg_namelen: size_of::<SockAddrIn>() as u32,
                        msg_iov: &mut self.tx_iovs[i] as *mut IoVec,
                        msg_iovlen: 1,
                        ..Default::default()
                    },
                    msg_len: 0,
                    _pad: 0,
                };
            }

            let sent_chunk = loop {
                self.counters.tx_syscalls += 1;
                let rc = unsafe {
                    sendmmsg(
                        self.fd,
                        self.tx_msgs.as_mut_ptr(),
                        chunk as c_uint,
                        MSG_DONTWAIT,
                    )
                };
                if rc >= 0 {
                    break rc as usize;
                }
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(EINTR) => continue,
                    Some(EAGAIN) => {
                        self.counters.would_block += 1;
                        return Ok(offset);
                    }
                    _ => return Err(err),
                }
            };

            for i in 0..sent_chunk {
                self.counters.tx_bytes += self.tx_msgs[i].msg_len as u64;
            }
            self.counters.tx_packets += sent_chunk as u64;
            offset += sent_chunk;
            if sent_chunk < chunk {
                break;
            }
        }
        Ok(offset)
    }

    fn send_batch_gso(&mut self, batch: &PacketBatch) -> io::Result<usize> {
        let total = batch.len();
        if total == 0 {
            return Ok(0);
        }
        let meta = batch.meta();
        let mut sent = 0usize;
        let mut i = 0usize;

        while i < total {
            let peer = meta[i].peer;
            let seg_len = meta[i].len as usize;
            let mut run = 1usize;
            let mut run_bytes = seg_len;

            if seg_len > 0 {
                while i + run < total && run < UDP_MAX_SEGMENTS {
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

            if run >= 2 {
                // Zero-copy scatter-gather UDP_SEGMENT GSO sendmsg: 1 syscall + 1 sk_buff for `run` packets!
                for k in 0..run {
                    let (_, data) = batch.packet(i + k);
                    self.gso_iovs[k] = IoVec {
                        iov_base: data.as_ptr() as *mut _,
                        iov_len: data.len(),
                    };
                }
                let mut sa = peer.to_sockaddr_in();
                let mut cmsg_buf = [0u8; cmsg_space(size_of::<u16>())];
                let hdr = CMsgHdr {
                    cmsg_len: cmsg_len(size_of::<u16>()),
                    cmsg_level: IPPROTO_UDP,
                    cmsg_type: UDP_SEGMENT,
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (&hdr as *const CMsgHdr).cast::<u8>(),
                        cmsg_buf.as_mut_ptr(),
                        size_of::<CMsgHdr>(),
                    );
                    let data_off = cmsg_align(size_of::<CMsgHdr>());
                    let seg_u16 = (seg_len as u16).to_ne_bytes();
                    cmsg_buf[data_off..data_off + 2].copy_from_slice(&seg_u16);
                }

                let msg = MsgHdr {
                    msg_name: (&mut sa as *mut SockAddrIn).cast(),
                    msg_namelen: size_of::<SockAddrIn>() as u32,
                    msg_iov: self.gso_iovs.as_mut_ptr(),
                    msg_iovlen: run,
                    msg_control: cmsg_buf.as_mut_ptr().cast(),
                    msg_controllen: cmsg_buf.len(),
                    ..Default::default()
                };

                loop {
                    self.counters.tx_syscalls += 1;
                    let rc = unsafe { sendmsg(self.fd, &msg, MSG_DONTWAIT) };
                    if rc >= 0 {
                        self.counters.tx_packets += run as u64;
                        self.counters.tx_bytes += rc as u64;
                        self.counters.tx_gso_bursts += 1;
                        sent += run;
                        break;
                    }
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(EINTR) => continue,
                        Some(EAGAIN) => {
                            self.counters.would_block += 1;
                            return Ok(sent);
                        }
                        _ => return Err(err),
                    }
                }
                i += run;
            } else {
                // Collect consecutive single-packet runs (different peers) into one `sendmmsg`
                let mut singles = 0usize;
                while i + singles < total && singles < self.max_batch {
                    // Stop if the next two packets share a peer and qualify for GSO
                    if i + singles + 1 < total {
                        let a = meta[i + singles];
                        let b = meta[i + singles + 1];
                        if a.peer == b.peer && a.len > 0 && b.len > 0 && b.len <= a.len {
                            if singles > 0 {
                                break;
                            }
                        }
                    }
                    let (p, data) = batch.packet(i + singles);
                    self.tx_addrs[singles] = p.to_sockaddr_in();
                    self.tx_iovs[singles] = IoVec {
                        iov_base: data.as_ptr() as *mut _,
                        iov_len: data.len(),
                    };
                    self.tx_msgs[singles] = MMsgHdr {
                        msg_hdr: MsgHdr {
                            msg_name: (&mut self.tx_addrs[singles] as *mut SockAddrIn).cast(),
                            msg_namelen: size_of::<SockAddrIn>() as u32,
                            msg_iov: &mut self.tx_iovs[singles] as *mut IoVec,
                            msg_iovlen: 1,
                            ..Default::default()
                        },
                        msg_len: 0,
                        _pad: 0,
                    };
                    singles += 1;
                }

                let sent_chunk = loop {
                    self.counters.tx_syscalls += 1;
                    let rc = unsafe {
                        sendmmsg(
                            self.fd,
                            self.tx_msgs.as_mut_ptr(),
                            singles as c_uint,
                            MSG_DONTWAIT,
                        )
                    };
                    if rc >= 0 {
                        break rc as usize;
                    }
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(EINTR) => continue,
                        Some(EAGAIN) => {
                            self.counters.would_block += 1;
                            return Ok(sent);
                        }
                        _ => return Err(err),
                    }
                };
                for k in 0..sent_chunk {
                    self.counters.tx_bytes += self.tx_msgs[k].msg_len as u64;
                }
                self.counters.tx_packets += sent_chunk as u64;
                sent += sent_chunk;
                i += sent_chunk;
                if sent_chunk < singles {
                    break;
                }
            }
        }

        Ok(sent)
    }

    fn recv_batch_plain(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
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
            self.rx_msgs[i] = MMsgHdr {
                msg_hdr: MsgHdr {
                    msg_name: (&mut self.rx_addrs[i] as *mut SockAddrIn).cast(),
                    msg_namelen: size_of::<SockAddrIn>() as u32,
                    msg_iov: &mut self.rx_iovs[i] as *mut IoVec,
                    msg_iovlen: 1,
                    ..Default::default()
                },
                msg_len: 0,
                _pad: 0,
            };
        }

        let got = loop {
            self.counters.rx_syscalls += 1;
            let rc = unsafe {
                recvmmsg(
                    self.fd,
                    self.rx_msgs.as_mut_ptr(),
                    cap as c_uint,
                    MSG_DONTWAIT,
                    std::ptr::null_mut(),
                )
            };
            if rc >= 0 {
                break rc as usize;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(EINTR) => continue,
                Some(EAGAIN) => {
                    self.counters.would_block += 1;
                    return Ok(0);
                }
                _ => return Err(err),
            }
        };

        let metas = batch.meta_all_mut();
        for i in 0..got {
            let n = self.rx_msgs[i].msg_len as usize;
            metas[i] = PacketMeta {
                peer: PeerAddrV4::from_sockaddr_in(&self.rx_addrs[i]),
                len: n as u16,
                flags: 0,
                _pad: 0,
            };
            self.counters.rx_bytes += n as u64;
        }
        self.counters.rx_packets += got as u64;
        batch.set_len(got);
        Ok(got)
    }

    fn parse_gro_size(msg: &MsgHdr) -> Option<usize> {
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

    fn recv_batch_gro(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
        batch.clear();
        let cap = max_packets.min(batch.capacity());
        if cap == 0 {
            return Ok(0);
        }

        // 1. Drain any spill packets left from a previous coalesced GRO burst first.
        while self.rx_spill_head < self.rx_spill_tail && batch.len() < cap {
            let idx = self.rx_spill_head;
            let meta = self.rx_spill_meta[idx];
            if let Some(ref spill) = self.rx_spill_slab {
                let slice = &spill.slot(idx)[..meta.len as usize];
                let _ = batch.push(meta.peer, slice);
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
            return self.recv_batch_plain(batch, max_packets);
        };

        let slots = GRO_SLOTS.min(cap);
        for i in 0..slots {
            self.gro_addrs[i] = SockAddrIn::default();
            self.gro_iovs[i] = IoVec {
                iov_base: gro_slab.slot_ptr(i).cast(),
                iov_len: GRO_BUF_SIZE,
            };
            self.gro_msgs[i] = MMsgHdr {
                msg_hdr: MsgHdr {
                    msg_name: (&mut self.gro_addrs[i] as *mut SockAddrIn).cast(),
                    msg_namelen: size_of::<SockAddrIn>() as u32,
                    msg_iov: &mut self.gro_iovs[i] as *mut IoVec,
                    msg_iovlen: 1,
                    msg_control: self.gro_cmsgs[i].as_mut_ptr().cast(),
                    msg_controllen: CMSG_BUF_LEN,
                    ..Default::default()
                },
                msg_len: 0,
                _pad: 0,
            };
        }

        let got = loop {
            self.counters.rx_syscalls += 1;
            let rc = unsafe {
                recvmmsg(
                    self.fd,
                    self.gro_msgs.as_mut_ptr(),
                    slots as c_uint,
                    MSG_DONTWAIT,
                    std::ptr::null_mut(),
                )
            };
            if rc >= 0 {
                break rc as usize;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(EINTR) => continue,
                Some(EAGAIN) => {
                    self.counters.would_block += 1;
                    return Ok(batch.len());
                }
                _ => return Err(err),
            }
        };

        for i in 0..got {
            let total_len = self.gro_msgs[i].msg_len as usize;
            let peer = PeerAddrV4::from_sockaddr_in(&self.gro_addrs[i]);
            let gro_seg = Self::parse_gro_size(&self.gro_msgs[i].msg_hdr);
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

impl Drop for BatchedMmsgTransport {
    fn drop(&mut self) {
        if self.owns_fd && self.fd >= 0 {
            unsafe { close(self.fd) };
            self.fd = -1;
        }
    }
}

impl UdpTransport for BatchedMmsgTransport {
    fn kind(&self) -> TransportKind {
        if self.use_gso_gro {
            TransportKind::BatchedGsoGro
        } else {
            TransportKind::BatchedMmsg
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
            self.send_batch_gso(batch)
        } else {
            self.send_batch_plain(batch)
        }
    }

    fn recv_batch(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
        if self.gro_rx {
            self.recv_batch_gro(batch, max_packets)
        } else {
            self.recv_batch_plain(batch, max_packets)
        }
    }
}
