//! Interchangeable UDP transport trait, configuration, counters, and factory across Baseline, Batched mmsg (+ GSO/GRO), and io_uring backends.

#[cfg(target_os = "linux")]
pub mod baseline;
#[cfg(target_os = "linux")]
pub mod mmsg;
#[cfg(target_os = "linux")]
pub mod uring;

use crate::framing::{PacketBatch, PeerAddrV4};
use std::fmt;
use std::io;

/// Selectable UDP transport engine backend.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransportKind {
    /// Standard per-packet `recvfrom`/`sendto` (what UE4/UE5 `FSocketBSD` runs today).
    Baseline = 0,
    /// Batched `recvmmsg` + `sendmmsg` (64–256 packets per syscall).
    BatchedMmsg = 1,
    /// Batched `recvmmsg` + `sendmmsg` with `UDP_SEGMENT` (GSO) TX coalescing & `UDP_GRO` RX splitting.
    BatchedGsoGro = 2,
    /// Direct Linux `io_uring` ring (`SINGLE_ISSUER | DEFER_TASKRUN`) with registered fixed buffers & fixed fd.
    IoUring = 3,
    /// Direct Linux `io_uring` ring with `UDP_SEGMENT` (GSO) TX coalescing & `UDP_GRO` RX splitting.
    IoUringGsoGro = 4,
    /// Direct Linux `io_uring` ring with kernel `IORING_SETUP_SQPOLL` thread (amortized near-zero app syscalls).
    IoUringSqpoll = 5,
}

impl TransportKind {
    pub const ALL: &'static [TransportKind] = &[
        TransportKind::Baseline,
        TransportKind::BatchedMmsg,
        TransportKind::BatchedGsoGro,
        TransportKind::IoUring,
        TransportKind::IoUringGsoGro,
        TransportKind::IoUringSqpoll,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline_recvfrom_sendto",
            Self::BatchedMmsg => "batched_recvmmsg_sendmmsg",
            Self::BatchedGsoGro => "batched_gso_gro",
            Self::IoUring => "io_uring_fixed",
            Self::IoUringGsoGro => "io_uring_gso_gro",
            Self::IoUringSqpoll => "io_uring_sqpoll",
        }
    }

    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Baseline),
            1 => Some(Self::BatchedMmsg),
            2 => Some(Self::BatchedGsoGro),
            3 => Some(Self::IoUring),
            4 => Some(Self::IoUringGsoGro),
            5 => Some(Self::IoUringSqpoll),
            _ => None,
        }
    }
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Construction parameters for any `UdpTransport`.
#[derive(Clone, Copy, Debug)]
pub struct TransportConfig {
    pub bind_addr: PeerAddrV4,
    pub max_batch: usize,
    pub max_packet_size: usize,
    pub reuse_port: bool,
    pub socket_buf_bytes: usize,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            bind_addr: PeerAddrV4::loopback(0),
            max_batch: 64,
            max_packet_size: 2048,
            reuse_port: true,
            socket_buf_bytes: 212_992,
        }
    }
}

/// Exact runtime counters maintained on every transport backend.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TransportCounters {
    pub tx_packets: u64,
    pub tx_bytes: u64,
    pub tx_syscalls: u64,
    pub tx_gso_bursts: u64,
    pub rx_packets: u64,
    pub rx_bytes: u64,
    pub rx_syscalls: u64,
    pub rx_gro_bursts: u64,
    pub would_block: u64,
}

/// Common interface implemented by all three transport families (and portable fallback).
pub trait UdpTransport: Send {
    fn kind(&self) -> TransportKind;
    fn local_addr(&self) -> PeerAddrV4;
    fn counters(&self) -> TransportCounters;
    fn reset_counters(&mut self);

    /// Sends all packets currently queued in `batch`, returning how many packets were sent.
    fn send_batch(&mut self, batch: &PacketBatch) -> io::Result<usize>;

    /// Receives up to `max_packets` datagrams (non-blocking) into `batch` (clearing `batch` first).
    fn recv_batch(&mut self, batch: &mut PacketBatch, max_packets: usize) -> io::Result<usize>;
}

/// Creates a bound `UdpTransport` for the requested backend.
pub fn create_transport(
    kind: TransportKind,
    cfg: TransportConfig,
) -> io::Result<Box<dyn UdpTransport>> {
    #[cfg(target_os = "linux")]
    {
        match kind {
            TransportKind::Baseline => Ok(Box::new(baseline::BaselineTransport::bind(cfg)?)),
            TransportKind::BatchedMmsg => Ok(Box::new(mmsg::BatchedMmsgTransport::bind(cfg, false)?)),
            TransportKind::BatchedGsoGro => {
                Ok(Box::new(mmsg::BatchedMmsgTransport::bind(cfg, true)?))
            }
            TransportKind::IoUring => Ok(Box::new(uring::IoUringTransport::bind(cfg, false, false)?)),
            TransportKind::IoUringGsoGro => {
                Ok(Box::new(uring::IoUringTransport::bind(cfg, false, true)?))
            }
            TransportKind::IoUringSqpoll => {
                Ok(Box::new(uring::IoUringTransport::bind(cfg, true, false)?))
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Box::new(PortableStdTransport::bind(kind, cfg)?))
    }
}

/// Runs `kind` on an existing non-blocking IPv4 UDP socket the caller keeps owning (the game server's
/// own socket): no socket options change and dropping the transport never closes `fd`. SQPOLL is
/// refused (a kernel thread spinning per adopted socket is not a fair trade on a shared host).
#[cfg(target_os = "linux")]
pub fn adopt_transport(kind: TransportKind, fd: std::ffi::c_int, cfg: TransportConfig) -> io::Result<Box<dyn UdpTransport>> {
    match kind {
        TransportKind::Baseline => Ok(Box::new(baseline::BaselineTransport::adopt(fd)?)),
        TransportKind::BatchedMmsg => Ok(Box::new(mmsg::BatchedMmsgTransport::adopt(fd, cfg, false)?)),
        TransportKind::BatchedGsoGro => Ok(Box::new(mmsg::BatchedMmsgTransport::adopt(fd, cfg, true)?)),
        TransportKind::IoUring => Ok(Box::new(uring::IoUringTransport::adopt(fd, cfg, false)?)),
        TransportKind::IoUringGsoGro => Ok(Box::new(uring::IoUringTransport::adopt(fd, cfg, true)?)),
        TransportKind::IoUringSqpoll => Err(io::Error::new(io::ErrorKind::Unsupported, "SQPOLL is not offered for adopted sockets")),
    }
}

/// Portable `std::net::UdpSocket` fallback so unit tests & C-ABI parity checks run cleanly on Windows/macOS.
#[cfg(not(target_os = "linux"))]
pub struct PortableStdTransport {
    kind: TransportKind,
    sock: std::net::UdpSocket,
    local: PeerAddrV4,
    counters: TransportCounters,
}

#[cfg(not(target_os = "linux"))]
impl PortableStdTransport {
    pub fn bind(kind: TransportKind, cfg: TransportConfig) -> io::Result<Self> {
        let sock = std::net::UdpSocket::bind(cfg.bind_addr.to_socket_addr_v4())?;
        sock.set_nonblocking(true)?;
        let local = match sock.local_addr()? {
            std::net::SocketAddr::V4(v4) => PeerAddrV4::from_socket_addr_v4(v4),
            std::net::SocketAddr::V6(_) => {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "IPv6 unsupported"));
            }
        };
        Ok(Self {
            kind,
            sock,
            local,
            counters: TransportCounters::default(),
        })
    }
}

#[cfg(not(target_os = "linux"))]
impl UdpTransport for PortableStdTransport {
    fn kind(&self) -> TransportKind {
        self.kind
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
        for i in 0..batch.len() {
            let (peer, data) = batch.packet(i);
            self.counters.tx_syscalls += 1;
            match self.sock.send_to(data, peer.to_socket_addr_v4()) {
                Ok(n) => {
                    sent += 1;
                    self.counters.tx_packets += 1;
                    self.counters.tx_bytes += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.counters.would_block += 1;
                    break;
                }
                Err(e) => return Err(e),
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
            self.counters.rx_syscalls += 1;
            let dst = &mut batch.slab_mut().slot_mut(i)[..stride];
            match self.sock.recv_from(dst) {
                Ok((n, std::net::SocketAddr::V4(src))) => {
                    batch.meta_all_mut()[i] = crate::framing::PacketMeta {
                        peer: PeerAddrV4::from_socket_addr_v4(src),
                        len: n as u16,
                        flags: 0,
                        _pad: 0,
                    };
                    received += 1;
                    self.counters.rx_packets += 1;
                    self.counters.rx_bytes += n as u64;
                }
                Ok((_, std::net::SocketAddr::V6(_))) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.counters.would_block += 1;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        batch.set_len(received);
        Ok(received)
    }
}
