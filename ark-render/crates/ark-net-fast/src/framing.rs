//! Zero-allocation ARK UDP datagram & batch framing abstraction supporting both raw pass-through payloads (libarkfix.so) and framed relay/swarm packets (arkswarm / WebTransport).

use crate::slab::PacketSlab;
use std::net::{Ipv4Addr, SocketAddrV4};

/// 2-byte magic prefix (`"AK"`) for optional framed ARK relay/swarm packets.
pub const ARK_WIRE_MAGIC: u16 = 0x414B;
/// Wire framing version for relay/swarm datagrams.
pub const ARK_WIRE_VERSION: u8 = 1;
/// Size of `ArkWireHeader` on the wire (16 bytes, naturally aligned).
pub const ARK_WIRE_HEADER_LEN: usize = 16;

/// Compact IPv4 peer address (network-endian-agnostic host-order representation).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PeerAddrV4 {
    /// IPv4 address in host byte order (e.g. `0x7F00_0001` for `127.0.0.1`).
    pub ip_host_order: u32,
    /// UDP port in host byte order.
    pub port: u16,
    /// Explicit padding for C-ABI alignment.
    pub _pad: u16,
}

impl PeerAddrV4 {
    #[inline]
    pub const fn new(ip: [u8; 4], port: u16) -> Self {
        Self {
            ip_host_order: u32::from_be_bytes(ip),
            port,
            _pad: 0,
        }
    }

    #[inline]
    pub const fn loopback(port: u16) -> Self {
        Self::new([127, 0, 0, 1], port)
    }

    #[inline]
    pub fn to_socket_addr_v4(self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::from(self.ip_host_order), self.port)
    }

    #[inline]
    pub fn from_socket_addr_v4(addr: SocketAddrV4) -> Self {
        Self {
            ip_host_order: u32::from(*addr.ip()),
            port: addr.port(),
            _pad: 0,
        }
    }

    #[cfg(target_os = "linux")]
    #[inline]
    pub fn to_sockaddr_in(self) -> crate::sys::SockAddrIn {
        crate::sys::SockAddrIn {
            sin_family: crate::sys::AF_INET as u16,
            sin_port: self.port.to_be(),
            sin_addr: self.ip_host_order.to_be(),
            sin_zero: [0; 8],
        }
    }

    #[cfg(target_os = "linux")]
    #[inline]
    pub fn from_sockaddr_in(sa: &crate::sys::SockAddrIn) -> Self {
        Self {
            ip_host_order: u32::from_be(sa.sin_addr),
            port: u16::from_be(sa.sin_port),
            _pad: 0,
        }
    }
}

/// Bitflags carried in `ArkWireHeader::flags`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkDatagramFlags(pub u8);

impl ArkDatagramFlags {
    pub const NONE: Self = Self(0);
    /// Raw pass-through UE4/UE5 `UNetDriver` payload (no outer relay encapsulation).
    pub const PASSTHROUGH_UE: Self = Self(1 << 0);
    /// Batched/coalesced GSO-eligible flow (multiple datagrams to same peer in one tick).
    pub const GSO_ELIGIBLE: Self = Self(1 << 1);
    /// High-priority combat/input packet (bypass coalescing delay).
    pub const LOW_LATENCY: Self = Self(1 << 2);
    /// WebTransport datagram bridge packet.
    pub const WEBTRANSPORT_RELAY: Self = Self(1 << 3);
}

/// 16-byte compact wire header used by `arkswarm`, WebTransport-to-UDP relay, and parity tests.
/// Note: `libarkfix.so` interposing `ShooterGameServer` operates in raw pass-through mode and
/// never alters UE4's on-the-wire bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkWireHeader {
    pub magic: u16,
    pub version: u8,
    pub flags: u8,
    pub flow_id: u16,
    pub payload_len: u16,
    pub seq: u32,
    pub checksum: u32,
}

impl ArkWireHeader {
    #[inline]
    pub fn encode(&self, out: &mut [u8]) {
        debug_assert!(out.len() >= ARK_WIRE_HEADER_LEN);
        out[0..2].copy_from_slice(&self.magic.to_le_bytes());
        out[2] = self.version;
        out[3] = self.flags;
        out[4..6].copy_from_slice(&self.flow_id.to_le_bytes());
        out[6..8].copy_from_slice(&self.payload_len.to_le_bytes());
        out[8..12].copy_from_slice(&self.seq.to_le_bytes());
        out[12..16].copy_from_slice(&self.checksum.to_le_bytes());
    }

    #[inline]
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < ARK_WIRE_HEADER_LEN {
            return None;
        }
        let magic = u16::from_le_bytes([buf[0], buf[1]]);
        if magic != ARK_WIRE_MAGIC {
            return None;
        }
        let version = buf[2];
        if version != ARK_WIRE_VERSION {
            return None;
        }
        Some(Self {
            magic,
            version,
            flags: buf[3],
            flow_id: u16::from_le_bytes([buf[4], buf[5]]),
            payload_len: u16::from_le_bytes([buf[6], buf[7]]),
            seq: u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
            checksum: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
        })
    }
}

/// Fast 32-bit FNV-1a checksum for deterministic payload integrity verification.
#[inline]
pub fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Fills `buf` (`len >= 16`) with a deterministic, sequence-keyed ARK test datagram containing
/// `ArkWireHeader` + deterministic body bytes + exact FNV-1a checksum over the body.
pub fn fill_deterministic_payload(buf: &mut [u8], seq: u32, flow_id: u16, flags: ArkDatagramFlags) {
    assert!(
        buf.len() >= ARK_WIRE_HEADER_LEN,
        "framed payload must be >= {} bytes",
        ARK_WIRE_HEADER_LEN
    );
    let body_len = buf.len() - ARK_WIRE_HEADER_LEN;
    let body = &mut buf[ARK_WIRE_HEADER_LEN..];
    // Fast xorshift-like deterministic pattern keyed by seq & flow_id
    let mut state = seq
        .wrapping_mul(0x9E37_79B1)
        ^ ((flow_id as u32).wrapping_mul(0x85EB_CA77))
        ^ 0xA5A5_5A5A;
    for chunk in body.chunks_mut(4) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let bytes = state.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    let checksum = fnv1a_32(body);
    let hdr = ArkWireHeader {
        magic: ARK_WIRE_MAGIC,
        version: ARK_WIRE_VERSION,
        flags: flags.0,
        flow_id,
        payload_len: body_len as u16,
        seq,
        checksum,
    };
    hdr.encode(buf);
}

/// Verifies a deterministic framed packet: checks magic, version, length, and full body checksum.
/// Returns `Ok((seq, flow_id))` on exact match, or `Err(reason)` on any corruption/truncation.
pub fn verify_deterministic_payload(buf: &[u8]) -> Result<(u32, u16), &'static str> {
    let hdr = ArkWireHeader::decode(buf).ok_or("invalid magic/version or truncated header")?;
    let expected_total = ARK_WIRE_HEADER_LEN + hdr.payload_len as usize;
    if buf.len() != expected_total {
        return Err("payload length mismatch");
    }
    let body = &buf[ARK_WIRE_HEADER_LEN..];
    let actual_cksum = fnv1a_32(body);
    if actual_cksum != hdr.checksum {
        return Err("checksum mismatch");
    }
    Ok((hdr.seq, hdr.flow_id))
}

/// Metadata for a single packet slot inside a `PacketBatch`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PacketMeta {
    pub peer: PeerAddrV4,
    pub len: u16,
    pub flags: u8,
    pub _pad: u8,
}

/// Pre-allocated batch of UDP datagrams backed by a `PacketSlab`.
/// Reusable across thousands of `send_batch` / `recv_batch` calls with ZERO heap allocations.
pub struct PacketBatch {
    slab: PacketSlab,
    meta: Vec<PacketMeta>,
    len: usize,
}

impl PacketBatch {
    pub fn new(capacity: usize, max_packet_size: usize) -> Self {
        let slab = PacketSlab::new(capacity, max_packet_size);
        let meta = vec![PacketMeta::default(); capacity];
        Self { slab, meta, len: 0 }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.slab.slot_count()
    }

    #[inline]
    pub fn max_packet_size(&self) -> usize {
        self.slab.slot_stride()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    pub fn set_len(&mut self, len: usize) {
        assert!(len <= self.capacity());
        self.len = len;
    }

    /// Pushes one raw datagram into the next free slot. Returns `false` if full or oversized.
    #[inline]
    pub fn push(&mut self, peer: PeerAddrV4, payload: &[u8]) -> bool {
        if self.len >= self.capacity() || payload.len() > self.slab.slot_stride() {
            return false;
        }
        let idx = self.len;
        self.slab.slot_mut(idx)[..payload.len()].copy_from_slice(payload);
        self.meta[idx] = PacketMeta {
            peer,
            len: payload.len() as u16,
            flags: 0,
            _pad: 0,
        };
        self.len += 1;
        true
    }

    /// Reserves the next slot for zero-copy in-place construction.
    #[inline]
    pub fn push_slot_mut(&mut self, peer: PeerAddrV4, payload_len: usize) -> Option<&mut [u8]> {
        if self.len >= self.capacity() || payload_len > self.slab.slot_stride() {
            return None;
        }
        let idx = self.len;
        self.meta[idx] = PacketMeta {
            peer,
            len: payload_len as u16,
            flags: 0,
            _pad: 0,
        };
        self.len += 1;
        Some(&mut self.slab.slot_mut(idx)[..payload_len])
    }

    #[inline]
    pub fn packet(&self, idx: usize) -> (PeerAddrV4, &[u8]) {
        assert!(idx < self.len);
        let m = self.meta[idx];
        (m.peer, &self.slab.slot(idx)[..m.len as usize])
    }

    #[inline]
    pub fn meta(&self) -> &[PacketMeta] {
        &self.meta[..self.len]
    }

    #[inline]
    pub fn meta_all_mut(&mut self) -> &mut [PacketMeta] {
        &mut self.meta
    }

    #[inline]
    pub fn slab(&self) -> &PacketSlab {
        &self.slab
    }

    #[inline]
    pub fn slab_mut(&mut self) -> &mut PacketSlab {
        &mut self.slab
    }

    /// Groups contiguous same-peer, same-size packets into GSO runs `(start_idx, count, seg_len)`.
    /// Any trailing smaller packet with the same peer is legally allowed by Linux `UDP_SEGMENT`
    /// as the final segment of a GSO burst.
    pub fn gso_runs(&self, max_segments: usize, max_total_bytes: usize) -> Vec<(usize, usize, usize)> {
        let mut runs = Vec::new();
        let mut i = 0;
        while i < self.len {
            let peer = self.meta[i].peer;
            let seg_len = self.meta[i].len as usize;
            if seg_len == 0 {
                runs.push((i, 1, 0));
                i += 1;
                continue;
            }
            let mut count = 1usize;
            let mut total_bytes = seg_len;
            while i + count < self.len && count < max_segments {
                let next_m = self.meta[i + count];
                let next_len = next_m.len as usize;
                if next_m.peer != peer || next_len == 0 || next_len > seg_len {
                    break;
                }
                if total_bytes + next_len > max_total_bytes {
                    break;
                }
                total_bytes += next_len;
                count += 1;
                // A shorter final segment must terminate the GSO burst.
                if next_len < seg_len {
                    break;
                }
            }
            runs.push((i, count, seg_len));
            i += count;
        }
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_roundtrip_and_corruption_detection() {
        for &size in &[64usize, 256, 1200] {
            let mut buf = vec![0u8; size];
            fill_deterministic_payload(&mut buf, 42, 7, ArkDatagramFlags::GSO_ELIGIBLE);
            assert_eq!(verify_deterministic_payload(&buf), Ok((42, 7)));

            // Flip one byte in body -> must fail checksum
            buf[size - 1] ^= 0x01;
            assert!(verify_deterministic_payload(&buf).is_err());

            // Restore and corrupt magic -> must fail header decode
            buf[size - 1] ^= 0x01;
            buf[0] ^= 0xFF;
            assert!(verify_deterministic_payload(&buf).is_err());
        }
    }

    #[test]
    fn gso_run_grouping_respects_peer_size_and_limits() {
        let mut batch = PacketBatch::new(128, 1500);
        let p1 = PeerAddrV4::loopback(7777);
        let p2 = PeerAddrV4::loopback(7778);
        let pkt_full = vec![0xABu8; 1200];
        let pkt_short = vec![0xCDu8; 400];

        // 55 packets of 1200 B to p1 -> splits at 54 (64,800 <= 65,507) + 1
        for _ in 0..55 {
            assert!(batch.push(p1, &pkt_full));
        }
        // Short tail packet to p1 joins the 1-packet run -> (54, 2, 1200)
        assert!(batch.push(p1, &pkt_short));
        // Packet to p2 starts a new run -> (56, 1, 1200)
        assert!(batch.push(p2, &pkt_full));

        let runs = batch.gso_runs(64, 65_507);
        assert_eq!(runs, vec![(0, 54, 1200), (54, 2, 1200), (56, 1, 1200)]);
    }
}
