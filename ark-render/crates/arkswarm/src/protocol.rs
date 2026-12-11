//! Verified ARK:SE UE4.5 UDP packet framing, bunch headers, initial handshake, and control messages.
use crate::bitstream::{BitError, BitReader, BitWriter};
use std::fmt;

/// 16-byte magic checked at offset +0x40 of the initial 156-byte UDP connection packet
/// (`UIpNetDriver::TickDispatch`, verified in both Windows `0x48D73B8` and Linux `0x522A670`).
pub const ARK_INIT_MAGIC: [u8; 16] = [
    0xF5, 0x4F, 0xA4, 0xFF, 0xBA, 0x13, 0x22, 0x7E,
    0x37, 0x11, 0xF8, 0xA4, 0x42, 0x2D, 0x95, 0x1D,
];

/// Exact length of `UPendingNetGame::DoInitNetDriverInitialMessage` initial UDP packet.
pub const ARK_INIT_PACKET_LEN: usize = 0x9C;

/// ARK:SE major protocol build ID (`0x169 = 361`, verified in `UWorld::NotifyControlMessage` & `TickDispatch`).
pub const ARK_DEFAULT_BUILD_ID: u32 = 361;

/// `DefaultGame.ini` `ProjectID=B98903CA42E7089552924ABB552F3FA1` verified against `UGeneralProjectSettings`.
pub const ARK_PROJECT_ID: [u32; 4] = [0xB989_03CA, 0x42E7_0895, 0x5292_4ABB, 0x552F_3FA1];

/// `GEngineMinNetVersion` (`0x48AFD34` in `ShooterGameServer.exe`).
pub const ARK_MIN_NET_VERSION: i32 = 7038;

/// `GEngineNetVersion` (0 passes `IsNetworkCompatible` on ARK dedicated servers).
pub const ARK_NET_VERSION: i32 = 0;

/// Verified ARK UE4.5 packet/channel wrap constants (`SendRawBunch` & `ReceivedPacket`).
pub const MAX_PACKET_ID: u32 = 0x4000;
pub const MAX_CHANNELS: u32 = 0x2800;
pub const MAX_CH_SEQUENCE: u32 = 0x2000;
pub const CHTYPE_MAX: u32 = 8;

/// Default `UNetConnection::MaxPacket` (`0x200 = 512` bytes from `UIpConnection::InitRemoteConnection`).
pub const DEFAULT_MAX_PACKET: u32 = 512;

pub const CHTYPE_NONE: u32 = 0;
pub const CHTYPE_CONTROL: u32 = 1;
pub const CHTYPE_ACTOR: u32 = 2;
pub const CHTYPE_FILE: u32 = 3;
pub const CHTYPE_VOICE: u32 = 4;

/// Verified `NMT_*` control channel message IDs (`UWorld::NotifyControlMessage` / `UPendingNetGame`).
pub const NMT_HELLO: u8 = 0;
pub const NMT_WELCOME: u8 = 1;
pub const NMT_UPGRADE: u8 = 2;
pub const NMT_CHALLENGE: u8 = 3;
pub const NMT_NETSPEED: u8 = 4;
pub const NMT_LOGIN: u8 = 5;
pub const NMT_FAILURE: u8 = 6;
pub const NMT_JOIN: u8 = 9;
pub const NMT_NETGUID_ASSIGN: u8 = 18;
pub const NMT_BUILD_ID_MISMATCH: u8 = 19;
pub const NMT_MOD_INFO_PRIMARY: u8 = 20;
pub const NMT_MOD_INFO_EXTRA: u8 = 21;
pub const NMT_BATTLEYE: u8 = 22;
pub const NMT_TINY_TOKEN: u8 = 23;
pub const NMT_ACTIVE_EVENT: u8 = 29;
pub const NMT_WORLD_MODIFIER: u8 = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    Bit(BitError),
    InvalidChannelType(u32),
    InvalidBunchBits(u32),
}

impl From<BitError> for ProtocolError {
    fn from(e: BitError) -> Self {
        Self::Bit(e)
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bit(e) => write!(f, "{e}"),
            Self::InvalidChannelType(t) => write!(f, "invalid channel type {t}"),
            Self::InvalidBunchBits(n) => write!(f, "invalid bunch bit count {n}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Builds the 156-byte (`0x9C`) initial connection packet required by ARK's
/// `UIpNetDriver::TickDispatch` before a `UNetConnection` is instantiated.
pub fn build_init_packet(build_id: u32) -> [u8; ARK_INIT_PACKET_LEN] {
    let mut pkt = [0u8; ARK_INIT_PACKET_LEN];
    pkt[0x40..0x50].copy_from_slice(&ARK_INIT_MAGIC);
    pkt[0x50..0x54].copy_from_slice(&build_id.to_le_bytes());
    pkt
}

/// Unwraps a modular sequence number (`raw` in `0..modulus`) relative to `last`, matching
/// ARK's `((raw - last - half) & (modulus - 1)) + last - half` signed wrap arithmetic.
pub fn unwrap_sequence(raw: u32, last: i32, modulus: u32) -> i32 {
    debug_assert!(modulus.is_power_of_two());
    let half = (modulus / 2) as i32;
    let mask = (modulus - 1) as i32;
    let delta = (raw as i32).wrapping_sub(last).wrapping_sub(half) & mask;
    last.wrapping_sub(half).wrapping_add(delta)
}

/// A decoded or outgoing bunch inside a UE4 UDP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireBunch {
    pub b_open: bool,
    pub b_close: bool,
    pub b_dormant: bool,
    pub b_reliable: bool,
    pub ch_index: u32,
    pub b_has_package_map_exports: bool,
    pub b_has_must_be_mapped_guids: bool,
    pub b_partial: bool,
    pub ch_sequence: u32,
    pub b_partial_initial: bool,
    pub b_partial_final: bool,
    pub ch_type: u32,
    pub num_bits: usize,
    pub data: Vec<u8>,
}

impl WireBunch {
    /// Creates a reliable control-channel bunch (`ChIndex = 0`, `ChType = 1`).
    pub fn control(ch_sequence: u32, b_open: bool, payload: Vec<u8>) -> Self {
        let num_bits = payload.len() * 8;
        Self {
            b_open,
            b_close: false,
            b_dormant: false,
            b_reliable: true,
            ch_index: 0,
            b_has_package_map_exports: false,
            b_has_must_be_mapped_guids: false,
            b_partial: false,
            ch_sequence,
            b_partial_initial: false,
            b_partial_final: false,
            ch_type: CHTYPE_CONTROL,
            num_bits,
            data: payload,
        }
    }

    /// Creates a reliable control-channel close bunch to cleanly disconnect.
    pub fn control_close(ch_sequence: u32) -> Self {
        Self {
            b_open: false,
            b_close: true,
            b_dormant: false,
            b_reliable: true,
            ch_index: 0,
            b_has_package_map_exports: false,
            b_has_must_be_mapped_guids: false,
            b_partial: false,
            ch_sequence,
            b_partial_initial: false,
            b_partial_final: false,
            ch_type: CHTYPE_CONTROL,
            num_bits: 0,
            data: Vec::new(),
        }
    }
}

/// A single entry (ACK or Bunch) inside an ARK UDP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketEntry {
    Ack {
        packet_id: u32,
        /// Present only on client->server packets when `(packet_id % 16) == 0`.
        has_hash: bool,
        hash: Option<u32>,
    },
    Bunch(WireBunch),
}

/// A fully decoded ARK UDP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPacket {
    pub raw_packet_id: u32,
    pub entries: Vec<PacketEntry>,
}

/// Encodes an ARK UE4.5 UDP packet (`WriteBitsToSendBuffer` + `SendAck` + `SendRawBunch` + `FlushNet`).
///
/// Set `client_to_server = true` when encoding packets sent from the bot to `ShooterGameServer`
/// so that every `AckPacketId % 16 == 0` includes ARK's mandatory `bHasHash` bit (+ optional hash).
pub fn encode_packet(
    packet_id: u32,
    entries: &[PacketEntry],
    client_to_server: bool,
    max_packet: u32,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity_bits(512);
    w.write_int_wrapped(packet_id & (MAX_PACKET_ID - 1), MAX_PACKET_ID);

    for entry in entries {
        match entry {
            PacketEntry::Ack {
                packet_id: ack_id,
                has_hash,
                hash,
            } => {
                w.write_bit(true); // bIsAck = 1
                let wrapped = *ack_id & (MAX_PACKET_ID - 1);
                w.write_int_wrapped(wrapped, MAX_PACKET_ID);
                if client_to_server && (wrapped & 0xF) == 0 {
                    w.write_bit(*has_hash);
                    if *has_hash {
                        w.write_u32(hash.unwrap_or(0));
                    }
                }
            }
            PacketEntry::Bunch(b) => {
                w.write_bit(false); // bIsAck = 0
                let b_control = b.b_open || b.b_close;
                w.write_bit(b_control);
                if b_control {
                    w.write_bit(b.b_open);
                    w.write_bit(b.b_close);
                    if b.b_close {
                        w.write_bit(b.b_dormant);
                    }
                }
                w.write_bit(b.b_reliable);
                w.write_int_wrapped(b.ch_index, MAX_CHANNELS);
                w.write_bit(b.b_has_package_map_exports);
                w.write_bit(b.b_has_must_be_mapped_guids);
                w.write_bit(b.b_partial);
                if b.b_reliable || b.b_partial {
                    w.write_int_wrapped(b.ch_sequence & (MAX_CH_SEQUENCE - 1), MAX_CH_SEQUENCE);
                }
                if b.b_partial {
                    w.write_bit(b.b_partial_initial);
                    w.write_bit(b.b_partial_final);
                }
                if b.b_reliable || b.b_open {
                    w.write_int_wrapped(b.ch_type, CHTYPE_MAX);
                }
                w.write_int_wrapped(b.num_bits as u32, max_packet * 8);
                if b.num_bits > 0 {
                    w.write_bits(&b.data, b.num_bits);
                }
            }
        }
    }

    w.finish_packet()
}

/// Decodes an ARK UE4.5 UDP packet (`ReceivedRawPacket` + `ReceivedPacket`).
///
/// Set `client_to_server = false` when decoding packets arriving from `ShooterGameServer`
/// (`Driver->ServerConnection == NULL` on server, so server ACKs never carry the 16th-ACK hash bit).
pub fn decode_packet(
    raw: &[u8],
    client_to_server: bool,
    max_packet: u32,
) -> Result<DecodedPacket, ProtocolError> {
    let mut r = BitReader::from_raw_packet(raw)?;
    let raw_packet_id = r.read_int_wrapped(MAX_PACKET_ID)?;
    let mut entries = Vec::new();

    while !r.at_end() {
        let is_ack = r.read_bit()?;
        if is_ack {
            let ack_id = r.read_int_wrapped(MAX_PACKET_ID)?;
            let mut has_hash = false;
            let mut hash = None;
            if client_to_server && (ack_id & 0xF) == 0 {
                has_hash = r.read_bit()?;
                if has_hash {
                    hash = Some(r.read_u32()?);
                }
            }
            entries.push(PacketEntry::Ack {
                packet_id: ack_id,
                has_hash,
                hash,
            });
        } else {
            let b_control = r.read_bit()?;
            let (b_open, b_close, b_dormant) = if b_control {
                let open = r.read_bit()?;
                let close = r.read_bit()?;
                let dormant = if close { r.read_bit()? } else { false };
                (open, close, dormant)
            } else {
                (false, false, false)
            };
            let b_reliable = r.read_bit()?;
            let ch_index = r.read_int_wrapped(MAX_CHANNELS)?;
            let b_has_package_map_exports = r.read_bit()?;
            let b_has_must_be_mapped_guids = r.read_bit()?;
            let b_partial = r.read_bit()?;
            let ch_sequence = if b_reliable || b_partial {
                r.read_int_wrapped(MAX_CH_SEQUENCE)?
            } else {
                0
            };
            let (b_partial_initial, b_partial_final) = if b_partial {
                (r.read_bit()?, r.read_bit()?)
            } else {
                (false, false)
            };
            let ch_type = if b_reliable || b_open {
                r.read_int_wrapped(CHTYPE_MAX)?
            } else {
                CHTYPE_NONE
            };
            let num_bits = r.read_int_wrapped(max_packet * 8)? as usize;
            if num_bits > r.bits_left() {
                return Err(ProtocolError::InvalidBunchBits(num_bits as u32));
            }
            let data = if num_bits > 0 {
                r.read_bits(num_bits)?
            } else {
                Vec::new()
            };
            entries.push(PacketEntry::Bunch(WireBunch {
                b_open,
                b_close,
                b_dormant,
                b_reliable,
                ch_index,
                b_has_package_map_exports,
                b_has_must_be_mapped_guids,
                b_partial,
                ch_sequence,
                b_partial_initial,
                b_partial_final,
                ch_type,
                num_bits,
                data,
            }));
        }
    }

    Ok(DecodedPacket {
        raw_packet_id,
        entries,
    })
}

/// Verified ARK control-channel messages (`ChIndex = 0`, `ChType = 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlMessage {
    Hello {
        is_little_endian: u8,
        client_given_ip: String,
        min_net_version: i32,
        net_version: i32,
        project_id: [u32; 4],
        build_id: u32,
    },
    Welcome {
        level_name: String,
        game_name: String,
    },
    Upgrade {
        min_net_version: i32,
        net_version: i32,
    },
    Challenge {
        negotiated_ver: i32,
        challenge: String,
    },
    Netspeed {
        netspeed: i32,
    },
    Login {
        client_response: String,
        request_url: String,
        unique_id: String,
        flags: u8,
    },
    Failure {
        reason: String,
    },
    Join {
        user_token: u64,
    },
    NetGuidAssign {
        net_guid: u32,
        path: String,
    },
    BuildIdMismatch {
        server_build_id: u32,
    },
    ModInfo {
        msg_type: u8,
        name: String,
        mod_id: u64,
        guid: [u32; 4],
    },
    BattlEye {
        payload: String,
    },
    TinyToken {
        data: Vec<u8>,
    },
    ActiveEvent {
        event: String,
    },
    WorldModifier {
        modifier: String,
    },
    Unknown {
        msg_type: u8,
    },
}

impl ControlMessage {
    /// Encodes a control message into its raw byte payload (to place in a `WireBunch`).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = BitWriter::new();
        match self {
            Self::Hello {
                is_little_endian,
                client_given_ip,
                min_net_version,
                net_version,
                project_id,
                build_id,
            } => {
                w.write_u8(NMT_HELLO);
                w.write_u8(*is_little_endian);
                w.write_fstring(client_given_ip);
                w.write_i32(*min_net_version);
                w.write_i32(*net_version);
                w.write_fguid(*project_id);
                w.write_u32(*build_id);
            }
            Self::Welcome { level_name, game_name } => {
                w.write_u8(NMT_WELCOME);
                w.write_fstring(level_name);
                w.write_fstring(game_name);
            }
            Self::Upgrade {
                min_net_version,
                net_version,
            } => {
                w.write_u8(NMT_UPGRADE);
                w.write_i32(*min_net_version);
                w.write_i32(*net_version);
            }
            Self::Challenge {
                negotiated_ver,
                challenge,
            } => {
                w.write_u8(NMT_CHALLENGE);
                w.write_i32(*negotiated_ver);
                w.write_fstring(challenge);
            }
            Self::Netspeed { netspeed } => {
                w.write_u8(NMT_NETSPEED);
                w.write_i32(*netspeed);
            }
            Self::Login {
                client_response,
                request_url,
                unique_id,
                flags,
            } => {
                w.write_u8(NMT_LOGIN);
                w.write_fstring(client_response);
                w.write_fstring(request_url);
                w.write_unique_net_id(unique_id);
                w.write_u8(*flags);
            }
            Self::Failure { reason } => {
                w.write_u8(NMT_FAILURE);
                w.write_fstring(reason);
            }
            Self::Join { user_token } => {
                w.write_u8(NMT_JOIN);
                w.write_u64(*user_token);
            }
            Self::NetGuidAssign { net_guid, path } => {
                w.write_u8(NMT_NETGUID_ASSIGN);
                w.write_u32(*net_guid);
                w.write_fstring(path);
            }
            Self::BuildIdMismatch { server_build_id } => {
                w.write_u8(NMT_BUILD_ID_MISMATCH);
                w.write_u32(*server_build_id);
            }
            Self::ModInfo {
                msg_type,
                name,
                mod_id,
                guid,
            } => {
                w.write_u8(*msg_type);
                w.write_fstring(name);
                w.write_u64(*mod_id);
                w.write_fguid(*guid);
            }
            Self::BattlEye { payload } => {
                w.write_u8(NMT_BATTLEYE);
                w.write_fstring(payload);
            }
            Self::TinyToken { data } => {
                w.write_u8(NMT_TINY_TOKEN);
                w.write_i32(data.len() as i32);
                w.write_bytes(data);
            }
            Self::ActiveEvent { event } => {
                w.write_u8(NMT_ACTIVE_EVENT);
                w.write_fstring(event);
            }
            Self::WorldModifier { modifier } => {
                w.write_u8(NMT_WORLD_MODIFIER);
                w.write_fstring(modifier);
            }
            Self::Unknown { msg_type } => {
                w.write_u8(*msg_type);
            }
        }
        w.into_bytes()
    }

    /// Decodes all control messages packed into a single `UControlChannel` bunch.
    pub fn decode_all(payload: &[u8], num_bits: usize) -> Vec<Result<Self, ProtocolError>> {
        let mut r = BitReader::new(payload, num_bits);
        let mut out = Vec::new();
        while r.bits_left() >= 8 {
            match Self::decode_one(&mut r) {
                Ok(msg) => {
                    let stop = matches!(msg, Self::Unknown { .. });
                    out.push(Ok(msg));
                    if stop {
                        break;
                    }
                }
                Err(e) => {
                    out.push(Err(e));
                    break;
                }
            }
        }
        out
    }

    fn decode_one(r: &mut BitReader<'_>) -> Result<Self, ProtocolError> {
        let msg_type = r.read_u8()?;
        match msg_type {
            NMT_HELLO => Ok(Self::Hello {
                is_little_endian: r.read_u8()?,
                client_given_ip: r.read_fstring()?,
                min_net_version: r.read_i32()?,
                net_version: r.read_i32()?,
                project_id: r.read_fguid()?,
                build_id: r.read_u32()?,
            }),
            NMT_WELCOME => Ok(Self::Welcome {
                level_name: r.read_fstring()?,
                game_name: r.read_fstring()?,
            }),
            NMT_UPGRADE => Ok(Self::Upgrade {
                min_net_version: r.read_i32()?,
                net_version: r.read_i32()?,
            }),
            NMT_CHALLENGE => Ok(Self::Challenge {
                negotiated_ver: r.read_i32()?,
                challenge: r.read_fstring()?,
            }),
            NMT_NETSPEED => Ok(Self::Netspeed {
                netspeed: r.read_i32()?,
            }),
            NMT_LOGIN => Ok(Self::Login {
                client_response: r.read_fstring()?,
                request_url: r.read_fstring()?,
                unique_id: r.read_unique_net_id()?,
                flags: r.read_u8()?,
            }),
            NMT_FAILURE => Ok(Self::Failure {
                reason: r.read_fstring()?,
            }),
            NMT_JOIN => Ok(Self::Join {
                user_token: r.read_u64()?,
            }),
            NMT_NETGUID_ASSIGN => Ok(Self::NetGuidAssign {
                net_guid: r.read_u32()?,
                path: r.read_fstring()?,
            }),
            NMT_BUILD_ID_MISMATCH => Ok(Self::BuildIdMismatch {
                server_build_id: r.read_u32()?,
            }),
            NMT_MOD_INFO_PRIMARY | NMT_MOD_INFO_EXTRA => Ok(Self::ModInfo {
                msg_type,
                name: r.read_fstring()?,
                mod_id: r.read_u64()?,
                guid: r.read_fguid()?,
            }),
            NMT_BATTLEYE => Ok(Self::BattlEye {
                payload: r.read_fstring()?,
            }),
            NMT_TINY_TOKEN => {
                let len = r.read_i32()?;
                if !(0..=1024).contains(&len) {
                    return Err(ProtocolError::Bit(BitError::InvalidStringLength(len)));
                }
                let data = r.read_bytes(len as usize)?;
                Ok(Self::TinyToken { data })
            }
            NMT_ACTIVE_EVENT => Ok(Self::ActiveEvent {
                event: r.read_fstring()?,
            }),
            NMT_WORLD_MODIFIER => Ok(Self::WorldModifier {
                modifier: r.read_fstring()?,
            }),
            other => Ok(Self::Unknown { msg_type: other }),
        }
    }
}
