//! UE 4.5 / ARK reliable UDP packet framing, ACK/NAK recovery, channel state, and partial
//! bunch splitting/reassembly (`UNetConnection` / `UChannel`).
//!
//! Wire constants verified against `ShooterGameServer.pdb`:
//! - `UNetConnection::ReceivedPacket` (`0x025f4c60`): `MAX_PACKET_ID = 0x4000` (16384).
//! - `UNetConnection::SendRawBunch` (`0x025f5e40`):
//!   - `MAX_CHANNELS = 0x2800` (10240 — ARK expanded from stock UE4's 1024)
//!   - `MAX_CH_SEQUENCE = 0x2000` (8192 — ARK expanded from stock UE4's 1024)
//!   - `CHTYPE_MAX = 8`
//!   - Bunch header bit order: `bControl`, [if control: `bOpen`, `bClose`, [if close: `bDormant`]],
//!     `bReliable`, `ChIndex`, `bHasGUIDs`, `bHasMustBeMappedGUIDs`, `bPartial`,
//!     [if reliable || partial: `ChSequence`, [if partial: `bPartialInitial`, `bPartialFinal`]],
//!     [if reliable || open: `ChType`], `NumBits` (`WriteIntWrapped(_, max_packet * 8)`), payload bits.
//! - `UNetConnection::FlushNet` (`0x025f4600`): trailing `1` termination bit + zero-padding.

use crate::bitstream::{BitReader, BitWriter};
use crate::netguid::PackageMapClient;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// Packet sequence modulus (`0x4000`, verified at `0x025f4ce2`).
pub const MAX_PACKET_ID: u32 = 0x4000;
/// Maximum simultaneous channels per connection (`0x2800` = 10240, verified at `0x025f5fa6`).
pub const MAX_CHANNELS: u32 = 0x2800;
/// Reliable channel sequence modulus (`0x2000` = 8192, verified at `0x025f5ffd`).
pub const MAX_CH_SEQUENCE: u32 = 0x2000;
/// Channel type enum bound (`8`, verified at `0x025f604d`).
pub const CHTYPE_MAX: u32 = 8;
/// Default UE 4.5 UDP packet MTU in bytes (matches `MaxPacket` = 512..1024).
pub const DEFAULT_MAX_PACKET_BYTES: usize = 512;
/// Maximum reliable unacked bunches in flight per channel (`RELIABLE_BUFFER`).
pub const RELIABLE_BUFFER_LIMIT: usize = 256;
/// Control channel is always channel index 0.
pub const CONTROL_CHANNEL_INDEX: u32 = 0;

/// 16-byte ARK raw-UDP pre-connection handshake magic verified at `UIpNetDriver::TickDispatch`
/// (`0x024323a0`, `.rdata` `0x1448D73B8`).
pub const ARK_PRECONNECT_MAGIC: [u8; 16] = [
    0xF5, 0x4F, 0xA4, 0xFF, 0xBA, 0x13, 0x22, 0x7E,
    0x37, 0x11, 0xF8, 0xA4, 0x42, 0x2D, 0x95, 0x1D,
];
/// Minimum length of an ARK raw-UDP pre-connection handshake packet (`0x9C` = 156 bytes, `0x02432372`).
pub const ARK_PRECONNECT_MIN_LEN: usize = 0x9C;
/// Maximum length of an ARK raw-UDP pre-connection handshake packet (`0x240` = 576 bytes, `0x02432366`).
pub const ARK_PRECONNECT_MAX_LEN: usize = 0x240;
/// Current live ASE dedicated server BuildId verified in `UIpNetDriver::TickDispatch` (`0x024323e6`)
/// and `UWorld::NotifyControlMessage` (`0x02751151`): `361` (`0x169`, v361.7).
pub const ARK_BUILD_ID: u32 = 0x169;

/// Parsed ARK raw-UDP pre-connection handshake packet (`UIpNetDriver::TickDispatch`, `0x02432351`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkPreconnectPacket {
    pub build_id: u32,
    pub has_hmac: bool,
    pub tiny_token: u32,
}

/// Parses an incoming raw UDP datagram as an ARK pre-connection handshake packet if it matches
/// `UIpNetDriver::TickDispatch`'s exact magic/length checks (`0x02432372..0x024324a5`).
pub fn parse_ark_preconnect(raw: &[u8]) -> Option<ArkPreconnectPacket> {
    if raw.len() < ARK_PRECONNECT_MIN_LEN || raw.len() > ARK_PRECONNECT_MAX_LEN {
        return None;
    }
    if raw[0x40..0x50] != ARK_PRECONNECT_MAGIC {
        return None;
    }
    // Reject HTTP reflection probes (`"HTTP/1.1"`, verified at `0x02432467`).
    if raw.windows(8).any(|w| w == b"HTTP/1.1") {
        return None;
    }
    let build_id = u32::from_le_bytes(raw[0x50..0x54].try_into().ok()?);
    let has_hmac = raw[0x54..0x68].iter().any(|&b| b != 0);
    let tiny_token = if has_hmac {
        u32::from_le_bytes(raw[0x84..0x88].try_into().ok()?)
    } else {
        0
    };
    Some(ArkPreconnectPacket { build_id, has_hmac, tiny_token })
}

/// Builds a valid 156-byte (`0x9C`) ARK raw-UDP pre-connection handshake packet accepted by stock
/// `ShooterGameServer` (`UIpNetDriver::TickDispatch`, zero-HMAC fast path at `0x0243243c`).
pub fn build_ark_preconnect(build_id: u32) -> Vec<u8> {
    let mut pkt = vec![0u8; ARK_PRECONNECT_MIN_LEN];
    pkt[0x40..0x50].copy_from_slice(&ARK_PRECONNECT_MAGIC);
    pkt[0x50..0x54].copy_from_slice(&build_id.to_le_bytes());
    pkt
}

/// UE 4.5 `EChannelType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ChannelType {
    None = 0,
    Control = 1,
    Actor = 2,
    File = 3,
    Voice = 4,
}

impl ChannelType {
    pub fn from_u32(v: u32) -> Result<Self, String> {
        match v {
            0 => Ok(Self::None),
            1 => Ok(Self::Control),
            2 => Ok(Self::Actor),
            3 => Ok(Self::File),
            4 => Ok(Self::Voice),
            other => Err(format!("unknown UE4 channel type {other}")),
        }
    }
}

/// One framed bunch (either complete or a partial chunk).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bunch {
    pub ch_index: u32,
    pub ch_type: ChannelType,
    pub ch_sequence: i32,
    pub open: bool,
    pub close: bool,
    pub dormant: bool,
    pub reliable: bool,
    pub partial: bool,
    pub partial_initial: bool,
    pub partial_final: bool,
    pub has_guids: bool,
    pub has_must_be_mapped_guids: bool,
    pub num_bits: usize,
    pub data: Vec<u8>,
}

impl Bunch {
    pub fn new(ch_index: u32, ch_type: ChannelType, reliable: bool, payload: BitWriter) -> Self {
        let num_bits = payload.num_bits();
        Self {
            ch_index,
            ch_type,
            ch_sequence: 0,
            open: false,
            close: false,
            dormant: false,
            reliable,
            partial: false,
            partial_initial: false,
            partial_final: false,
            has_guids: false,
            has_must_be_mapped_guids: false,
            num_bits,
            data: payload.into_bytes(),
        }
    }

    pub fn reader(&self) -> Result<BitReader<'_>, String> {
        BitReader::new(&self.data, self.num_bits)
    }

    /// Writes the exact `UNetConnection::SendRawBunch` (`0x025f5f30..0x025f6077`) header + payload.
    pub fn write_to(&self, w: &mut BitWriter, max_packet_bits: u32) {
        self.write_header(w, max_packet_bits);
        w.write_bits(&self.data, self.num_bits);
    }

    fn write_header(&self, w: &mut BitWriter, max_packet_bits: u32) {
        let control = self.open || self.close;
        w.write_bit(control);
        if control {
            w.write_bit(self.open);
            w.write_bit(self.close);
            if self.close {
                w.write_bit(self.dormant);
            }
        }
        w.write_bit(self.reliable);
        w.write_int_wrapped(self.ch_index, MAX_CHANNELS);
        w.write_bit(self.has_guids);
        w.write_bit(self.has_must_be_mapped_guids);
        w.write_bit(self.partial);
        if self.reliable || self.partial {
            let seq = (self.ch_sequence as u32) & (MAX_CH_SEQUENCE - 1);
            w.write_int_wrapped(seq, MAX_CH_SEQUENCE);
            if self.partial {
                w.write_bit(self.partial_initial);
                w.write_bit(self.partial_final);
            }
        }
        if self.reliable || self.open {
            w.write_int_wrapped(self.ch_type as u32, CHTYPE_MAX);
        }
        w.write_int_wrapped(self.num_bits as u32, max_packet_bits);
    }

    /// Reads one bunch header + payload matching `UNetConnection::ReceivedPacket` (`0x025f50dc`).
    pub fn read_from(r: &mut BitReader<'_>, max_packet_bits: u32, fallback_ch_type: ChannelType) -> Result<Self, String> {
        let control = r.read_bit()?;
        let (open, close, dormant) = if control {
            let open = r.read_bit()?;
            let close = r.read_bit()?;
            let dormant = if close { r.read_bit()? } else { false };
            (open, close, dormant)
        } else {
            (false, false, false)
        };
        let reliable = r.read_bit()?;
        let ch_index = r.read_int_wrapped(MAX_CHANNELS)?;
        let has_guids = r.read_bit()?;
        let has_must_be_mapped_guids = r.read_bit()?;
        let partial = r.read_bit()?;
        let (ch_sequence, partial_initial, partial_final) = if reliable || partial {
            let raw_seq = r.read_int_wrapped(MAX_CH_SEQUENCE)? as i32;
            let (pi, pf) = if partial {
                (r.read_bit()?, r.read_bit()?)
            } else {
                (false, false)
            };
            (raw_seq, pi, pf)
        } else {
            (0, false, false)
        };
        let ch_type = if reliable || open {
            ChannelType::from_u32(r.read_int_wrapped(CHTYPE_MAX)?)?
        } else {
            fallback_ch_type
        };
        let num_bits = r.read_int_wrapped(max_packet_bits)? as usize;
        let data = r.read_bits(num_bits)?;
        Ok(Self {
            ch_index,
            ch_type,
            ch_sequence,
            open,
            close,
            dormant,
            reliable,
            partial,
            partial_initial,
            partial_final,
            has_guids,
            has_must_be_mapped_guids,
            num_bits,
            data,
        })
    }
}

/// Unwraps a modulo-`modulus` sequence number relative to `reference` (UE4 `MakeRelative`,
/// verified at `0x025f4cf9..0x025f4d10`: `ref - half + ((val - ref - half) & (modulus - 1))`).
#[inline]
pub fn make_relative(value: i32, reference: i32, modulus: i32) -> i32 {
    debug_assert!(modulus > 0 && (modulus as u32).is_power_of_two());
    let half = modulus >> 1;
    let mask = modulus - 1;
    reference - half + ((value.wrapping_sub(reference).wrapping_sub(half)) & mask)
}

/// State of a single logical channel (`UChannel`).
#[derive(Clone, Debug)]
pub struct ChannelState {
    pub ch_index: u32,
    pub ch_type: ChannelType,
    pub open: bool,
    pub open_acked: bool,
    pub open_packet_id: Option<i32>,
    pub closing: bool,
    pub dormant: bool,
    pub in_reliable: i32,
    pub out_reliable: i32,
    /// Out-of-order incoming reliable bunches waiting for `in_reliable + 1`.
    in_rec: BTreeMap<i32, Bunch>,
    /// Partial bunch currently being reassembled.
    in_partial: Option<PartialAssembly>,
    /// Unacked outgoing reliable bunches keyed by `ch_sequence`.
    out_rec: BTreeMap<i32, SentReliableBunch>,
}

#[derive(Clone, Debug)]
struct PartialAssembly {
    base: Bunch,
    bits: BitWriter,
    export_count: i32,
    export_generation: i32,
    export_entries: BitWriter,
    next_seq: i32,
}

#[derive(Clone, Debug)]
struct SentReliableBunch {
    bunch: Bunch,
    packet_id: i32,
    acked: bool,
    needs_resend: bool,
}

impl ChannelState {
    pub fn new(ch_index: u32, ch_type: ChannelType) -> Self {
        Self {
            ch_index,
            ch_type,
            open: true,
            open_acked: false,
            open_packet_id: None,
            closing: false,
            dormant: false,
            in_reliable: 0,
            out_reliable: 0,
            in_rec: BTreeMap::new(),
            in_partial: None,
            out_rec: BTreeMap::new(),
        }
    }

    pub fn unacked_reliable_count(&self) -> usize {
        self.out_rec.len()
    }

    /// Reassembles partial bunches and delivers complete bunches strictly in order for reliable streams.
    fn receive_bunch(&mut self, mut bunch: Bunch, delivered: &mut Vec<Bunch>) -> Result<(), String> {
        if bunch.reliable {
            let seq = make_relative(bunch.ch_sequence, self.in_reliable, MAX_CH_SEQUENCE as i32);
            bunch.ch_sequence = seq;
            if seq <= self.in_reliable {
                // Duplicate of an already-processed reliable bunch; drop silently.
                return Ok(());
            }
            if seq > self.in_reliable + 1 {
                // Arrived out of order; buffer until preceding sequences arrive.
                self.in_rec.entry(seq).or_insert(bunch);
                return Ok(());
            }
            // In-order reliable bunch: process it and drain any buffered successors.
            self.in_reliable = seq;
            self.process_sequenced_bunch(bunch, delivered)?;
            while let Some(next) = self.in_rec.remove(&(self.in_reliable + 1)) {
                self.in_reliable = next.ch_sequence;
                self.process_sequenced_bunch(next, delivered)?;
            }
            Ok(())
        } else {
            if bunch.partial {
                let ref_seq = self
                    .in_partial
                    .as_ref()
                    .map(|a| a.next_seq - 1)
                    .unwrap_or(0);
                let seq = make_relative(bunch.ch_sequence, ref_seq, MAX_CH_SEQUENCE as i32);
                bunch.ch_sequence = seq;
            }
            self.process_sequenced_bunch(bunch, delivered)
        }
    }

    fn process_sequenced_bunch(&mut self, bunch: Bunch, delivered: &mut Vec<Bunch>) -> Result<(), String> {
        // A channel is used again for another actor once its last one is gone.
        if bunch.open {
            (self.open, self.closing, self.dormant) = (true, false, false);
        }
        if !bunch.partial {
            if bunch.close {
                self.closing = true;
                self.dormant = bunch.dormant;
                self.open = false;
            }
            delivered.push(bunch);
            return Ok(());
        }

        if bunch.partial_initial {
            let mut bits = BitWriter::with_bit_capacity(bunch.num_bits * 2);
            let mut export_count = 0i32;
            let mut export_generation = 0i32;
            let mut export_entries = BitWriter::new();
            if bunch.has_guids {
                let inspected =
                    PackageMapClient::inspect_export_block(&bunch.data, bunch.num_bits)?;
                let mut r = BitReader::new(&bunch.data, bunch.num_bits)?;
                let _ = r.read_bits(64)?; // skip count + generation
                if inspected.body_start > 64 {
                    let entry_bits = r.read_bits(inspected.body_start - 64)?;
                    export_entries.write_bits(&entry_bits, inspected.body_start - 64);
                }
                export_count = inspected.entry_ranges.len() as i32;
                export_generation = inspected.generation;
                let rem = bunch.num_bits.saturating_sub(inspected.body_start);
                if rem > 0 {
                    let body = r.read_bits(rem)?;
                    bits.write_bits(&body, rem);
                }
            } else {
                bits.write_bits(&bunch.data, bunch.num_bits);
            }
            let next_seq = bunch.ch_sequence + 1;
            let mut base = bunch;
            base.partial = false;
            base.partial_initial = false;
            base.partial_final = false;
            base.has_guids = false;
            self.in_partial = Some(PartialAssembly {
                base,
                bits,
                export_count,
                export_generation,
                export_entries,
                next_seq,
            });
            return Ok(());
        }

        let Some(ref mut asm) = self.in_partial else {
            // Orphan partial chunk (e.g. initial unreliable chunk dropped); ignore safely.
            return Ok(());
        };
        if bunch.ch_sequence != asm.next_seq {
            if !bunch.reliable {
                // Unreliable partial lost a piece; abandon partial.
                self.in_partial = None;
                return Ok(());
            }
            return Err(format!(
                "channel {} partial sequence gap: expected {}, got {}",
                self.ch_index, asm.next_seq, bunch.ch_sequence
            ));
        }
        if bunch.has_guids {
            let inspected =
                PackageMapClient::inspect_export_block(&bunch.data, bunch.num_bits)?;
            let mut r = BitReader::new(&bunch.data, bunch.num_bits)?;
            let _ = r.read_bits(64)?;
            if inspected.body_start > 64 {
                let entry_bits = r.read_bits(inspected.body_start - 64)?;
                asm.export_entries.write_bits(&entry_bits, inspected.body_start - 64);
            }
            asm.export_count += inspected.entry_ranges.len() as i32;
            asm.export_generation = inspected.generation;
            let rem = bunch.num_bits.saturating_sub(inspected.body_start);
            if rem > 0 {
                let body = r.read_bits(rem)?;
                asm.bits.write_bits(&body, rem);
            }
        } else {
            asm.bits.write_bits(&bunch.data, bunch.num_bits);
        }
        asm.next_seq += 1;
        asm.base.close |= bunch.close;
        asm.base.dormant |= bunch.dormant;
        asm.base.has_must_be_mapped_guids |= bunch.has_must_be_mapped_guids;

        if bunch.partial_final {
            let finished = self.in_partial.take().unwrap();
            let mut full = finished.base;
            if finished.export_count > 0 {
                let mut combined = BitWriter::with_bit_capacity(
                    64 + finished.export_entries.num_bits() + finished.bits.num_bits(),
                );
                combined.write_i32(finished.export_count);
                combined.write_i32(finished.export_generation);
                combined.write_bitwriter(&finished.export_entries);
                combined.write_bitwriter(&finished.bits);
                full.has_guids = true;
                full.num_bits = combined.num_bits();
                full.data = combined.into_bytes();
            } else {
                full.has_guids = false;
                full.num_bits = finished.bits.num_bits();
                full.data = finished.bits.into_bytes();
            }
            if full.close {
                self.closing = true;
                self.dormant = full.dormant;
                self.open = false;
            }
            delivered.push(full);
        }
        Ok(())
    }
}

/// Summary of events produced while processing one incoming UDP datagram.
#[derive(Clone, Debug, Default)]
pub struct PacketReceiveResult {
    pub packet_id: i32,
    pub acked_packets: Vec<i32>,
    pub naked_packets: Vec<i32>,
    pub delivered_bunches: Vec<Bunch>,
    pub closed_channels: Vec<(u32, bool)>,
}

/// Per-client UE 4.5 reliable UDP connection (`UNetConnection`).
#[derive(Clone, Debug)]
pub struct NetConnection {
    pub max_packet_bytes: usize,
    /// Enable symmetric ARK 16th-packet ACK ping-hash (for backward compatibility in unit tests).
    /// Prefer asymmetric [`Self::recv_ark_ack_hash`] / [`Self::send_ark_ack_hash`], which match
    /// stock `ShooterGameServer` (`UNetConnection::ReceivedPacket` `0x025f4e7c` & `SendAck` `0x025f5da8`):
    /// only Client -> Server ACKs carry the 16th-packet hash bit.
    pub ark_ack_hash_enabled: bool,
    /// Read 1-bit `has_hash` (+ optional `u32`) on incoming ACKs with `ack_id % 16 == 0`
    /// (`true` for real stock server receiving from `ShooterGame.exe`).
    pub recv_ark_ack_hash: bool,
    /// Write 1-bit `has_hash` (+ optional `u32`) on outgoing ACKs with `ack_id % 16 == 0`
    /// (`true` for real stock client sending to `ShooterGameServer`).
    pub send_ark_ack_hash: bool,
    /// Strip 4-byte `PerPacketTinyToken` prefix on raw UDP packets (`UNetConnection +0x341ec`,
    /// `ReceivedRawPacket` `0x025f43ce..0x025f4493`).
    pub using_per_packet_tiny_token: bool,
    pub in_packet_id: i32,
    pub out_packet_id: i32,
    pub out_ack_packet_id: i32,
    /// Pending ACK packet IDs to piggyback on the next outgoing packet.
    pending_acks: VecDeque<i32>,
    /// Queued bunches waiting to be packed into outgoing UDP packets.
    queued_bunches: VecDeque<Bunch>,
    /// Active channels indexed by `ch_index`.
    channels: HashMap<u32, ChannelState>,
    /// Only an outstanding open or reliable bunch can react to an ACK.
    /// Keep channel history intact without revisiting every past actor on every packet.
    awaiting_ack: BTreeSet<u32>,
    /// Separate sequence counter for unreliable partial bunches (`UNetConnection+0x100C` in
    /// `UChannel::SendBunch @ 0x02a5683e`), never colliding with per-channel `out_reliable`.
    out_unreliable_partial_seq: i32,
    /// Outgoing packet timestamps (`packet_id -> send_time_secs`) for RTT calculation.
    sent_times: HashMap<i32, f64>,
    /// ARK 16th-packet hash table (`(packet_id % MAX_PACKET_ID) / 16 -> hash`).
    packet_hashes: HashMap<i32, u32>,
    /// Current negotiated bandwidth cap in bytes/sec (`CurrentNetSpeed`).
    pub current_net_speed: u32,
    /// Remaining queued bits in the leaky-bucket shaper (`QueuedBits`).
    pub queued_bits: i64,
    /// Running stats.
    pub stats: ConnectionStats,
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionStats {
    pub packets_sent: u64,
    pub packets_received: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub packets_lost_in: u64,
    pub packets_lost_out: u64,
    pub bunches_retransmitted: u64,
    pub avg_rtt_secs: f64,
    pub last_recv_time: f64,
    pub last_send_time: f64,
}

impl NetConnection {
    pub fn new() -> Self {
        let mut channels = HashMap::new();
        channels.insert(CONTROL_CHANNEL_INDEX, ChannelState::new(CONTROL_CHANNEL_INDEX, ChannelType::Control));
        Self {
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            ark_ack_hash_enabled: false,
            recv_ark_ack_hash: false,
            send_ark_ack_hash: false,
            using_per_packet_tiny_token: false,
            // Verified against `UNetConnection::UNetConnection` (`0x025f2ed6..0x025f2ee6`):
            // InPacketId = -1, OutPacketId = 0, OutAckPacketId = -1.
            in_packet_id: -1,
            out_packet_id: 0,
            out_ack_packet_id: -1,
            pending_acks: VecDeque::new(),
            queued_bunches: VecDeque::new(),
            channels,
            awaiting_ack: BTreeSet::new(),
            out_unreliable_partial_seq: 0,
            sent_times: HashMap::new(),
            packet_hashes: HashMap::new(),
            current_net_speed: 100_000,
            queued_bits: 0,
            stats: ConnectionStats::default(),
        }
    }

    /// Creates a connection configured identically to a stock `ShooterGameServer` server-side
    /// `UNetConnection` (`recv_ark_ack_hash = true`, `send_ark_ack_hash = false`, `MaxPacket = 512`
    /// so `Bunch.NumBits` serializes with `max_packet_bits = 4096` matching the client).
    pub fn new_ark_server() -> Self {
        let mut c = Self::new();
        c.recv_ark_ack_hash = true;
        c
    }

    /// Creates a connection configured identically to a stock `ShooterGame.exe` client-side
    /// `UNetConnection` (`send_ark_ack_hash = true`, `recv_ark_ack_hash = false`).
    pub fn new_ark_client() -> Self {
        let mut c = Self::new();
        c.send_ark_ack_hash = true;
        c
    }

    #[inline]
    fn should_send_ark_ack_hash(&self) -> bool {
        self.send_ark_ack_hash || self.ark_ack_hash_enabled
    }

    #[inline]
    fn should_recv_ark_ack_hash(&self) -> bool {
        self.recv_ark_ack_hash || self.ark_ack_hash_enabled
    }

    /// Enqueues a packet ACK explicitly (used when flushing control replies before queuing the
    /// incoming packet's ACK, matching `UNetConnection::ReceivedPacket`).
    pub fn queue_ack(&mut self, packet_id: i32) {
        self.pending_acks.push_back(packet_id);
    }

    pub fn max_packet_bits(&self) -> u32 {
        (self.max_packet_bytes * 8) as u32
    }

    /// Maximum payload bits that fit inside one single bunch after packet + bunch headers.
    pub fn max_single_bunch_bits(&self) -> usize {
        // Reserve 64 bytes (512 bits) for packet header, ACKs, bunch header, and termination bit.
        self.max_packet_bytes.saturating_sub(64).max(64) * 8
    }

    /// ASE UNetConnection::Tick (0x025f6afb) charges whole bytes and caps
    /// unused credit at twice this tick's allowance, not a fixed time window.
    pub fn tick_bandwidth(&mut self, dt: f64) {
        let bytes = self.current_net_speed as f32 * dt.max(0.0) as f32;
        let drain = i64::from(bytes as i32) * 8;
        let credit = i64::from((bytes * 2.0) as i32) * 8;
        self.queued_bits = (self.queued_bits - drain).max(-credit);
    }

    // Use the same framing and packet boundaries both to check readiness
    // and to send. A size probe writes only headers, never payload bytes.
    fn frame_packet(
        &self,
        packet_id: i32,
        ack_start: usize,
        bunch_start: usize,
        mut output: Option<&mut BitWriter>,
    ) -> (usize, usize, usize) {
        let budget = (self.max_packet_bytes * 8).saturating_sub(8);
        let mut header = BitWriter::with_bit_capacity(80);
        header.write_int_wrapped((packet_id as u32) & (MAX_PACKET_ID - 1), MAX_PACKET_ID);
        let send_hash = self.should_send_ark_ack_hash();
        let mut acks = 0;
        for &id in self.pending_acks.iter().skip(ack_start) {
            let hash = send_hash && (id & 15) == 0;
            let reserved = if hash { 48 } else { 16 };
            if header.num_bits() + reserved > budget {
                break;
            }
            header.write_bit(true);
            header.write_int_wrapped((id as u32) & (MAX_PACKET_ID - 1), MAX_PACKET_ID);
            if hash {
                let value = self.packet_hashes.get(&((id & (MAX_PACKET_ID as i32 - 1)) >> 4));
                header.write_bit(value.is_some());
                if let Some(&h) = value {
                    header.write_u32(h);
                }
            }
            acks += 1;
        }
        let mut bits = header.num_bits();
        if let Some(w) = &mut output {
            w.write_bitwriter(&header);
        }
        let mut bunches = 0;
        for b in self.queued_bunches.iter().skip(bunch_start) {
            header.reset();
            header.write_bit(false);
            b.write_header(&mut header, self.max_packet_bits());
            let next = bits + header.num_bits() + b.num_bits;
            if next > budget && (bunches != 0 || bits > 20) {
                break;
            }
            if let Some(w) = &mut output {
                w.write_bitwriter(&header);
                w.write_bits(&b.data, b.num_bits);
            }
            bits = next;
            bunches += 1;
        }
        (bits, acks, bunches)
    }

    /// ASE UNetConnection::IsNetReady(false) adds ceil(SendBuffer.Num / 8)
    /// to QueuedBytes. Rust defers framing, so account for completed packets
    /// with termination bits and only the last, still open packet without one.
    /// Stock `UNetConnection::IsNetReady`
    pub fn is_net_ready(&self, saturate: bool) -> bool {
        if saturate {
            return true;
        }
        let mut debt = self.queued_bits;
        let (mut ack, mut bunch) = (0, 0);
        while ack < self.pending_acks.len() || bunch < self.queued_bunches.len() {
            if debt >= 0 {
                return false;
            }
            let (bits, a, b) = self.frame_packet(self.out_packet_id, ack, bunch, None);
            if a + b == 0 {
                return false;
            }
            ack += a;
            bunch += b;
            let full = ack < self.pending_acks.len() || bunch < self.queued_bunches.len();
            debt += (bits + usize::from(full)).div_ceil(8) as i64 * 8;
        }
        debt <= 0
    }

    pub fn open_channel(&mut self, ch_index: u32, ch_type: ChannelType) -> &mut ChannelState {
        self.channels.entry(ch_index).or_insert_with(|| ChannelState::new(ch_index, ch_type))
    }

    pub fn channel(&self, ch_index: u32) -> Option<&ChannelState> {
        self.channels.get(&ch_index)
    }

    pub fn channel_mut(&mut self, ch_index: u32) -> Option<&mut ChannelState> {
        self.channels.get_mut(&ch_index)
    }

    pub fn close_channel(&mut self, ch_index: u32, dormant: bool) -> Result<(), String> {
        let ch_type = self
            .channels
            .get(&ch_index)
            .ok_or_else(|| format!("channel {ch_index} not open"))?
            .ch_type;
        let mut bunch = Bunch::new(ch_index, ch_type, true, BitWriter::new());
        bunch.close = true;
        bunch.dormant = dormant;
        self.send_bunch(bunch)
    }

    /// Number of unacknowledged reliable bunches currently in flight on `ch_index`.
    pub fn channel_reliable_in_flight(&self, ch_index: u32) -> usize {
        self.channels.get(&ch_index).map(|ch| ch.out_rec.len()).unwrap_or(0)
    }

    /// Queues a bunch for transmission, splitting oversized bunches into `bPartial` chunks
    /// (`UChannel::SendBunch`).
    pub fn send_bunch(&mut self, mut bunch: Bunch) -> Result<(), String> {
        let max_bits = self.max_single_bunch_bits();
        let ch = self.channels.entry(bunch.ch_index).or_insert_with(|| ChannelState::new(bunch.ch_index, bunch.ch_type));
        if bunch.reliable && ch.out_rec.len() >= RELIABLE_BUFFER_LIMIT {
            return Err(format!("channel {} reliable send buffer overflow ({})", bunch.ch_index, ch.out_rec.len()));
        }

        if bunch.num_bits <= max_bits {
            if bunch.reliable {
                ch.out_reliable += 1;
                bunch.ch_sequence = ch.out_reliable;
            }
            self.queued_bunches.push_back(bunch);
            return Ok(());
        }

        // Split oversized bunch into partial chunks.
        // When `has_guids` is set, UE 4.5 (`UChannel::ReceivedRawBunch`) reads the leading
        // `ReceiveNetGUIDBunch` export block from each raw fragment BEFORE partial reassembly,
        // so we never slice an export entry mid-stream: batch export entries into complete
        // export-only leading partial fragments, followed by body partial fragments.
        if bunch.has_guids {
            let inspected =
                PackageMapClient::inspect_export_block(&bunch.data, bunch.num_bits)?;
            let mut reader = BitReader::new(&bunch.data, bunch.num_bits)?;
            let _ = reader.read_bits(64)?; // skip count + generation

            let mut entry_blobs: Vec<(Vec<u8>, usize)> = Vec::with_capacity(inspected.entry_ranges.len());
            for (start, end) in inspected.entry_ranges {
                let len = end - start;
                let bytes = reader.read_bits(len)?;
                entry_blobs.push((bytes, len));
            }

            let mut export_batches: Vec<(Vec<u8>, usize)> = Vec::new();
            let mut idx = 0usize;
            while idx < entry_blobs.len() {
                let mut batch_count = 0i32;
                let mut batch_bits = 64usize;
                let mut end = idx;
                while end < entry_blobs.len() {
                    let entry_len = entry_blobs[end].1;
                    if batch_count > 0 && batch_bits + entry_len > max_bits {
                        break;
                    }
                    batch_bits += entry_len;
                    batch_count += 1;
                    end += 1;
                }
                let mut w = BitWriter::with_bit_capacity(batch_bits);
                w.write_i32(batch_count);
                w.write_i32(inspected.generation);
                for (bytes, len) in &entry_blobs[idx..end] {
                    w.write_bits(bytes, *len);
                }
                let nbits = w.num_bits();
                export_batches.push((w.into_bytes(), nbits));
                idx = end;
            }

            let body_total = bunch.num_bits.saturating_sub(inspected.body_start);
            let body_chunks_count = if body_total == 0 {
                0
            } else {
                body_total.div_ceil(max_bits)
            };
            let total_frags = export_batches.len() + body_chunks_count;
            let mut frag_idx = 0usize;

            for (data, num_bits) in export_batches {
                let is_first = frag_idx == 0;
                let is_last = frag_idx + 1 == total_frags;
                frag_idx += 1;

                let seq = if bunch.reliable {
                    ch.out_reliable += 1;
                    ch.out_reliable
                } else {
                    self.out_unreliable_partial_seq += 1;
                    self.out_unreliable_partial_seq
                };
                let part = Bunch {
                    ch_index: bunch.ch_index,
                    ch_type: bunch.ch_type,
                    ch_sequence: seq,
                    open: is_first && bunch.open,
                    close: is_last && bunch.close,
                    dormant: is_last && bunch.dormant,
                    reliable: bunch.reliable,
                    partial: total_frags > 1,
                    partial_initial: total_frags > 1 && is_first,
                    partial_final: total_frags > 1 && is_last,
                    has_guids: true,
                    has_must_be_mapped_guids: is_first && bunch.has_must_be_mapped_guids,
                    num_bits,
                    data,
                };
                self.queued_bunches.push_back(part);
            }

            let mut remaining = body_total;
            while remaining > 0 {
                let take = remaining.min(max_bits);
                let chunk_data = reader.read_bits(take)?;
                remaining -= take;
                let is_first = frag_idx == 0;
                let is_last = remaining == 0;
                frag_idx += 1;

                let seq = if bunch.reliable {
                    ch.out_reliable += 1;
                    ch.out_reliable
                } else {
                    self.out_unreliable_partial_seq += 1;
                    self.out_unreliable_partial_seq
                };
                let part = Bunch {
                    ch_index: bunch.ch_index,
                    ch_type: bunch.ch_type,
                    ch_sequence: seq,
                    open: is_first && bunch.open,
                    close: is_last && bunch.close,
                    dormant: is_last && bunch.dormant,
                    reliable: bunch.reliable,
                    partial: total_frags > 1,
                    partial_initial: total_frags > 1 && is_first,
                    partial_final: total_frags > 1 && is_last,
                    has_guids: false,
                    has_must_be_mapped_guids: is_first && bunch.has_must_be_mapped_guids,
                    num_bits: take,
                    data: chunk_data,
                };
                self.queued_bunches.push_back(part);
            }
            return Ok(());
        }

        let mut reader = BitReader::new(&bunch.data, bunch.num_bits)?;
        let total_bits = bunch.num_bits;
        let mut remaining = total_bits;
        let mut chunk_idx = 0usize;
        while remaining > 0 {
            let take = remaining.min(max_bits);
            let chunk_data = reader.read_bits(take)?;
            remaining -= take;
            let is_first = chunk_idx == 0;
            let is_last = remaining == 0;
            chunk_idx += 1;

            let seq = if bunch.reliable {
                ch.out_reliable += 1;
                ch.out_reliable
            } else {
                self.out_unreliable_partial_seq += 1;
                self.out_unreliable_partial_seq
            };
            let part = Bunch {
                ch_index: bunch.ch_index,
                ch_type: bunch.ch_type,
                ch_sequence: seq,
                open: is_first && bunch.open,
                close: is_last && bunch.close,
                dormant: is_last && bunch.dormant,
                reliable: bunch.reliable,
                partial: true,
                partial_initial: is_first,
                partial_final: is_last,
                has_guids: false,
                has_must_be_mapped_guids: is_first && bunch.has_must_be_mapped_guids,
                num_bits: take,
                data: chunk_data,
            };
            self.queued_bunches.push_back(part);
        }
        Ok(())
    }

    /// Number of queued outbound bunches still waiting to be framed into UDP datagrams.
    pub fn queued_bunches_len(&self) -> usize {
        self.queued_bunches.len()
    }

    /// Flushes all queued bunches, retransmits any NAKed reliable bunches, and piggybacks pending ACKs
    /// into one or more wire-ready UDP datagrams.
    /// Stock `UNetConnection::FlushNet`
    pub fn flush_net(&mut self, now_secs: f64) -> Vec<(i32, Vec<u8>)> {
        self.flush_net_capped(now_secs, usize::MAX)
    }

    /// Like [`Self::flush_net`], capping outbound datagrams emitted in one flush to `max_packets`
    /// so large initial partial-bunch bursts (e.g. 700+ `EngramItemBlueprints`) pace cleanly across
    /// ticks like stock UE4 `UNetConnection::QueuedBits` instead of overflowing client UDP buffers.
    pub fn flush_net_capped(&mut self, now_secs: f64, max_packets: usize) -> Vec<(i32, Vec<u8>)> {
        // First enqueue any reliable bunches that were NAKed and need resend (in sequence order).
        let mut resends = Vec::new();
        // Preserve the original cross-channel packing order on loss.
        if self.has_pending_resends() {
            for ch in self.channels.values_mut() {
                for entry in ch.out_rec.values_mut() {
                    if !entry.acked && entry.needs_resend {
                        entry.needs_resend = false;
                        resends.push(entry.bunch.clone());
                    }
                }
            }
        }
        for b in resends.into_iter().rev() {
            self.stats.bunches_retransmitted += 1;
            self.queued_bunches.push_front(b);
        }

        let mut packets = Vec::new();

        while (!self.queued_bunches.is_empty() || !self.pending_acks.is_empty())
            && packets.len() < max_packets
        {
            let packet_id = self.out_packet_id;
            self.out_packet_id += 1;

            let mut w = BitWriter::with_bit_capacity(self.max_packet_bytes * 8);
            let (_, acks, bunches) = self.frame_packet(packet_id, 0, 0, Some(&mut w));
            self.pending_acks.drain(..acks);
            for bunch in self.queued_bunches.drain(..bunches) {
                if let Some(ch) = self.channels.get_mut(&bunch.ch_index) {
                    if bunch.open && ch.open_packet_id.is_none() {
                        ch.open_packet_id = Some(packet_id);
                        self.awaiting_ack.insert(bunch.ch_index);
                    }
                    if bunch.reliable {
                        self.awaiting_ack.insert(bunch.ch_index);
                        ch.out_rec.insert(
                            bunch.ch_sequence,
                            SentReliableBunch {
                                bunch,
                                packet_id,
                                acked: false,
                                needs_resend: false,
                            },
                        );
                    }
                }
            }

            let raw = w.finish_packet();
            self.sent_times.insert(packet_id, now_secs);
            self.stats.packets_sent += 1;
            self.stats.bytes_sent += raw.len() as u64;
            self.stats.last_send_time = now_secs;
            self.queued_bits += (raw.len() as i64) * 8;
            packets.push((packet_id, raw));
        }

        packets
    }

    /// Forces a keepalive / empty ACK packet if nothing has been sent recently.
    pub fn send_keepalive(&mut self, now_secs: f64) -> (i32, Vec<u8>) {
        let packet_id = self.out_packet_id;
        self.out_packet_id += 1;
        let mut w = BitWriter::with_bit_capacity(32);
        w.write_int_wrapped((packet_id as u32) & (MAX_PACKET_ID - 1), MAX_PACKET_ID);
        let raw = w.finish_packet();
        self.sent_times.insert(packet_id, now_secs);
        self.stats.packets_sent += 1;
        self.stats.bytes_sent += raw.len() as u64;
        self.stats.last_send_time = now_secs;
        (packet_id, raw)
    }

    /// Processes one incoming UDP datagram (`UNetConnection::ReceivedPacket`, `0x025f4c60`) and
    /// queues an ACK for the received packet.
    pub fn received_packet(&mut self, raw: &[u8], now_secs: f64) -> Result<PacketReceiveResult, String> {
        let res = self.received_packet_without_ack(raw, now_secs)?;
        if res.packet_id == self.in_packet_id {
            self.pending_acks.push_back(res.packet_id);
        }
        Ok(res)
    }

    /// Processes one incoming raw UDP datagram matching `UNetConnection::ReceivedRawPacket`
    /// (`0x025f4240`) + `ReceivedPacket` (`0x025f4c60`), without yet queuing `ACK(packet_id)` so
    /// control-channel replies flushed during bunch dispatch match stock's exact packet layout.
    pub fn received_packet_without_ack(
        &mut self,
        raw: &[u8],
        now_secs: f64,
    ) -> Result<PacketReceiveResult, String> {
        // Strip ARK's 4-byte `PerPacketTinyToken` header when enabled (`0x025f43ce..0x025f4493`).
        let payload = if self.using_per_packet_tiny_token {
            if raw.len() < 5 {
                return Ok(PacketReceiveResult { packet_id: self.in_packet_id, ..Default::default() });
            }
            let prefix = u32::from_le_bytes(raw[0..4].try_into().unwrap());
            if (prefix & 0x8000_0000) != 0 {
                // Full 0x48-byte token handover packet (`FNetControlMessage<23>`), not a UE4 bitstream packet.
                return Ok(PacketReceiveResult { packet_id: self.in_packet_id, ..Default::default() });
            }
            &raw[4..]
        } else {
            raw
        };

        let mut r = BitReader::from_packet_bytes(payload)?;
        let raw_pid = r.read_int_wrapped(MAX_PACKET_ID)? as i32;
        let packet_id = if self.in_packet_id < 0 {
            raw_pid
        } else {
            make_relative(raw_pid, self.in_packet_id, MAX_PACKET_ID as i32)
        };

        if self.in_packet_id >= 0 && packet_id <= self.in_packet_id {
            // Out-of-order or duplicate packet: ignore (UE4 drops old packet IDs).
            return Ok(PacketReceiveResult { packet_id, ..Default::default() });
        }

        if self.in_packet_id >= 0 {
            let lost = (packet_id - self.in_packet_id - 1).max(0) as u64;
            self.stats.packets_lost_in += lost;
        }
        self.in_packet_id = packet_id;
        self.stats.packets_received += 1;
        self.stats.bytes_received += payload.len() as u64;
        self.stats.last_recv_time = now_secs;

        let mut res = PacketReceiveResult { packet_id, ..Default::default() };
        let max_bits = self.max_packet_bits();
        let recv_hash = self.should_recv_ark_ack_hash();

        while !r.at_end() {
            let is_ack = r.read_bit()?;
            if is_ack {
                let raw_ack = r.read_int_wrapped(MAX_PACKET_ID)? as i32;
                let ack_id = make_relative(raw_ack, self.out_ack_packet_id, MAX_PACKET_ID as i32);
                if recv_hash && (ack_id & 15) == 0 {
                    let has_hash = r.read_bit()?;
                    if has_hash {
                        let _hash = r.read_u32()?;
                    }
                }
                if ack_id > self.out_ack_packet_id {
                    for nak_id in (self.out_ack_packet_id + 1)..ack_id {
                        self.handle_nak(nak_id);
                        res.naked_packets.push(nak_id);
                    }
                    self.out_ack_packet_id = ack_id;
                }
                self.handle_ack(ack_id, now_secs);
                res.acked_packets.push(ack_id);
            } else {
                // Peek channel type fallback if channel already exists.
                let pos_before = r.pos();
                let bunch = match Bunch::read_from(&mut r, max_bits, ChannelType::Actor) {
                    Ok(mut b) => {
                        if !b.reliable && !b.open
                            && let Some(ch) = self.channels.get(&b.ch_index)
                        {
                            b.ch_type = ch.ch_type;
                        }
                        b
                    }
                    Err(e) => return Err(format!("bunch decode error at bit {pos_before}: {e}")),
                };

                let ch_idx = bunch.ch_index;
                let ch_type = bunch.ch_type;
                let ch = self.channels.entry(ch_idx).or_insert_with(|| ChannelState::new(ch_idx, ch_type));
                let before = res.delivered_bunches.len();
                ch.receive_bunch(bunch, &mut res.delivered_bunches)?;
                let closes = res.delivered_bunches[before..].iter().filter(|b| b.close);
                res.closed_channels.extend(closes.map(|b| (ch_idx, b.dormant)));
            }
        }

        Ok(res)
    }

    fn handle_ack(&mut self, ack_id: i32, now_secs: f64) {
        if let Some(sent_at) = self.sent_times.remove(&ack_id) {
            let rtt = (now_secs - sent_at).max(0.0);
            if self.stats.avg_rtt_secs == 0.0 {
                self.stats.avg_rtt_secs = rtt;
            } else {
                self.stats.avg_rtt_secs = self.stats.avg_rtt_secs * 0.8 + rtt * 0.2;
            }
        }
        self.awaiting_ack.retain(|index| {
            let ch = self.channels.get_mut(index).unwrap();
            if ch.open_packet_id == Some(ack_id) {
                ch.open_acked = true;
            }
            for entry in ch.out_rec.values_mut() {
                if entry.packet_id == ack_id {
                    entry.acked = true;
                    entry.needs_resend = false;
                }
            }
            // Drain contiguous ACKed prefix from out_rec (UE4 `UChannel::ReceivedAcks`).
            while let Some((&seq, first)) = ch.out_rec.iter().next() {
                if first.acked {
                    ch.out_rec.remove(&seq);
                } else {
                    break;
                }
            }
            !ch.out_rec.is_empty() || (ch.open_packet_id.is_some() && !ch.open_acked)
        });
    }

    fn handle_nak(&mut self, nak_id: i32) {
        self.sent_times.remove(&nak_id);
        self.stats.packets_lost_out += 1;
        for index in &self.awaiting_ack {
            let ch = self.channels.get_mut(index).unwrap();
            for entry in ch.out_rec.values_mut() {
                if !entry.acked && entry.packet_id == nak_id {
                    entry.needs_resend = true;
                }
            }
        }
    }

    /// True if any reliable bunch is awaiting ACK or resend.
    pub fn has_unacked_reliable(&self) -> bool {
        self.awaiting_ack.iter().any(|index| !self.channels[index].out_rec.is_empty())
    }

    /// True if outgoing bunches or NAKed reliable resends are waiting to flush (excluding passive
    /// piggyback ACKs that wait for the next outgoing control/data packet or keepalive timer).
    pub fn has_pending_data(&self) -> bool {
        !self.queued_bunches.is_empty() || self.has_pending_resends()
    }

    fn has_pending_resends(&self) -> bool {
        self.awaiting_ack
            .iter()
            .any(|index| self.channels[index].out_rec.values().any(|e| !e.acked && e.needs_resend))
    }
}

impl Default for NetConnection {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_relative_handles_wraparound_across_modulus() {
        assert_eq!(make_relative(1, 0, 0x4000), 1);
        assert_eq!(make_relative(0, 0x3FFF, 0x4000), 0x4000);
        assert_eq!(make_relative(5, 0x3FFE, 0x4000), 0x4005);
        assert_eq!(make_relative(0x3FFE, 1, 0x4000), -2);
    }

    #[test]
    fn ack_tracking_handles_unreliable_opens_and_reliable_gaps_without_scanning_idle_channels() {
        let mut server = NetConnection::new();
        for index in 1..4000 {
            server.open_channel(index, ChannelType::Actor);
        }
        for index in [1, 2] {
            let mut open = Bunch::new(index, ChannelType::Actor, index == 2, BitWriter::new());
            open.open = true;
            server.send_bunch(open).unwrap();
        }
        let first = server.flush_net(0.1)[0].0;
        assert_eq!(server.awaiting_ack, BTreeSet::from([1, 2]));
        server.handle_ack(first, 0.2);
        assert!(server.awaiting_ack.is_empty());
        assert!(server.channel(1).unwrap().open_acked && server.channel(2).unwrap().open_acked);
        let mut send = |now| {
            server.send_bunch(Bunch::new(2, ChannelType::Actor, true, BitWriter::new())).unwrap();
            server.flush_net(now)[0].0
        };
        let lost = send(0.3);
        let next = send(0.4);
        server.handle_nak(lost);
        server.handle_ack(next, 0.5);
        assert_eq!(server.channel_reliable_in_flight(2), 2);
        assert!(server.has_pending_data());
        let resent = server.flush_net(0.6)[0].0;
        server.handle_ack(lost, 0.7);
        assert!(server.has_unacked_reliable());
        server.handle_ack(resent, 0.8);
        assert!(server.awaiting_ack.is_empty());
        assert!(!server.has_unacked_reliable());
    }

    #[test]
    fn a_channel_used_again_reports_its_second_close() {
        let (mut server, mut client) = (NetConnection::new_ark_server(), NetConnection::new_ark_client());
        let mut closes = Vec::new();
        for (open, close) in [(true, false), (false, true), (true, false), (false, true), (true, true)] {
            let mut b = Bunch::new(7, ChannelType::Actor, true, BitWriter::new());
            (b.open, b.close, b.dormant) = (open, close, close);
            server.send_bunch(b).unwrap();
            for (_, raw) in server.flush_net(0.1) {
                closes.extend(client.received_packet(&raw, 0.1).unwrap().closed_channels);
            }
        }
        assert_eq!(closes, [(7, true); 3]);
    }

    #[test]
    fn readiness_charges_whole_buffered_bytes_before_termination_without_flushing() {
        for bits in [0usize, 1, 7, 8, 17, 2639, 8193] {
            let mut conn = NetConnection::new_ark_server();
            conn.queue_ack(34);
            let mut payload = BitWriter::new();
            payload.write_bits(&vec![0; bits.div_ceil(8)], bits);
            conn.send_bunch(Bunch::new(13, ChannelType::Actor, true, payload)).unwrap();
            let mut reference = conn.clone();
            let mut packets = reference.flush_net(0.0);
            let (_, last) = packets.pop().unwrap();
            let pending = BitReader::from_packet_bytes(&last).unwrap().num_bits().div_ceil(8);
            let bytes = pending + packets.iter().map(|(_, raw)| raw.len()).sum::<usize>();
            conn.queued_bits = -((bytes as i64 - 1) * 8);
            assert!(!conn.is_net_ready(false), "one byte over budget at {bits} payload bits");
            conn.queued_bits -= 8;
            assert!(conn.is_net_ready(false));
            assert_eq!(conn.out_packet_id, 0);
            assert_eq!(conn.flush_net(0.0).last().unwrap().1, last);
        }
    }

    #[test]
    fn bandwidth_uses_whole_bytes_and_two_ticks_of_credit() {
        let mut conn = NetConnection::new_ark_server();
        conn.current_net_speed = 1000;
        conn.queued_bits = 11 * 8;
        conn.tick_bandwidth(0.01075);
        assert_eq!(conn.queued_bits, 8);
        assert!(!conn.is_net_ready(false));
        conn.tick_bandwidth(0.001);
        assert!(conn.is_net_ready(false));
        for _ in 0..4 {
            conn.tick_bandwidth(0.01075);
        }
        assert_eq!(conn.queued_bits, -21 * 8);
    }

    #[test]
    fn partial_bunch_splitting_and_reassembly_with_packet_loss_recovery() {
        let mut server = NetConnection::new();
        let mut client = NetConnection::new();

        // Build a 1,500-byte reliable bunch (forces 4+ partial chunks at 512-byte MTU).
        let mut payload = BitWriter::new();
        for i in 0..375u32 {
            payload.write_u32(i.wrapping_mul(2654435761));
        }
        let expected_bits = payload.num_bits();
        let expected_bytes = payload.as_bytes().to_vec();

        let mut b = Bunch::new(2, ChannelType::Actor, true, payload);
        b.open = true;
        server.send_bunch(b).unwrap();

        let pkts = server.flush_net(0.1);
        assert!(pkts.len() >= 3, "expected partial bunch to span multiple packets, got {}", pkts.len());

        // Drop packet index 1 (second partial chunk) on the wire!
        let mut delivered = Vec::new();
        for (idx, (_, raw)) in pkts.iter().enumerate() {
            if idx == 1 {
                continue; // simulated loss
            }
            let res = client.received_packet(raw, 0.15).unwrap();
            delivered.extend(res.delivered_bunches);
        }
        assert!(delivered.is_empty(), "must not deliver incomplete partial bunch");

        // Client sends ACKs back; server sees gap -> NAKs packet 1 -> retransmits chunk 1.
        let ack_pkts = client.flush_net(0.16);
        for (_, raw) in ack_pkts {
            let r = server.received_packet(&raw, 0.20).unwrap();
            assert!(!r.naked_packets.is_empty(), "expected NAK for dropped packet");
        }
        let resend_pkts = server.flush_net(0.21);
        assert_eq!(resend_pkts.len(), 1);
        for (_, raw) in resend_pkts {
            let res = client.received_packet(&raw, 0.25).unwrap();
            delivered.extend(res.delivered_bunches);
        }

        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].num_bits, expected_bits);
        assert_eq!(delivered[0].data, expected_bytes);
        assert!(delivered[0].open);
        assert!(!delivered[0].partial);
    }

    #[test]
    fn unreliable_partial_bunch_never_advances_reliable_sequence() {
        let mut server = NetConnection::new();
        let mut client = NetConnection::new();

        // 1. Reliable opening bunch on ch 5 (seq 1).
        let mut open_w = BitWriter::new();
        open_w.write_u32(0x1111_2222);
        let mut open_b = Bunch::new(5, ChannelType::Actor, true, open_w);
        open_b.open = true;
        server.send_bunch(open_b).unwrap();
        for (_, raw) in server.flush_net(0.1) {
            let res = client.received_packet(&raw, 0.11).unwrap();
            assert_eq!(res.delivered_bunches.len(), 1);
        }

        // 2. Oversized UNRELIABLE partial bunch on ch 5 (> 512 bytes -> multiple partial chunks).
        let mut big = BitWriter::new();
        for i in 0..300u32 {
            big.write_u32(i);
        }
        let unreli = Bunch::new(5, ChannelType::Actor, false, big);
        server.send_bunch(unreli).unwrap();
        // Drop one unreliable chunk on the wire to simulate UDP loss.
        let unreli_pkts = server.flush_net(0.2);
        assert!(unreli_pkts.len() >= 2);
        for (idx, (_, raw)) in unreli_pkts.iter().enumerate() {
            if idx == 0 {
                continue;
            }
            let _ = client.received_packet(raw, 0.21).unwrap();
        }

        // 3. Subsequent RELIABLE RPC on ch 5 MUST still carry ch_sequence == 2 and deliver
        // immediately (never stalled behind unreliable partial chunk counts).
        let mut rpc_w = BitWriter::new();
        rpc_w.write_u32(0xDEAD_BEEF);
        let rpc_b = Bunch::new(5, ChannelType::Actor, true, rpc_w);
        server.send_bunch(rpc_b).unwrap();
        let mut delivered = Vec::new();
        for (_, raw) in server.flush_net(0.3) {
            let res = client.received_packet(&raw, 0.31).unwrap();
            delivered.extend(res.delivered_bunches);
        }
        assert_eq!(delivered.len(), 1, "reliable RPC after unreliable partial must not stall");
        assert_eq!(delivered[0].ch_sequence, 2);
    }
}
