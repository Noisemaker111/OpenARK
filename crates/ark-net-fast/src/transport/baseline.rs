//! Baseline Linux UDP transport using 1 syscall per packet (`recvfrom`/`sendto`), matching UE4/UE5 `FSocketBSD`.

use crate::framing::{PacketBatch, PacketMeta, PeerAddrV4};
use crate::sys::{
    EAGAIN, EINTR, MSG_DONTWAIT, SockAddrIn, close, create_udp_socket, recvfrom, sendto, socket_local_addr,
};
use crate::transport::{TransportConfig, TransportCounters, TransportKind, UdpTransport};
use std::ffi::c_int;
use std::io;
use std::mem::size_of;

pub struct BaselineTransport {
    fd: c_int,
    /// False for an adopted socket (see `adopt`): drop leaves it open.
    owns_fd: bool,
    local: PeerAddrV4,
    counters: TransportCounters,
}

impl BaselineTransport {
    pub fn bind(cfg: TransportConfig) -> io::Result<Self> {
        let (fd, port) = create_udp_socket(
            cfg.bind_addr.ip_host_order,
            cfg.bind_addr.port,
            cfg.reuse_port,
            false,
            cfg.socket_buf_bytes as c_int,
        )?;
        Ok(Self {
            fd,
            owns_fd: true,
            local: PeerAddrV4 {
                ip_host_order: cfg.bind_addr.ip_host_order,
                port,
                _pad: 0,
            },
            counters: TransportCounters::default(),
        })
    }

    /// Runs on an existing UDP socket the caller keeps owning; drop never closes it.
    pub fn adopt(fd: c_int) -> io::Result<Self> {
        Ok(Self { fd, owns_fd: false, local: socket_local_addr(fd)?, counters: TransportCounters::default() })
    }

    pub fn raw_fd(&self) -> c_int {
        self.fd
    }
}

impl Drop for BaselineTransport {
    fn drop(&mut self) {
        if self.owns_fd && self.fd >= 0 {
            unsafe { close(self.fd) };
            self.fd = -1;
        }
    }
}

impl UdpTransport for BaselineTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Baseline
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
        let mut sent = 0usize;
        let count = batch.len();
        for i in 0..count {
            let (peer, payload) = batch.packet(i);
            let sa = peer.to_sockaddr_in();
            loop {
                self.counters.tx_syscalls += 1;
                let rc = unsafe {
                    sendto(
                        self.fd,
                        payload.as_ptr().cast(),
                        payload.len(),
                        MSG_DONTWAIT,
                        &sa,
                        size_of::<SockAddrIn>() as u32,
                    )
                };
                if rc >= 0 {
                    sent += 1;
                    self.counters.tx_packets += 1;
                    self.counters.tx_bytes += rc as u64;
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
        }
        Ok(sent)
    }

    fn recv_batch(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize> {
        batch.clear();
        let cap = max_packets.min(batch.capacity());
        let stride = batch.max_packet_size();
        let mut received = 0usize;
        for i in 0..cap {
            let mut src = SockAddrIn::default();
            let mut src_len = size_of::<SockAddrIn>() as u32;
            let dst_ptr = batch.slab_mut().slot_ptr(i);
            loop {
                self.counters.rx_syscalls += 1;
                let rc = unsafe {
                    recvfrom(
                        self.fd,
                        dst_ptr.cast(),
                        stride,
                        MSG_DONTWAIT,
                        &mut src,
                        &mut src_len,
                    )
                };
                if rc >= 0 {
                    batch.meta_all_mut()[i] = PacketMeta {
                        peer: PeerAddrV4::from_sockaddr_in(&src),
                        len: rc as u16,
                        flags: 0,
                        _pad: 0,
                    };
                    received += 1;
                    self.counters.rx_packets += 1;
                    self.counters.rx_bytes += rc as u64;
                    break;
                }
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(EINTR) => continue,
                    Some(EAGAIN) => {
                        self.counters.would_block += 1;
                        batch.set_len(received);
                        return Ok(received);
                    }
                    _ => {
                        batch.set_len(received);
                        return Err(err);
                    }
                }
            }
        }
        batch.set_len(received);
        Ok(received)
    }
}
