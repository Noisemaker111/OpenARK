//! UE 4.5 / ARK UDP packet and bunch wire framing, verified against `ShooterGameServer.pdb`:
//! - `UNetConnection::ReceivedPacket` (`0x025f4c60`): `MAX_PACKETID = 0x4000`, unwrap delta `0x2000`
//! - `UNetConnection::SendRawBunch` (`0x025f5e40`): ARK bumped `MAX_CHANNELS = 0x2800` (10240)
//!   and `MAX_CHSEQUENCE = 0x2000` (8192), `CHTYPE_MAX = 8`, bunch bit length wrapped at `MaxPacket * 8`
//! - `UNetConnection::SendAck` (`0x025f5c80`): `1` bit + `WriteIntWrapped(AckId, 0x4000)` + optional CRC
//! - `UNetConnection::FlushNet` (`0x025f4600`): trailing `1` sentinel bit + zero pad to byte boundary

use crate::bitstream::{BitError, BitReader, BitWriter};

/// `MAX_PACKETID` in `ShooterGameServer.pdb` (`UNetConnection::ReceivedPacket` `0x025f4ce2`).
pub const MAX_PACKET_ID: u32 = 0x4000;
/// Signed half-window for packet ID unwrapping (`0x025f4cff`).
pub const PACKET_ID_HALF: i32 = 0x2000;
/// ARK `MAX_CHANNELS` (`UNetConnection::SendRawBunch` `0x025f5fa6`: bumped from stock UE 4.5's 1023).
pub const MAX_CHANNELS: u32 = 0x2800;
/// ARK `MAX_CHSEQUENCE` (`UNetConnection::SendRawBunch` `0x025f5ffd`: bumped from stock UE 4.5's 1024).
pub const MAX_CH_SEQUENCE: u32 = 0x2000;
/// `CHTYPE_MAX` (`UNetConnection::SendRawBunch` `0x025f604d`).
pub const CHTYPE_MAX: u32 = 8;
/// Default UE 4.5 / ARK UDP MTU payload budget in bytes.
pub const DEFAULT_MAX_PACKET_BYTES: usize = 512;
/// Maximum reassembled partial bunch size in bytes (matches UE 4.5 `NetMaxPartialBunchSize`).
pub const MAX_PARTIAL_BUNCH_BYTES: usize = 65_536;

/// Channel types encoded in `BunchHeader::ch_type` (`0..CHTYPE_MAX`).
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
    pub fn from_u32(v: u32) -> Result<Self, BitError> {
        match v {
            0 => Ok(Self::None),
            1 => Ok(Self::Control),
            2 => Ok(Self::Actor),
            3 => Ok(Self::File),
            4 => Ok(Self::Voice),
            other => Err(BitError::InvalidData(format!("unknown channel type {other}"))),
        }
    }
}

/// Unwraps a 14-bit wire packet ID relative to `reference` (matching `UNetConnection::ReceivedPacket`
/// `0x025f4cf3..0x025f4d10`):
/// `((raw - reference - 0x2000) & 0x3FFF) + reference - 0x2000`.
pub fn unwrap_packet_id(raw: u32, reference: i32) -> i32 {
    let delta = ((raw as i32).wrapping_sub(reference).wrapping_sub(PACKET_ID_HALF)) & ((MAX_PACKET_ID as i32) - 1);
    reference.wrapping_sub(PACKET_ID_HALF).wrapping_add(delta)
}

/// Unwraps a 13-bit channel sequence relative to `reference`.
pub fn unwrap_ch_sequence(raw: u32, reference: i32) -> i32 {
    let half = (MAX_CH_SEQUENCE as i32) / 2;
    let delta = ((raw as i32).wrapping_sub(reference).wrapping_sub(half)) & ((MAX_CH_SEQUENCE as i32) - 1);
    reference.wrapping_sub(half).wrapping_add(delta)
}

/// Exact bit-level header of an `FOutBunch` / `FInBunch` (`UNetConnection::SendRawBunch` `0x025f5f30`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BunchHeader {
    pub ch_index: u32,
    pub ch_type: ChannelType,
    pub ch_sequence: i32,
    pub is_open: bool,
    pub is_close: bool,
    pub is_dormant: bool,
    pub is_reliable: bool,
    pub is_partial: bool,
    pub is_partial_initial: bool,
    pub is_partial_final: bool,
    pub has_guids: bool,
    pub has_must_be_mapped_guids: bool,
}

impl BunchHeader {
    pub fn is_control(&self) -> bool {
        self.is_open || self.is_close
    }
}

/// One framed bunch with its header and bit-exact payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bunch {
    pub header: BunchHeader,
    pub data: Vec<u8>,
    pub num_bits: usize,
}

impl Bunch {
    pub fn from_writer(header: BunchHeader, writer: BitWriter) -> Self {
        let num_bits = writer.num_bits();
        Self { header, data: writer.into_bytes(), num_bits }
    }

    pub fn reader(&self) -> Result<BitReader<'_>, BitError> {
        BitReader::new(&self.data, self.num_bits)
    }

    /// Writes this bunch (including its leading `0` isAck bit) into `w`.
    pub fn write_to(&self, w: &mut BitWriter, max_packet_bytes: usize) {
        let h = &self.header;
        // Leading 0 bit = Bunch (not Ack).
        w.write_bit(false);
        let control = h.is_control();
        w.write_bit(control);
        if control {
            w.write_bit(h.is_open);
            w.write_bit(h.is_close);
            if h.is_close {
                w.write_bit(h.is_dormant);
            }
        }
        w.write_bit(h.is_reliable);
        w.write_int_wrapped(h.ch_index, MAX_CHANNELS);
        w.write_bit(h.has_guids);
        w.write_bit(h.has_must_be_mapped_guids);
        w.write_bit(h.is_partial);
        if h.is_reliable || h.is_partial {
            w.write_int_wrapped(h.ch_sequence as u32, MAX_CH_SEQUENCE);
        }
        if h.is_partial {
            w.write_bit(h.is_partial_initial);
            w.write_bit(h.is_partial_final);
        }
        if h.is_reliable || h.is_open {
            w.write_int_wrapped(h.ch_type as u32, CHTYPE_MAX);
        }
        let max_bits = (max_packet_bytes * 8) as u32;
        w.write_int_wrapped(self.num_bits as u32, max_bits);
        w.write_bits(&self.data, self.num_bits);
    }

    /// Reads a bunch from `r` AFTER the caller already consumed the leading `0` isAck bit.
    pub fn read_after_flag(r: &mut BitReader<'_>, max_packet_bytes: usize, known_ch_type: Option<ChannelType>) -> Result<Self, BitError> {
        let control = r.read_bit()?;
        let (is_open, is_close, is_dormant) = if control {
            let open = r.read_bit()?;
            let close = r.read_bit()?;
            let dormant = if close { r.read_bit()? } else { false };
            (open, close, dormant)
        } else {
            (false, false, false)
        };
        let is_reliable = r.read_bit()?;
        let ch_index = r.read_int(MAX_CHANNELS)?;
        let has_guids = r.read_bit()?;
        let has_must_be_mapped_guids = r.read_bit()?;
        let is_partial = r.read_bit()?;
        let ch_sequence = if is_reliable || is_partial {
            r.read_int(MAX_CH_SEQUENCE)? as i32
        } else {
            0
        };
        let (is_partial_initial, is_partial_final) = if is_partial {
            (r.read_bit()?, r.read_bit()?)
        } else {
            (false, false)
        };
        let ch_type = if is_reliable || is_open {
            ChannelType::from_u32(r.read_int(CHTYPE_MAX)?)?
        } else {
            known_ch_type.unwrap_or(ChannelType::Actor)
        };
        let max_bits = (max_packet_bytes * 8) as u32;
        let num_bits = r.read_int(max_bits)? as usize;
        let data = r.read_bits(num_bits)?;
        Ok(Self {
            header: BunchHeader {
                ch_index,
                ch_type,
                ch_sequence,
                is_open,
                is_close,
                is_dormant,
                is_reliable,
                is_partial,
                is_partial_initial,
                is_partial_final,
                has_guids,
                has_must_be_mapped_guids,
            },
            data,
            num_bits,
        })
    }

    /// Exact number of header + payload bits this bunch occupies inside a packet.
    pub fn encoded_bits(&self, max_packet_bytes: usize) -> usize {
        let mut probe = BitWriter::new();
        self.write_to(&mut probe, max_packet_bytes);
        probe.num_bits()
    }
}

/// One record inside a UE 4.5 UDP packet: either an Ack or a Bunch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketRecord {
    Ack {
        /// Wire 14-bit packet ID (or full unwrapped packet ID when encoding).
        packet_id: i32,
        /// Optional ARK anti-cheat CRC attached on `packet_id % 16 == 0` when enabled.
        crc: Option<u32>,
    },
    Bunch(Bunch),
}

/// Complete UE 4.5 / ARK UDP datagram payload (plaintext UE layer below Valve SNS).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPacket {
    pub packet_id: i32,
    pub records: Vec<PacketRecord>,
}

impl RawPacket {
    /// Encodes the packet with leading 14-bit packet ID, all records, and trailing `1` sentinel bit.
    pub fn encode(&self, max_packet_bytes: usize, include_ack_crc_slot: bool) -> Vec<u8> {
        let mut w = BitWriter::with_capacity_bits(max_packet_bytes * 8);
        w.write_int_wrapped(self.packet_id as u32, MAX_PACKET_ID);
        for rec in &self.records {
            match rec {
                PacketRecord::Ack { packet_id, crc } => {
                    w.write_bit(true);
                    w.write_int_wrapped(*packet_id as u32, MAX_PACKET_ID);
                    if include_ack_crc_slot && (*packet_id & 0x0f) == 0 {
                        match crc {
                            Some(val) => {
                                w.write_bit(true);
                                w.write_u32(*val);
                            }
                            None => w.write_bit(false),
                        }
                    }
                }
                PacketRecord::Bunch(b) => b.write_to(&mut w, max_packet_bytes),
            }
        }
        w.finish_packet()
    }

    /// Decodes a UDP datagram payload using `in_packet_id` as the unwrap reference.
    pub fn decode(
        bytes: &[u8],
        in_packet_id: i32,
        max_packet_bytes: usize,
        expect_ack_crc_slot: bool,
        ch_type_lookup: impl Fn(u32) -> Option<ChannelType>,
    ) -> Result<Self, BitError> {
        let mut r = BitReader::from_packet(bytes)?;
        let raw_id = r.read_int(MAX_PACKET_ID)?;
        let packet_id = unwrap_packet_id(raw_id, in_packet_id);
        let mut records = Vec::new();
        while !r.at_end() {
            let is_ack = r.read_bit()?;
            if is_ack {
                let raw_ack = r.read_int(MAX_PACKET_ID)?;
                let crc = if expect_ack_crc_slot && (raw_ack & 0x0f) == 0 {
                    if r.read_bit()? { Some(r.read_u32()?) } else { None }
                } else {
                    None
                };
                records.push(PacketRecord::Ack { packet_id: raw_ack as i32, crc });
            } else {
                let b = Bunch::read_after_flag(&mut r, max_packet_bytes, None)?;
                let fixed_type = if b.header.is_reliable || b.header.is_open {
                    b.header.ch_type
                } else {
                    ch_type_lookup(b.header.ch_index).unwrap_or(b.header.ch_type)
                };
                let mut b = b;
                b.header.ch_type = fixed_type;
                records.push(PacketRecord::Bunch(b));
            }
        }
        Ok(Self { packet_id, records })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_id_unwrapping_handles_wraparound_and_out_of_order() {
        assert_eq!(unwrap_packet_id(1, 0), 1);
        assert_eq!(unwrap_packet_id(0, 0x3fff), 0x4000);
        assert_eq!(unwrap_packet_id(5, 0x3fff), 0x4005);
        assert_eq!(unwrap_packet_id(0x3ffe, 0x4000), 0x3ffe);
        assert_eq!(unwrap_ch_sequence(0, 0x1fff), 0x2000);
    }

    #[test]
    fn packet_with_acks_and_ark_channels_round_trips_bit_exactly() {
        let mut bw = BitWriter::new();
        bw.write_u8(0);
        bw.write_fstring("hello ark");
        let b1 = Bunch::from_writer(
            BunchHeader {
                ch_index: 0,
                ch_type: ChannelType::Control,
                ch_sequence: 1,
                is_open: true,
                is_close: false,
                is_dormant: false,
                is_reliable: true,
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: false,
                has_must_be_mapped_guids: false,
            },
            bw,
        );

        // Channel index > 1023 exercises ARK's bumped MAX_CHANNELS = 0x2800 (10240).
        let mut bw2 = BitWriter::new();
        bw2.write_u32(0xdead_beef);
        bw2.write_bit(true);
        let b2 = Bunch::from_writer(
            BunchHeader {
                ch_index: 9500,
                ch_type: ChannelType::Actor,
                ch_sequence: 6000, // > 1024 exercises ARK's bumped MAX_CHSEQUENCE = 0x2000
                is_open: false,
                is_close: true,
                is_dormant: true,
                is_reliable: true,
                is_partial: true,
                is_partial_initial: true,
                is_partial_final: false,
                has_guids: true,
                has_must_be_mapped_guids: true,
            },
            bw2,
        );

        let pkt = RawPacket {
            packet_id: 16,
            records: vec![
                PacketRecord::Ack { packet_id: 16, crc: Some(0x1122_3344) },
                PacketRecord::Bunch(b1.clone()),
                PacketRecord::Ack { packet_id: 17, crc: None },
                PacketRecord::Bunch(b2.clone()),
            ],
        };
        let wire = pkt.encode(DEFAULT_MAX_PACKET_BYTES, true);
        let decoded = RawPacket::decode(&wire, 15, DEFAULT_MAX_PACKET_BYTES, true, |_| None).unwrap();
        assert_eq!(decoded.packet_id, 16);
        assert_eq!(decoded.records, pkt.records);
    }
}
