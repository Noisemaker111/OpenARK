//! Datagrams and packets: ARK's 156-byte connect datagram (`UIpNetDriver::TickDispatch` checks its
//! magic at +0x40 and the build id after it before any connection exists), and UE 4.5 packets
//! (`UNetConnection::ReceivedRawPacket`: the highest set bit of the last byte ends the packet;
//! `ReceivedPacket`: a 14-bit packet id, then acks and bunches until the end). ARK adds one field: a
//! client's ack of a packet id divisible by 16 carries a `bHasHash` bit and, when set, a 32-bit hash.
//! Layouts and constants are the ones arkswarm (`ark-render/crates/arkswarm/src/protocol.rs`) checked
//! against both server binaries.
use crate::bits::{Bits, Error, Reader, Result, Writer};

pub const INIT_MAGIC: [u8; 16] = [0xF5, 0x4F, 0xA4, 0xFF, 0xBA, 0x13, 0x22, 0x7E, 0x37, 0x11, 0xF8, 0xA4, 0x42, 0x2D, 0x95, 0x1D];
pub const INIT_LEN: usize = 0x9C;
pub const MAX_PACKET_ID: u32 = 0x4000;
pub const MAX_CHANNELS: u32 = 0x2800;
pub const MAX_CH_SEQUENCE: u32 = 0x2000;
pub const CHTYPE_MAX: u32 = 8;
/// `UNetConnection::MaxPacket` for an IP connection (bytes); bunch sizes are `SerializeInt(.., MaxPacket * 8)`.
pub const MAX_PACKET: u32 = 512;

/// Channel types (`EChannelType`).
pub const CHTYPE_CONTROL: u32 = 1;
pub const CHTYPE_ACTOR: u32 = 2;
pub const CHTYPE_FILE: u32 = 3;
pub const CHTYPE_VOICE: u32 = 4;

/// A bunch as it is on the wire: header fields and payload bits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bunch {
    pub open: bool,
    pub close: bool,
    pub dormant: bool,
    pub reliable: bool,
    pub ch_index: u32,
    pub has_exports: bool,
    pub has_must_be_mapped: bool,
    pub partial: bool,
    /// On the wire when reliable or partial (wrapped to `MAX_CH_SEQUENCE`).
    pub ch_sequence: u32,
    pub partial_initial: bool,
    pub partial_final: bool,
    /// On the wire when reliable or opening.
    pub ch_type: u32,
    pub data: Bits,
}

/// An ack, or a bunch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// `hash`: `None` when the packet has no hash field here (server packets, or an id not divisible
    /// by 16); `Some(None)` for a clear `bHasHash` bit; `Some(Some(h))` for a hash.
    Ack { id: u32, hash: Option<Option<u32>> },
    Bunch(Bunch),
}

/// A UE packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub id: u32,
    pub entries: Vec<Entry>,
}

/// A datagram on the game port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Datagram {
    /// ARK's connect datagram: the build id at +0x50 and the bytes around the magic as they came.
    Init { bytes: Vec<u8> },
    Packet(Packet),
}

/// Bits in a packet: id, acks and bunch headers apart from bunch payloads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub framing: usize,
    pub payload: usize,
}

/// Whether a client's first datagram is a SteamNetworkingSockets ChallengeRequest (message 0x20,
/// zero-padded to 512 bytes): the server's `USteamNetDriver` then carries every UE packet of the
/// connection inside encrypted SNS frames (`FSocketSteamOpenSource`, GameNetworkingSockets linked
/// into the exe), and the plaintext only exists at that socket's `SendTo`/`RecvFrom`.
pub fn is_sns_challenge(raw: &[u8]) -> bool {
    raw.len() == 512 && raw[0] == 0x20 && raw[raw.len() - 64..].iter().all(|b| *b == 0)
}

pub fn is_init(raw: &[u8]) -> bool {
    raw.len() == INIT_LEN && raw[0x40..0x50] == INIT_MAGIC
}

/// The packet's bits: everything before the last byte's highest set bit.
pub fn packet_bits(raw: &[u8]) -> Result<Bits> {
    let last = *raw.last().ok_or_else(|| Error("empty datagram".into()))?;
    if last == 0 {
        return Err(Error("the last byte is 0: no terminating bit".into()));
    }
    let len = raw.len() * 8 - 1 - last.leading_zeros() as usize;
    Ok(Bits::from_bytes(raw, len))
}

/// The datagram for packet bits: a terminating 1, then zeros to the byte.
pub fn finish(bits: &Bits) -> Vec<u8> {
    let mut b = bits.clone();
    b.push(true);
    b.data
}

pub fn decode(raw: &[u8], from_client: bool) -> Result<(Datagram, Sizes)> {
    if from_client && is_init(raw) {
        return Ok((Datagram::Init { bytes: raw.to_vec() }, Sizes { framing: raw.len() * 8, payload: 0 }));
    }
    let bits = packet_bits(raw)?;
    let mut r = Reader::of(&bits);
    let id = r.int(MAX_PACKET_ID)?;
    let mut entries = Vec::new();
    let mut payload = 0;
    while !r.at_end() {
        if r.bit()? {
            let id = r.int(MAX_PACKET_ID)?;
            let hash = if from_client && id & 15 == 0 { Some(if r.bit()? { Some(r.u32()?) } else { None }) } else { None };
            entries.push(Entry::Ack { id, hash });
            continue;
        }
        let mut b = Bunch::default();
        if r.bit()? {
            b.open = r.bit()?;
            b.close = r.bit()?;
            if b.close {
                b.dormant = r.bit()?;
            }
        }
        b.reliable = r.bit()?;
        b.ch_index = r.int(MAX_CHANNELS)?;
        b.has_exports = r.bit()?;
        b.has_must_be_mapped = r.bit()?;
        b.partial = r.bit()?;
        if b.reliable || b.partial {
            b.ch_sequence = r.int(MAX_CH_SEQUENCE)?;
        }
        if b.partial {
            b.partial_initial = r.bit()?;
            b.partial_final = r.bit()?;
        }
        if b.reliable || b.open {
            b.ch_type = r.int(CHTYPE_MAX)?;
        }
        let n = r.int(MAX_PACKET * 8)? as usize;
        b.data = r.bits(n).map_err(|e| Error(format!("bunch on channel {}: {e}", b.ch_index)))?;
        payload += n;
        entries.push(Entry::Bunch(b));
    }
    Ok((Datagram::Packet(Packet { id, entries }), Sizes { framing: bits.len - payload, payload }))
}

pub fn encode(d: &Datagram, from_client: bool) -> Vec<u8> {
    let p = match d {
        Datagram::Init { bytes } => return bytes.clone(),
        Datagram::Packet(p) => p,
    };
    let mut w = Writer::default();
    w.int(p.id, MAX_PACKET_ID);
    for e in &p.entries {
        match e {
            Entry::Ack { id, hash } => {
                w.bit(true);
                w.int(*id, MAX_PACKET_ID);
                if from_client && id & 15 == 0 {
                    let h = hash.flatten();
                    w.bit(h.is_some());
                    if let Some(h) = h {
                        w.u32(h);
                    }
                }
            }
            Entry::Bunch(b) => {
                w.bit(false);
                w.bit(b.open || b.close);
                if b.open || b.close {
                    w.bit(b.open);
                    w.bit(b.close);
                    if b.close {
                        w.bit(b.dormant);
                    }
                }
                w.bit(b.reliable);
                w.int(b.ch_index, MAX_CHANNELS);
                w.bit(b.has_exports);
                w.bit(b.has_must_be_mapped);
                w.bit(b.partial);
                if b.reliable || b.partial {
                    w.int(b.ch_sequence, MAX_CH_SEQUENCE);
                }
                if b.partial {
                    w.bit(b.partial_initial);
                    w.bit(b.partial_final);
                }
                if b.reliable || b.open {
                    w.int(b.ch_type, CHTYPE_MAX);
                }
                w.int(b.data.len as u32, MAX_PACKET * 8);
                w.bits(&b.data);
            }
        }
    }
    finish(&w.bits)
}
