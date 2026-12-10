//! C-ABI & Rust interposition engine (`ArkNetEngine`) for `libarkfix.so` (`recvfrom`/`sendto` hook prefetch/batching), `arkswarm`, and future WebTransport-to-UDP relay.

use crate::framing::{PacketBatch, PeerAddrV4};
use crate::transport::{
    TransportConfig, TransportCounters, TransportKind, UdpTransport, create_transport,
};
use std::ffi::c_int;

/// C-ABI IPv4 peer address matching `PeerAddrV4`.
pub type ArkPeerAddrV4 = PeerAddrV4;

/// C-ABI packet descriptor for batch send/receive calls.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkPacketView {
    pub data: *mut u8,
    pub len: u32,
    pub capacity: u32,
    pub peer: ArkPeerAddrV4,
}

/// C-ABI telemetry snapshot returned by `ark_net_stats`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ArkNetStats {
    pub tx_packets: u64,
    pub tx_bytes: u64,
    pub tx_syscalls: u64,
    pub tx_gso_bursts: u64,
    pub rx_packets: u64,
    pub rx_bytes: u64,
    pub rx_syscalls: u64,
    pub rx_gro_bursts: u64,
    pub would_block: u64,
    pub rx_prefetch_hits: u64,
    pub tx_batched_flushes: u64,
}

/// Stateful engine wrapping any `UdpTransport` with a zero-allocation RX prefetch ring and
/// TX coalescing queue. Plugs directly into `libarkfix.so`'s `recvfrom`/`sendto` interposer:
/// - `rx_pop_one()` serves consecutive `recvfrom()` calls from an in-memory prefetched batch
///   (`0` syscalls per cache hit; 1 batched `recvmmsg`/`io_uring` call on miss).
/// - `tx_push_one()` queues outbound `sendto()` datagrams and flushes in one batched
///   `sendmmsg`/`UDP_SEGMENT`/`io_uring` call on watermark or explicit `flush_tx()` at tick end.
pub struct ArkNetEngine {
    transport: Box<dyn UdpTransport>,
    rx_batch: PacketBatch,
    rx_cursor: usize,
    tx_batch: PacketBatch,
    tx_flush_watermark: usize,
    rx_prefetch_hits: u64,
    tx_batched_flushes: u64,
}

impl ArkNetEngine {
    pub fn bind(kind: TransportKind, cfg: TransportConfig) -> std::io::Result<Self> {
        let cap = cfg.max_batch.max(1);
        let transport = create_transport(kind, cfg)?;
        Ok(Self {
            transport,
            rx_batch: PacketBatch::new(cap, cfg.max_packet_size),
            rx_cursor: 0,
            tx_batch: PacketBatch::new(cap, cfg.max_packet_size),
            tx_flush_watermark: cap,
            rx_prefetch_hits: 0,
            tx_batched_flushes: 0,
        })
    }

    /// Engine over an existing socket the caller keeps owning (see `transport::adopt_transport`).
    #[cfg(target_os = "linux")]
    pub fn adopt(kind: TransportKind, fd: c_int, cfg: TransportConfig) -> std::io::Result<Self> {
        let cap = cfg.max_batch.max(1);
        let transport = crate::transport::adopt_transport(kind, fd, cfg)?;
        Ok(Self {
            transport,
            rx_batch: PacketBatch::new(cap, cfg.max_packet_size),
            rx_cursor: 0,
            tx_batch: PacketBatch::new(cap, cfg.max_packet_size),
            tx_flush_watermark: cap,
            rx_prefetch_hits: 0,
            tx_batched_flushes: 0,
        })
    }

    /// Datagrams already received from the kernel and not yet handed out by `rx_pop_one`.
    pub fn rx_queued(&self) -> usize {
        self.rx_batch.len().saturating_sub(self.rx_cursor)
    }

    /// Datagrams queued by `tx_push_one` and not yet flushed.
    pub fn tx_queued(&self) -> usize {
        self.tx_batch.len()
    }

    pub fn kind(&self) -> TransportKind {
        self.transport.kind()
    }

    pub fn local_addr(&self) -> PeerAddrV4 {
        self.transport.local_addr()
    }

    pub fn set_tx_watermark(&mut self, watermark: usize) {
        self.tx_flush_watermark = watermark.clamp(1, self.tx_batch.capacity());
    }

    /// Pops one datagram for `ShooterGameServer`'s `recvfrom` hook.
    /// Refills up to `max_batch` datagrams in one batched kernel call when the prefetch ring empties.
    pub fn rx_pop_one(&mut self, out_buf: &mut [u8]) -> std::io::Result<Option<(PeerAddrV4, usize)>> {
        if self.rx_cursor >= self.rx_batch.len() {
            self.rx_cursor = 0;
            let cap = self.rx_batch.capacity();
            let got = self.transport.recv_batch(&mut self.rx_batch, cap)?;
            if got == 0 {
                return Ok(None);
            }
        } else {
            self.rx_prefetch_hits += 1;
        }
        let (peer, data) = self.rx_batch.packet(self.rx_cursor);
        self.rx_cursor += 1;
        let copy_len = data.len().min(out_buf.len());
        out_buf[..copy_len].copy_from_slice(&data[..copy_len]);
        Ok(Some((peer, copy_len)))
    }

    /// Queues one datagram from `ShooterGameServer`'s `sendto` hook, auto-flushing at watermark.
    pub fn tx_push_one(&mut self, peer: PeerAddrV4, payload: &[u8]) -> std::io::Result<usize> {
        if self.tx_batch.len() >= self.tx_flush_watermark {
            let _ = self.flush_tx()?;
        }
        if !self.tx_batch.push(peer, payload) {
            let _ = self.flush_tx()?;
            if !self.tx_batch.push(peer, payload) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "packet exceeds max_packet_size",
                ));
            }
        }
        if self.tx_batch.len() >= self.tx_flush_watermark {
            let _ = self.flush_tx()?;
        }
        Ok(payload.len())
    }

    /// Flushes all queued TX packets in a single batched `sendmmsg` / `UDP_SEGMENT` / `io_uring` call.
    /// Call at the end of `UNetDriver::TickFlush` so latency stays <= 1 tick.
    pub fn flush_tx(&mut self) -> std::io::Result<usize> {
        if self.tx_batch.is_empty() {
            return Ok(0);
        }
        let sent = self.transport.send_batch(&self.tx_batch)?;
        self.tx_batch.clear();
        self.tx_batched_flushes += 1;
        Ok(sent)
    }

    pub fn send_batch(&mut self, batch: &PacketBatch) -> std::io::Result<usize> {
        self.transport.send_batch(batch)
    }

    pub fn recv_batch(&mut self, batch: &mut PacketBatch, max_packets: usize) -> std::io::Result<usize> {
        self.transport.recv_batch(batch, max_packets)
    }

    pub fn stats(&self) -> ArkNetStats {
        let c: TransportCounters = self.transport.counters();
        ArkNetStats {
            tx_packets: c.tx_packets,
            tx_bytes: c.tx_bytes,
            tx_syscalls: c.tx_syscalls,
            tx_gso_bursts: c.tx_gso_bursts,
            rx_packets: c.rx_packets,
            rx_bytes: c.rx_bytes,
            rx_syscalls: c.rx_syscalls,
            rx_gro_bursts: c.rx_gro_bursts,
            would_block: c.would_block,
            rx_prefetch_hits: self.rx_prefetch_hits,
            tx_batched_flushes: self.tx_batched_flushes,
        }
    }
}

/// Creates a new `ArkNetEngine` handle (`transport_kind`: 0=Baseline, 1=BatchedMmsg, 2=GsoGro, 3=IoUring, 4=IoUringSqpoll).
/// Returns null on failure. Caller owns the pointer and frees it with `ark_net_destroy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_create(
    transport_kind: u32,
    bind_ip_host_order: u32,
    bind_port_host_order: u16,
    max_batch: u32,
    max_packet_size: u32,
) -> *mut ArkNetEngine {
    let Some(kind) = TransportKind::from_u32(transport_kind) else {
        return std::ptr::null_mut();
    };
    let cfg = TransportConfig {
        bind_addr: PeerAddrV4 {
            ip_host_order: bind_ip_host_order,
            port: bind_port_host_order,
            _pad: 0,
        },
        max_batch: (max_batch as usize).clamp(1, 256),
        max_packet_size: (max_packet_size as usize).clamp(64, 65_536),
        ..Default::default()
    };
    match ArkNetEngine::bind(kind, cfg) {
        Ok(engine) => Box::into_raw(Box::new(engine)),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Destroys an `ArkNetEngine` handle and closes its socket/ring cleanly.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_destroy(engine: *mut ArkNetEngine) {
    if !engine.is_null() {
        let mut boxed = unsafe { Box::from_raw(engine) };
        let _ = boxed.flush_tx();
        drop(boxed);
    }
}

/// Queries the bound local IPv4 port of `engine`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_local_port(engine: *const ArkNetEngine) -> u16 {
    if engine.is_null() {
        return 0;
    }
    unsafe { (*engine).local_addr().port }
}

/// Single-packet RX hook for `libarkfix.so` `recvfrom` interposition.
/// Returns byte count (>= 0), `0` if would-block/empty, or `-1` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_rx_pop_one(
    engine: *mut ArkNetEngine,
    out_buf: *mut u8,
    out_cap: u32,
    out_peer: *mut ArkPeerAddrV4,
) -> c_int {
    if engine.is_null() || out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let eng = unsafe { &mut *engine };
    let buf = unsafe { std::slice::from_raw_parts_mut(out_buf, out_cap as usize) };
    match eng.rx_pop_one(buf) {
        Ok(Some((peer, n))) => {
            if !out_peer.is_null() {
                unsafe { out_peer.write(peer) };
            }
            n as c_int
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}

/// Single-packet TX hook for `libarkfix.so` `sendto` interposition (batched until watermark/flush).
/// Returns byte count queued (>= 0) or `-1` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_tx_push_one(
    engine: *mut ArkNetEngine,
    peer: ArkPeerAddrV4,
    data: *const u8,
    len: u32,
) -> c_int {
    if engine.is_null() || data.is_null() {
        return -1;
    }
    let eng = unsafe { &mut *engine };
    let slice = unsafe { std::slice::from_raw_parts(data, len as usize) };
    match eng.tx_push_one(peer, slice) {
        Ok(n) => n as c_int,
        Err(_) => -1,
    }
}

/// Flushes queued TX packets immediately (invoke at end of `UNetDriver::TickFlush`).
/// Returns number of packets flushed or `-1` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_flush_tx(engine: *mut ArkNetEngine) -> c_int {
    if engine.is_null() {
        return -1;
    }
    let eng = unsafe { &mut *engine };
    match eng.flush_tx() {
        Ok(n) => n as c_int,
        Err(_) => -1,
    }
}

/// Batched send for `arkswarm` / WebTransport relay callers.
/// Returns packets sent or `-1` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_send_batch(
    engine: *mut ArkNetEngine,
    pkts: *const ArkPacketView,
    count: u32,
) -> c_int {
    if engine.is_null() || (count > 0 && pkts.is_null()) {
        return -1;
    }
    let eng = unsafe { &mut *engine };
    let views = if count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(pkts, count as usize) }
    };
    eng.tx_batch.clear();
    let mut sent_total = 0usize;
    for v in views {
        if v.data.is_null() {
            return -1;
        }
        let payload = unsafe { std::slice::from_raw_parts(v.data, v.len as usize) };
        if !eng.tx_batch.push(v.peer, payload) {
            match eng.flush_tx() {
                Ok(n) => sent_total += n,
                Err(_) => return -1,
            }
            if !eng.tx_batch.push(v.peer, payload) {
                return -1;
            }
        }
    }
    match eng.flush_tx() {
        Ok(n) => (sent_total + n) as c_int,
        Err(_) => -1,
    }
}

/// Batched receive for `arkswarm` / WebTransport relay callers.
/// Returns number of packets written into `pkts` (0 if empty) or `-1` on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_recv_batch(
    engine: *mut ArkNetEngine,
    pkts: *mut ArkPacketView,
    max_count: u32,
) -> c_int {
    if engine.is_null() || (max_count > 0 && pkts.is_null()) {
        return -1;
    }
    if max_count == 0 {
        return 0;
    }
    let eng = unsafe { &mut *engine };
    let views = unsafe { std::slice::from_raw_parts_mut(pkts, max_count as usize) };
    let cap = views.len().min(eng.rx_batch.capacity());
    match eng.transport.recv_batch(&mut eng.rx_batch, cap) {
        Ok(n) => {
            for (i, view) in views.iter_mut().enumerate().take(n) {
                let (peer, data) = eng.rx_batch.packet(i);
                let copy_len = data.len().min(view.capacity as usize);
                if !view.data.is_null() && copy_len > 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(data.as_ptr(), view.data, copy_len);
                    }
                }
                view.len = copy_len as u32;
                view.peer = peer;
            }
            n as c_int
        }
        Err(_) => -1,
    }
}

/// Copies current telemetry counters into `out_stats`. Returns `0` on success, `-1` on null ptr.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_net_stats(
    engine: *const ArkNetEngine,
    out_stats: *mut ArkNetStats,
) -> c_int {
    if engine.is_null() || out_stats.is_null() {
        return -1;
    }
    unsafe { out_stats.write((*engine).stats()) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framing::{ArkDatagramFlags, fill_deterministic_payload, verify_deterministic_payload};

    #[test]
    fn cabi_interpose_prefetch_and_batch_flush_roundtrip() {
        let loopback = u32::from_be_bytes([127, 0, 0, 1]);
        unsafe {
            let tx = ark_net_create(TransportKind::BatchedMmsg as u32, loopback, 0, 64, 1500);
            let rx = ark_net_create(TransportKind::BatchedMmsg as u32, loopback, 0, 64, 1500);
            assert!(!tx.is_null());
            assert!(!rx.is_null());

            let rx_port = ark_net_local_port(rx);
            assert_ne!(rx_port, 0);
            let dst = ArkPeerAddrV4::loopback(rx_port);

            let mut pkt = [0u8; 256];
            for seq in 0u32..32 {
                fill_deterministic_payload(&mut pkt, seq, 99, ArkDatagramFlags::PASSTHROUGH_UE);
                let rc = ark_net_tx_push_one(tx, dst, pkt.as_ptr(), pkt.len() as u32);
                assert_eq!(rc, 256);
            }
            let flushed = ark_net_flush_tx(tx);
            assert_eq!(flushed, 32);

            let mut rx_buf = [0u8; 512];
            let mut src_peer = ArkPeerAddrV4::default();
            for expected_seq in 0u32..32 {
                let n = ark_net_rx_pop_one(
                    rx,
                    rx_buf.as_mut_ptr(),
                    rx_buf.len() as u32,
                    &mut src_peer,
                );
                assert_eq!(n, 256);
                assert_eq!(
                    verify_deterministic_payload(&rx_buf[..n as usize]),
                    Ok((expected_seq, 99))
                );
            }

            let mut rx_stats = ArkNetStats::default();
            assert_eq!(ark_net_stats(rx, &mut rx_stats), 0);
            assert_eq!(rx_stats.rx_packets, 32);
            // 1st pop filled prefetch batch (32 pkts); next 31 pops were 0-syscall cache hits!
            assert_eq!(rx_stats.rx_prefetch_hits, 31);

            ark_net_destroy(tx);
            ark_net_destroy(rx);
        }
    }
}
