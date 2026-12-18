//! UE 4.5 / ARK Control Channel (`ChIndex = 0`, `ChannelType::Control`) message codecs and
//! connection handshake state machine (`Hello -> Challenge -> Login -> Welcome -> Netspeed -> Join`).
//!
//! Verified against `ShooterGameServer.pdb` and live `ShooterGameServer` wire captures:
//! - `FNetControlMessage<0>::Send` (`0x02430250`): `NMT_Hello` = `u8 IsLittleEndian`, `FString`
//!   (ARK client/HWID info), `i32 RemoteMinVersion` (`GEngineMinNetVersion = 7038`),
//!   `i32 RemoteNetVersion` (`GEngineNetVersion = 7731592` Win / `0` Linux),
//!   `FGuid ProjectID` (`B98903CA-42E70895-52924ABB-552F3FA1`), `u32 ArkBuildId` (`361` = `0x169`).
//! - `FNetControlMessage<1>::Discard` (`0x024f7720`): `NMT_Welcome` = `FString LevelName`,
//!   `FString GameName`.
//! - `FNetControlMessage<2>::Send` (`0x02430430`): `NMT_Upgrade` = `i32 EngineMinNetVersion`,
//!   `i32 EngineNetVersion`.
//! - `FNetControlMessage<3>::Send` (`0x027465a0`): `NMT_Challenge` = `i32 NegotiatedVer`,
//!   `FString Challenge` (`"%08X"`).
//! - `FNetControlMessage<4>::Send` (`0x02430650`): `NMT_Netspeed` = `i32 CurrentNetSpeed`
//!   (clamped to `[14000, 60000]` at `0x027513cf..0x027513d8`).
//! - `FNetControlMessage<5>::Discard` (`0x024f79b0`): `NMT_Login` = `FString ClientResponse`
//!   (`<SteamAuthTicketHex>|||<ServerPassword>`), `FString RequestURL`, `FUniqueNetIdRepl UniqueId`,
//!   `u8 Flags`.
//! - `FNetControlMessage<6>::Send` (`0x00c89770`): `NMT_Failure` = `FString ErrorMsg`.
//! - `FNetControlMessage<9>::Send` (`0x02614fe0`): `NMT_Join` = `u64 JoinToken` (ARK addition).
//! - `FNetControlMessage<18>::Receive` (`0x024f7880`): `NMT_NetGUIDAssign` = `FNetworkGUID`, `FString Path`.
//! - `FNetControlMessage<19>::Send` (`0x02430760`): `NMT_BuildIdMismatch` = `u32 ServerBuildId` (`361`).
//! - `FNetControlMessage<20>::Send` (`0x00c5bee0`): `NMT_ArkModInfo` = `FString`, `u64 ModId`, `FGuid`.
//! - `FNetControlMessage<21>::Discard` (`0x024f7d70`): `NMT_ArkTotalConversionInfo` = `FString`, `u64`, `FGuid`.
//! - `FNetControlMessage<22>::Send` (`0x027466d0`): `NMT_BattlEye` = `FString`.
//! - `FNetControlMessage<23>::Send` (`0x025dd850`): `NMT_TinyTokenAck` = `TArray<u8>`.
//! - `FNetControlMessage<29>::Send` (`0x027467a0`): `NMT_ActiveEvent` = `FString` (e.g. `"None"`).
//! - `FNetControlMessage<30>::Send` (`0x02746870`): `NMT_WorldModifier` = `FString`.

use crate::bitstream::{BitReader, BitWriter, Guid, UniqueNetIdRepl};
use crate::netguid::NetworkGuid;
use crate::packet::{ARK_BUILD_ID, Bunch, CONTROL_CHANNEL_INDEX, ChannelType};
use crate::steam_master::{
    INVALID_AUTH_TOKEN, SteamTicketVerdict, SteamTicketVerifier, TIMED_OUT_AUTHENTICATING,
    VALID_LOGIN_NOT_PROVIDED, parse_auth_token, split_login_client_response,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Stock ASE `GEngineMinNetVersion` (`0x1448AFD34` = `7038` = `0x1B7E`, verified live in `NMT_Upgrade`).
pub const ARK_ENGINE_MIN_NET_VERSION: i32 = 7038;
/// Stock Linux `ShooterGameServer` `GEngineNetVersion` (`0`, verified live in `NMT_Upgrade` & `NMT_Challenge`).
pub const ARK_ENGINE_NET_VERSION_LINUX: i32 = 0;
/// Stock Win64 `ShooterGame.exe` / `ShooterGameServer.exe` `GEngineNetVersion` (`0x144913D60` = `7_731_592`).
pub const ARK_ENGINE_NET_VERSION_WIN: i32 = 7_731_592;
/// Stock ASE `DefaultGame.ini` `ProjectID=B98903CA42E7089552924ABB552F3FA1`.
pub const ARK_PROJECT_ID: Guid = Guid([0xB989_03CA, 0x42E7_0895, 0x5292_4ABB, 0x552F_3FA1]);
/// Stock `NMT_Netspeed` lower bound (`0x36B0` = `14_000`, verified at `0x027513cf`).
pub const ARK_MIN_NET_SPEED: i32 = 14_000;
/// Stock `NMT_Netspeed` upper bound (`0xEA60` = `60_000`, verified at `0x027513d8`).
pub const ARK_MAX_NET_SPEED: i32 = 60_000;

/// Exact stock UE 4.5 / ARK `IsNetworkCompatible(bRequireExact, RemoteNetVersion, RemoteMinVersion)`
/// verified against `ShooterGameServer.pdb` (`0x02434570`).
pub fn is_network_compatible(
    require_exact: bool,
    remote_net_version: i32,
    remote_min_version: i32,
    local_net_version: i32,
    local_min_version: i32,
) -> bool {
    let exact_ok = !require_exact
        || remote_net_version == local_net_version
        || local_net_version == 0
        || remote_net_version == 0;
    let range_ok = (remote_net_version > local_min_version || remote_net_version == 0)
        && (remote_min_version < local_net_version || local_net_version == 0);
    exact_ok && range_ok
}

/// Exact ARK UE 4.5 control channel message opcodes (`NMT_*`).
pub mod nmt {
    pub const HELLO: u8 = 0;
    pub const WELCOME: u8 = 1;
    pub const UPGRADE: u8 = 2;
    pub const CHALLENGE: u8 = 3;
    pub const NETSPEED: u8 = 4;
    pub const LOGIN: u8 = 5;
    pub const FAILURE: u8 = 6;
    pub const JOIN: u8 = 9;
    pub const JOIN_SPLIT: u8 = 10;
    pub const SKIP: u8 = 15;
    pub const ABORT: u8 = 16;
    pub const NET_GUID_ASSIGN: u8 = 18;
    /// Opcode 19: `NMT_BuildIdMismatch` (`FNetControlMessage<19>::Send`, `0x02430760`).
    pub const BUILD_ID_MISMATCH: u8 = 19;
    /// Legacy alias for opcode 19 (`BUILD_ID_MISMATCH`).
    pub const SECURITY_VIOLATION: u8 = 19;
    pub const ARK_MOD_INFO: u8 = 20;
    pub const ARK_TOTAL_CONVERSION_INFO: u8 = 21;
    pub const BATTLEYE: u8 = 22;
    pub const TINY_TOKEN_ACK: u8 = 23;
    pub const BEACON_WELCOME: u8 = 25;
    pub const BEACON_JOIN: u8 = 26;
    pub const BEACON_ASSIGN_GUID: u8 = 27;
    pub const BEACON_NET_GUID_ACK: u8 = 28;
    pub const ACTIVE_EVENT: u8 = 29;
    pub const WORLD_MODIFIER: u8 = 30;
}

/// Decoded UE 4.5 / ARK control channel message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlMessage {
    /// `NMT_Hello (0)` — client -> server initial greeting.
    Hello {
        is_little_endian: u8,
        /// ARK client mod/version string (comma-separated mod IDs or build info).
        client_info: String,
        remote_network_version: i32,
        remote_network_features: i32,
        checksum_guid: Guid,
        client_checksum: u32,
    },
    /// `NMT_Welcome (1)` — server -> client map & game mode to load.
    Welcome {
        level_name: String,
        game_name: String,
    },
    /// `NMT_Upgrade (2)` — server -> client version mismatch notice.
    Upgrade {
        remote_network_version: i32,
        remote_network_features: i32,
    },
    /// `NMT_Challenge (3)` — server -> client authentication challenge.
    Challenge {
        client_id: i32,
        challenge: String,
    },
    /// `NMT_Netspeed (4)` — client -> server requested bandwidth cap (bytes/sec).
    Netspeed {
        net_speed: i32,
    },
    /// `NMT_Login (5)` — client -> server login credentials, URL options, and SteamID.
    Login {
        client_response: String,
        request_url: String,
        unique_id: UniqueNetIdRepl,
        flags: u8,
    },
    /// `NMT_Failure (6)` — server -> client rejection/disconnect reason.
    Failure {
        error_msg: String,
    },
    /// `NMT_Join (9)` — client -> server map loaded, ready to spawn PlayerController.
    Join {
        join_token: u64,
    },
    /// `NMT_JoinSplit (10)` — split-screen secondary player join.
    JoinSplit {
        request_url: String,
        unique_id: UniqueNetIdRepl,
    },
    /// `NMT_Skip (15)` — skip package download.
    Skip {
        package_index: i32,
    },
    /// `NMT_Abort (16)` — abort actor channel creation.
    Abort {
        ch_index: i32,
    },
    /// `NMT_NetGUIDAssign (18)` — server -> client explicit NetGUID mapping.
    NetGuidAssign {
        net_guid: NetworkGuid,
        path: String,
    },
    /// `NMT_BuildIdMismatch (19)` — server -> client expected ARK BuildId (`361`).
    SecurityViolation {
        code: u32,
    },
    /// `NMT_ArkModInfo (20)` — ARK mod identity/GUID advertisement.
    ArkModInfo {
        mod_name: String,
        mod_id: u64,
        mod_guid: Guid,
    },
    /// `NMT_ArkTotalConversionInfo (21)` — ARK Total Conversion identity/GUID (`0x027506f3`).
    ArkTotalConversionInfo {
        tc_name: String,
        tc_id: u64,
        tc_guid: Guid,
    },
    /// `NMT_BattlEye (22)` — server -> client BattlEye requirement notice (`0x027466d0`).
    BattlEye {
        payload: String,
    },
    /// `NMT_TinyTokenAck (23)` — raw-UDP per-packet tiny token acknowledgement (`0x025dd850`).
    TinyTokenAck {
        token_bytes: Vec<u8>,
    },
    /// `NMT_BeaconWelcome (25)`.
    BeaconWelcome,
    /// `NMT_BeaconJoin (26)`.
    BeaconJoin {
        beacon_type: String,
    },
    /// `NMT_BeaconAssignGUID (27)`.
    BeaconAssignGuid {
        net_guid: NetworkGuid,
    },
    /// `NMT_BeaconNetGUIDAck (28)`.
    BeaconNetGuidAck {
        beacon_type: String,
    },
    /// `NMT_ActiveEvent (29)` — server -> client active seasonal event name (`0x027467a0`).
    ActiveEvent {
        event_name: String,
    },
    /// `NMT_WorldModifier (30)` — server -> client `[ServerSettings] WorldModifier` (`0x02746870`).
    WorldModifier {
        modifier: String,
    },
}

impl ControlMessage {
    pub fn opcode(&self) -> u8 {
        match self {
            Self::Hello { .. } => nmt::HELLO,
            Self::Welcome { .. } => nmt::WELCOME,
            Self::Upgrade { .. } => nmt::UPGRADE,
            Self::Challenge { .. } => nmt::CHALLENGE,
            Self::Netspeed { .. } => nmt::NETSPEED,
            Self::Login { .. } => nmt::LOGIN,
            Self::Failure { .. } => nmt::FAILURE,
            Self::Join { .. } => nmt::JOIN,
            Self::JoinSplit { .. } => nmt::JOIN_SPLIT,
            Self::Skip { .. } => nmt::SKIP,
            Self::Abort { .. } => nmt::ABORT,
            Self::NetGuidAssign { .. } => nmt::NET_GUID_ASSIGN,
            Self::SecurityViolation { .. } => nmt::BUILD_ID_MISMATCH,
            Self::ArkModInfo { .. } => nmt::ARK_MOD_INFO,
            Self::ArkTotalConversionInfo { .. } => nmt::ARK_TOTAL_CONVERSION_INFO,
            Self::BattlEye { .. } => nmt::BATTLEYE,
            Self::TinyTokenAck { .. } => nmt::TINY_TOKEN_ACK,
            Self::BeaconWelcome => nmt::BEACON_WELCOME,
            Self::BeaconJoin { .. } => nmt::BEACON_JOIN,
            Self::BeaconAssignGuid { .. } => nmt::BEACON_ASSIGN_GUID,
            Self::BeaconNetGuidAck { .. } => nmt::BEACON_NET_GUID_ACK,
            Self::ActiveEvent { .. } => nmt::ACTIVE_EVENT,
            Self::WorldModifier { .. } => nmt::WORLD_MODIFIER,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "NMT_Hello",
            Self::Welcome { .. } => "NMT_Welcome",
            Self::Upgrade { .. } => "NMT_Upgrade",
            Self::Challenge { .. } => "NMT_Challenge",
            Self::Netspeed { .. } => "NMT_Netspeed",
            Self::Login { .. } => "NMT_Login",
            Self::Failure { .. } => "NMT_Failure",
            Self::Join { .. } => "NMT_Join",
            Self::JoinSplit { .. } => "NMT_JoinSplit",
            Self::Skip { .. } => "NMT_Skip",
            Self::Abort { .. } => "NMT_Abort",
            Self::NetGuidAssign { .. } => "NMT_NetGUIDAssign",
            Self::SecurityViolation { .. } => "NMT_BuildIdMismatch",
            Self::ArkModInfo { .. } => "NMT_ArkModInfo",
            Self::ArkTotalConversionInfo { .. } => "NMT_ArkTotalConversionInfo",
            Self::BattlEye { .. } => "NMT_BattlEye",
            Self::TinyTokenAck { .. } => "NMT_TinyTokenAck",
            Self::BeaconWelcome => "NMT_BeaconWelcome",
            Self::BeaconJoin { .. } => "NMT_BeaconJoin",
            Self::BeaconAssignGuid { .. } => "NMT_BeaconAssignGUID",
            Self::BeaconNetGuidAck { .. } => "NMT_BeaconNetGUIDAck",
            Self::ActiveEvent { .. } => "NMT_ActiveEvent",
            Self::WorldModifier { .. } => "NMT_WorldModifier",
        }
    }

    pub fn trace_detail(&self) -> String {
        match self {
            Self::Hello {
                is_little_endian,
                client_info,
                remote_network_version,
                remote_network_features,
                checksum_guid,
                client_checksum,
            } => format!(
                "le={is_little_endian} min={remote_network_version} net={remote_network_features} build={client_checksum} guid={} info={client_info}",
                checksum_guid.to_ark_hex()
            ),
            Self::Welcome { level_name, game_name } => {
                format!("level={level_name} game={game_name}")
            }
            Self::Upgrade { remote_network_version, remote_network_features } => {
                format!("min={remote_network_version} net={remote_network_features}")
            }
            Self::Challenge { client_id, challenge } => {
                format!("ver={client_id} challenge={challenge}")
            }
            Self::Netspeed { net_speed } => format!("speed={net_speed}"),
            Self::Login { client_response, request_url, unique_id, flags } => format!(
                "url={request_url} uid={:?} resp_len={} flags={flags}",
                unique_id.0,
                client_response.len()
            ),
            Self::Failure { error_msg } => format!("error={error_msg}"),
            Self::Join { join_token } => format!("token={join_token}"),
            Self::JoinSplit { request_url, unique_id } => {
                format!("url={request_url} uid={:?}", unique_id.0)
            }
            Self::Skip { package_index } => format!("pkg={package_index}"),
            Self::Abort { ch_index } => format!("ch={ch_index}"),
            Self::NetGuidAssign { net_guid, path } => format!("guid={} path={path}", net_guid.0),
            Self::SecurityViolation { code } => format!("build={code}"),
            Self::ArkModInfo { mod_name, mod_id, mod_guid } => {
                format!("id={mod_id} name={mod_name} guid={}", mod_guid.to_ark_hex())
            }
            Self::ArkTotalConversionInfo { tc_name, tc_id, tc_guid } => {
                format!("id={tc_id} name={tc_name} guid={}", tc_guid.to_ark_hex())
            }
            Self::BattlEye { payload } => format!("len={}", payload.len()),
            Self::TinyTokenAck { token_bytes } => format!("len={}", token_bytes.len()),
            Self::BeaconWelcome => String::new(),
            Self::BeaconJoin { beacon_type } | Self::BeaconNetGuidAck { beacon_type } => {
                format!("type={beacon_type}")
            }
            Self::BeaconAssignGuid { net_guid } => format!("guid={}", net_guid.0),
            Self::ActiveEvent { event_name } => format!("event={event_name}"),
            Self::WorldModifier { modifier } => format!("modifier={modifier}"),
        }
    }

    pub fn encode(&self, w: &mut BitWriter) {
        w.write_u8(self.opcode());
        match self {
            Self::Hello {
                is_little_endian,
                client_info,
                remote_network_version,
                remote_network_features,
                checksum_guid,
                client_checksum,
            } => {
                w.write_u8(*is_little_endian);
                w.write_fstring(client_info);
                w.write_i32(*remote_network_version);
                w.write_i32(*remote_network_features);
                w.write_guid(*checksum_guid);
                w.write_u32(*client_checksum);
            }
            Self::Welcome { level_name, game_name } => {
                w.write_fstring(level_name);
                w.write_fstring(game_name);
            }
            Self::Upgrade { remote_network_version, remote_network_features } => {
                w.write_i32(*remote_network_version);
                w.write_i32(*remote_network_features);
            }
            Self::Challenge { client_id, challenge } => {
                w.write_i32(*client_id);
                w.write_fstring(challenge);
            }
            Self::Netspeed { net_speed } => {
                w.write_i32(*net_speed);
            }
            Self::Login { client_response, request_url, unique_id, flags } => {
                w.write_fstring(client_response);
                w.write_fstring(request_url);
                w.write_unique_net_id(unique_id);
                w.write_u8(*flags);
            }
            Self::Failure { error_msg } => {
                w.write_fstring(error_msg);
            }
            Self::Join { join_token } => {
                w.write_u64(*join_token);
            }
            Self::JoinSplit { request_url, unique_id } => {
                w.write_fstring(request_url);
                w.write_unique_net_id(unique_id);
            }
            Self::Skip { package_index } => {
                w.write_i32(*package_index);
            }
            Self::Abort { ch_index } => {
                w.write_i32(*ch_index);
            }
            Self::NetGuidAssign { net_guid, path } => {
                w.write_u32(net_guid.0);
                w.write_fstring(path);
            }
            Self::SecurityViolation { code } => {
                w.write_u32(*code);
            }
            Self::ArkModInfo { mod_name, mod_id, mod_guid } => {
                w.write_fstring(mod_name);
                w.write_u64(*mod_id);
                w.write_guid(*mod_guid);
            }
            Self::ArkTotalConversionInfo { tc_name, tc_id, tc_guid } => {
                w.write_fstring(tc_name);
                w.write_u64(*tc_id);
                w.write_guid(*tc_guid);
            }
            Self::BattlEye { payload } => {
                w.write_fstring(payload);
            }
            Self::TinyTokenAck { token_bytes } => {
                w.write_i32(token_bytes.len() as i32);
                w.write_bytes(token_bytes);
            }
            Self::BeaconWelcome => {}
            Self::BeaconJoin { beacon_type } | Self::BeaconNetGuidAck { beacon_type } => {
                w.write_fstring(beacon_type);
            }
            Self::BeaconAssignGuid { net_guid } => {
                w.write_u32(net_guid.0);
            }
            Self::ActiveEvent { event_name } => {
                w.write_fstring(event_name);
            }
            Self::WorldModifier { modifier } => {
                w.write_fstring(modifier);
            }
        }
    }

    pub fn decode(r: &mut BitReader<'_>) -> Result<Self, String> {
        let op = r.read_u8()?;
        match op {
            nmt::HELLO => Ok(Self::Hello {
                is_little_endian: r.read_u8()?,
                client_info: r.read_fstring()?,
                remote_network_version: r.read_i32()?,
                remote_network_features: r.read_i32()?,
                checksum_guid: r.read_guid()?,
                client_checksum: r.read_u32()?,
            }),
            nmt::WELCOME => Ok(Self::Welcome {
                level_name: r.read_fstring()?,
                game_name: r.read_fstring()?,
            }),
            nmt::UPGRADE => Ok(Self::Upgrade {
                remote_network_version: r.read_i32()?,
                remote_network_features: r.read_i32()?,
            }),
            nmt::CHALLENGE => Ok(Self::Challenge {
                client_id: r.read_i32()?,
                challenge: r.read_fstring()?,
            }),
            nmt::NETSPEED => Ok(Self::Netspeed { net_speed: r.read_i32()? }),
            nmt::LOGIN => Ok(Self::Login {
                client_response: r.read_fstring()?,
                request_url: r.read_fstring()?,
                unique_id: r.read_unique_net_id()?,
                flags: r.read_u8()?,
            }),
            nmt::FAILURE => Ok(Self::Failure { error_msg: r.read_fstring()? }),
            nmt::JOIN => Ok(Self::Join { join_token: r.read_u64()? }),
            nmt::JOIN_SPLIT => Ok(Self::JoinSplit {
                request_url: r.read_fstring()?,
                unique_id: r.read_unique_net_id()?,
            }),
            nmt::SKIP => Ok(Self::Skip { package_index: r.read_i32()? }),
            nmt::ABORT => Ok(Self::Abort { ch_index: r.read_i32()? }),
            nmt::NET_GUID_ASSIGN => Ok(Self::NetGuidAssign {
                net_guid: NetworkGuid(r.read_u32()?),
                path: r.read_fstring()?,
            }),
            nmt::SECURITY_VIOLATION => Ok(Self::SecurityViolation { code: r.read_u32()? }),
            nmt::ARK_MOD_INFO => Ok(Self::ArkModInfo {
                mod_name: r.read_fstring()?,
                mod_id: r.read_u64()?,
                mod_guid: r.read_guid()?,
            }),
            nmt::ARK_TOTAL_CONVERSION_INFO => Ok(Self::ArkTotalConversionInfo {
                tc_name: r.read_fstring()?,
                tc_id: r.read_u64()?,
                tc_guid: r.read_guid()?,
            }),
            nmt::BATTLEYE => Ok(Self::BattlEye { payload: r.read_fstring()? }),
            nmt::TINY_TOKEN_ACK => {
                let len = r.read_i32()?;
                if !(0..=4096).contains(&len) {
                    return Err(format!("invalid TinyTokenAck length {len}"));
                }
                let token_bytes = r.read_bytes(len as usize)?;
                Ok(Self::TinyTokenAck { token_bytes })
            }
            nmt::BEACON_WELCOME => Ok(Self::BeaconWelcome),
            nmt::BEACON_JOIN => Ok(Self::BeaconJoin { beacon_type: r.read_fstring()? }),
            nmt::BEACON_ASSIGN_GUID => Ok(Self::BeaconAssignGuid { net_guid: NetworkGuid(r.read_u32()?) }),
            nmt::BEACON_NET_GUID_ACK => Ok(Self::BeaconNetGuidAck { beacon_type: r.read_fstring()? }),
            nmt::ACTIVE_EVENT => Ok(Self::ActiveEvent { event_name: r.read_fstring()? }),
            nmt::WORLD_MODIFIER => Ok(Self::WorldModifier { modifier: r.read_fstring()? }),
            other => Err(format!("unknown NMT control message opcode {other}")),
        }
    }

    /// Wraps this control message in a reliable channel-0 bunch.
    pub fn to_bunch(&self, open: bool) -> Bunch {
        let mut w = BitWriter::new();
        self.encode(&mut w);
        let mut b = Bunch::new(CONTROL_CHANNEL_INDEX, ChannelType::Control, true, w);
        b.open = open;
        b
    }

    /// Decodes all control messages packed sequentially inside a control channel bunch.
    pub fn decode_bunch(bunch: &Bunch) -> Result<Vec<Self>, String> {
        let mut r = bunch.reader()?;
        let mut out = Vec::new();
        while r.bits_left() >= 8 {
            out.push(Self::decode(&mut r)?);
        }
        Ok(out)
    }
}

/// Parses a UE4 `?Key=Value?Flag` request URL from `NMT_Login`.
pub fn parse_url_options(url: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in url.split('?').skip(1) {
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            map.insert(k.to_ascii_lowercase(), v.to_string());
        } else {
            map.insert(part.to_ascii_lowercase(), String::new());
        }
    }
    map
}

/// Server-side configuration for validating incoming handshakes.
#[derive(Clone, Debug)]
pub struct HandshakeConfig {
    /// Server `GEngineMinNetVersion` (`7038` on stock ASE v361.7).
    pub network_version: i32,
    /// Server `GEngineNetVersion` (`0` on stock Linux `ShooterGameServer`, `7_731_592` on Win64).
    pub network_features: i32,
    /// Require exact `GEngineNetVersion` match (`UNetDriver +0x74`, default `false` on stock).
    pub require_exact_net_version: bool,
    /// Expected ARK BuildId (`361` = `0x169`); if `Some(b)`, mismatch emits `NMT_BuildIdMismatch (19)`.
    pub expected_checksum: Option<u32>,
    /// Expected UE4 `UGeneralProjectSettings::ProjectID` (`ARK_PROJECT_ID`); if `Some(g)`,
    /// mismatch emits `NMT_Failure("Incompatible game connection.")`.
    pub expected_project_id: Option<Guid>,
    /// Required active Workshop mod IDs (order-preserving).
    pub active_mods: Vec<(u64, Guid)>,
    /// Optional friendly/folder names per mod ID advertised in `NMT_ArkModInfo`.
    pub mod_names: BTreeMap<u64, String>,
    /// Map path sent in `NMT_Welcome` (e.g. `"/Game/Maps/TheIslandSubMaps/TheIsland"`).
    pub map_name: String,
    /// GameMode class sent in `NMT_Welcome` (e.g. `"/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C"`).
    pub game_mode: String,
    /// Active seasonal event sent in `NMT_ActiveEvent (29)` before mods & Welcome (`Some("None")` on stock).
    pub active_event: Option<String>,
    /// Optional `[ServerSettings] WorldModifier` sent in `NMT_WorldModifier (30)`.
    pub world_modifier: Option<String>,
    /// Emit `NMT_BattlEye (22)` after `NMT_Welcome` when BattlEye is enabled (`false` with `-NoBattlEye`).
    pub battleye_enabled: bool,
    /// When true (`--no-steam-auth` / Goldberg rig mode), accept logins without Steam backend
    /// ticket verification and synthesize a deterministic fallback SteamID if `UniqueNetIdRepl`
    /// is missing or non-numeric.
    pub no_steam_auth: bool,
    /// When true (production wiring sets it from `!no_steam_auth`), logins must
    /// present a stock-shaped `<steamid>|<hex ticket>` auth token that the
    /// configured [`SteamTicketVerifier`] approves (stock
    /// `AShooterGameSession::ApproveLogin` + `FOnlineSessionSteam::
    /// InlineCheckAuthToken`): malformed/ID-mismatched tickets and
    /// denied/unavailable verdicts reject with `NMT_Failure`
    /// (`"Invalid authentication token."`); a `Pending` verdict parks the
    /// login in [`HandshakeState::AwaitingAuth`] until
    /// [`HandshakeDriver::on_auth_verdict`] or the stock 120 s timeout
    /// ([`HandshakeDriver::poll_auth_timeout`]). The struct default stays
    /// `false` so direct-driver unit tests keep historical behavior; the
    /// server always derives it from the launch `--no-steam-auth` flag.
    pub require_steam_ticket: bool,
    /// Steam backend ticket verifier consulted when `require_steam_ticket`
    /// is set. `None` means no backend is loaded: fail-closed deny.
    pub ticket_verifier: Option<Arc<dyn SteamTicketVerifier>>,
    /// Optional server join password (checked against `ClientResponse` `<ticket>|||<password>` and `?Password=`).
    pub server_password: Option<String>,
    pub max_players: usize,
    pub min_net_speed: i32,
    pub max_net_speed: i32,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        Self {
            network_version: ARK_ENGINE_MIN_NET_VERSION,
            network_features: ARK_ENGINE_NET_VERSION_LINUX,
            require_exact_net_version: false,
            expected_checksum: None,
            expected_project_id: None,
            active_mods: Vec::new(),
            mod_names: BTreeMap::new(),
            map_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            game_mode: "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C".into(),
            active_event: Some("None".into()),
            world_modifier: None,
            battleye_enabled: false,
            no_steam_auth: false,
            require_steam_ticket: false,
            ticket_verifier: None,
            server_password: None,
            max_players: 70,
            min_net_speed: ARK_MIN_NET_SPEED,
            max_net_speed: ARK_MAX_NET_SPEED,
        }
    }
}

impl HandshakeConfig {
    /// Strict stock ASE v361.7 server configuration matching live `ShooterGameServer` validation
    /// (`BuildId = 361`, `ProjectID = ARK_PROJECT_ID`, `GEngineMinNetVersion = 7038`, `GEngineNetVersion = 0`).
    pub fn stock_ark() -> Self {
        Self {
            expected_checksum: Some(ARK_BUILD_ID),
            expected_project_id: Some(ARK_PROJECT_ID),
            ..Self::default()
        }
    }
}

/// Server-side connection handshake stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandshakeState {
    AwaitingHello,
    AwaitingLogin,
    /// Steam ticket submitted to the backend and parked (stock
    /// `CurrentUsersTryingToAuthAndGetLoginLock` entry): no Welcome until
    /// [`HandshakeDriver::on_auth_verdict`] approves it or
    /// [`HandshakeDriver::poll_auth_timeout`] fires the 120 s Tick kick.
    AwaitingAuth,
    AwaitingJoin,
    Joined,
    Rejected,
}

/// Side-effect events emitted by [`HandshakeDriver`] for the server to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeEvent {
    SendControl(ControlMessage),
    UpdateNetSpeed(u32),
    SpawnPlayerController {
        client_id: i32,
        steam_id: u64,
        player_name: String,
        options: BTreeMap<String, String>,
        join_token: u64,
        net_speed: u32,
    },
    Disconnect {
        reason: String,
    },
}

/// Per-connection control-channel handshake state machine.
#[derive(Clone, Debug)]
pub struct HandshakeDriver {
    pub state: HandshakeState,
    pub client_id: i32,
    pub challenge: String,
    pub steam_id: Option<u64>,
    pub player_name: String,
    pub options: BTreeMap<String, String>,
    pub net_speed: u32,
    /// World-time (secs) at which this login parked in `AwaitingAuth`
    /// (stock `FCurrentLoginAuthCheck::TimeStarted`); set by the server
    /// poll loop right after the Login message parks the driver.
    pub auth_started_secs: Option<f64>,
}

impl HandshakeDriver {
    pub fn new(client_id: i32, challenge_nonce: u64) -> Self {
        Self {
            state: HandshakeState::AwaitingHello,
            client_id,
            // Verified against `UWorld::NotifyControlMessage` (`0x027512ec`): `FString::Printf(L"%08X", rand)`.
            challenge: format!("{:08X}", challenge_nonce as u32),
            steam_id: None,
            player_name: String::new(),
            options: BTreeMap::new(),
            net_speed: 15_000,
            auth_started_secs: None,
        }
    }

    /// Stock `UWorld::WelcomePlayer` control-message sequence, emitted when
    /// a login is approved (immediately, or from
    /// [`Self::on_auth_verdict`] after a parked inline-auth login completes
    /// in GameMode Tick).
    fn welcome_events(&self, cfg: &HandshakeConfig) -> Vec<HandshakeEvent> {
        let mut out = Vec::new();
        // 1. `NMT_ActiveEvent (29)`
        if let Some(ref ev) = cfg.active_event {
            out.push(HandshakeEvent::SendControl(ControlMessage::ActiveEvent {
                event_name: ev.clone(),
            }));
        }
        // 2. `NMT_WorldModifier (30)` when configured
        if let Some(ref wm) = cfg.world_modifier
            && !wm.is_empty()
        {
            out.push(HandshakeEvent::SendControl(ControlMessage::WorldModifier {
                modifier: wm.clone(),
            }));
        }
        // 3. `NMT_ArkModInfo (20)` per active mod
        for &(mod_id, mod_guid) in &cfg.active_mods {
            let mod_name = cfg
                .mod_names
                .get(&mod_id)
                .cloned()
                .unwrap_or_else(|| format!("Mod_{mod_id}"));
            out.push(HandshakeEvent::SendControl(ControlMessage::ArkModInfo {
                mod_name,
                mod_id,
                mod_guid,
            }));
        }
        // 4. `NMT_Welcome (1)` (with `?GameModIds=...` when mods are active).
        let level_name = if cfg.active_mods.is_empty() {
            cfg.map_name.clone()
        } else {
            let ids: Vec<String> = cfg.active_mods.iter().map(|(id, _)| id.to_string()).collect();
            format!("{}?GameModIds={}", cfg.map_name, ids.join(","))
        };
        out.push(HandshakeEvent::SendControl(ControlMessage::Welcome {
            level_name,
            game_name: cfg.game_mode.clone(),
        }));
        // 5. `NMT_BattlEye (22)` when BattlEye is enabled
        if cfg.battleye_enabled {
            out.push(HandshakeEvent::SendControl(ControlMessage::BattlEye {
                payload: String::new(),
            }));
        }
        out
    }

    /// Completes a parked inline-auth login, mirroring stock
    /// `AShooterGameMode::Tick`'s `CurrentUsersTryingToAuthAndGetLoginLock`
    /// sweep: a successful finished check calls `WelcomePlayer`; a failed
    /// one sends `NMT_Failure("Invalid authentication token.")` and closes.
    /// No-op unless the driver is in [`HandshakeState::AwaitingAuth`].
    pub fn on_auth_verdict(
        &mut self,
        cfg: &HandshakeConfig,
        passed: bool,
    ) -> Vec<HandshakeEvent> {
        if self.state != HandshakeState::AwaitingAuth {
            return Vec::new();
        }
        self.auth_started_secs = None;
        if passed {
            self.state = HandshakeState::AwaitingJoin;
            self.welcome_events(cfg)
        } else {
            self.state = HandshakeState::Rejected;
            let reason = INVALID_AUTH_TOKEN.to_string();
            vec![
                HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }),
                HandshakeEvent::Disconnect { reason },
            ]
        }
    }

    /// Stock 120 s pending-auth timeout from `AShooterGameMode::Tick`:
    /// `120.0 < now - TimeStarted` sends
    /// `NMT_Failure("Timed Out Authenticating")` and closes the connection.
    /// No-op unless parked and past the deadline.
    pub fn poll_auth_timeout(&mut self, now_secs: f64) -> Vec<HandshakeEvent> {
        if self.state != HandshakeState::AwaitingAuth {
            return Vec::new();
        }
        let Some(started) = self.auth_started_secs else {
            return Vec::new();
        };
        if now_secs - started <= crate::steam_master::AUTH_PENDING_TIMEOUT_SECS {
            return Vec::new();
        }
        self.auth_started_secs = None;
        self.state = HandshakeState::Rejected;
        let reason = TIMED_OUT_AUTHENTICATING.to_string();
        vec![
            HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }),
            HandshakeEvent::Disconnect { reason },
        ]
    }

    /// Processes one client control message and returns the server's response actions, matching
    /// `UWorld::NotifyControlMessage` (`0x02750c50`) and `AShooterGameSession::ApproveLogin` (`0x00d703f0`).
    pub fn on_message(
        &mut self,
        msg: ControlMessage,
        cfg: &HandshakeConfig,
        current_players: usize,
    ) -> Vec<HandshakeEvent> {
        let mut out = Vec::new();
        match (self.state, msg) {
            (
                HandshakeState::AwaitingHello,
                ControlMessage::Hello {
                    client_info,
                    remote_network_version,
                    remote_network_features,
                    checksum_guid,
                    client_checksum,
                    ..
                },
            ) => {
                // 1. ARK BuildId check (`0x02751151`): mismatch emits `NMT_BuildIdMismatch (19)`.
                if let Some(expected_build) = cfg.expected_checksum
                    && client_checksum != expected_build
                {
                    self.state = HandshakeState::Rejected;
                    out.push(HandshakeEvent::SendControl(ControlMessage::SecurityViolation {
                        code: expected_build,
                    }));
                    out.push(HandshakeEvent::Disconnect {
                        reason: format!(
                            "ARK BuildId mismatch: client {client_checksum} != server {expected_build}"
                        ),
                    });
                    return out;
                }
                // 2. UE4 `IsNetworkCompatible` check (`0x0275119f`): mismatch emits `NMT_Upgrade (2)`.
                if !is_network_compatible(
                    cfg.require_exact_net_version,
                    remote_network_features,
                    remote_network_version,
                    cfg.network_features,
                    cfg.network_version,
                ) {
                    self.state = HandshakeState::Rejected;
                    out.push(HandshakeEvent::SendControl(ControlMessage::Upgrade {
                        remote_network_version: cfg.network_version,
                        remote_network_features: cfg.network_features,
                    }));
                    out.push(HandshakeEvent::Disconnect {
                        reason: format!(
                            "network version mismatch: client min={remote_network_version} ver={remote_network_features}, server min={} ver={}",
                            cfg.network_version, cfg.network_features
                        ),
                    });
                    return out;
                }
                // 3. `UGeneralProjectSettings::ProjectID` check (`0x027511dd`): mismatch emits exact stock `NMT_Failure`.
                if let Some(expected_pid) = cfg.expected_project_id
                    && checksum_guid != expected_pid
                {
                    self.state = HandshakeState::Rejected;
                    let reason = "Incompatible game connection.".to_string();
                    out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                        error_msg: reason.clone(),
                    }));
                    out.push(HandshakeEvent::Disconnect { reason });
                    return out;
                }
                // 4. Validate required mods if the client advertised a mod list in `client_info` (`Mods=...`).
                if !cfg.active_mods.is_empty()
                    && let Some(mod_csv) = extract_hello_mods(&client_info)
                {
                    let client_mods: Vec<u64> = mod_csv
                        .split(',')
                        .filter_map(|s| s.trim().parse::<u64>().ok())
                        .collect();
                    for &(req_id, _) in &cfg.active_mods {
                        if !client_mods.contains(&req_id) {
                            self.state = HandshakeState::Rejected;
                            let reason = format!("Mod Version Mismatch: missing mod {req_id}");
                            out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                                error_msg: reason.clone(),
                            }));
                            out.push(HandshakeEvent::Disconnect { reason });
                            return out;
                        }
                    }
                }

                // 5. Negotiated version (`0x027511cb`): `min(GEngineNetVersion, RemoteNetVersion)`.
                let negotiated_ver = cfg.network_features.min(remote_network_features);
                self.state = HandshakeState::AwaitingLogin;
                out.push(HandshakeEvent::SendControl(ControlMessage::Challenge {
                    client_id: negotiated_ver,
                    challenge: self.challenge.clone(),
                }));
            }
            (
                HandshakeState::AwaitingLogin,
                ControlMessage::Login { client_response, request_url, unique_id, .. },
            ) => {
                if current_players >= cfg.max_players {
                    self.state = HandshakeState::Rejected;
                    let reason = "Server is full".to_string();
                    out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                    out.push(HandshakeEvent::Disconnect { reason });
                    return out;
                }
                let opts = parse_url_options(&request_url);
                // Steam-auth mode (`--steam-auth` production wiring): stock
                // `UWorld::NotifyControlMessage` (NMT_Login) stores the
                // connection `PlayerId` from `UniqueNetIdRepl`, rewrites
                // `ClientResponse` to `"<PlayerId>|<original>"`, then
                // `AShooterGameMode::PreLogin` rejects a null UniqueNetId
                // with "A valid login was not provided." before
                // `ApproveLogin` ever splits the token. A present but
                // non-numeric UniqueNetId reaches `InlineCheckAuthToken`,
                // whose IsValid check fails it inline as an invalid token.
                let require_steam_ticket = cfg.require_steam_ticket && !cfg.no_steam_auth;
                let claimed_id = unique_id.as_steam_id();
                if require_steam_ticket {
                    let prelogin_error = match unique_id.as_str() {
                        None => Some(VALID_LOGIN_NOT_PROVIDED),
                        Some(_) if claimed_id.is_none() => Some(INVALID_AUTH_TOKEN),
                        Some(_) => None,
                    };
                    if let Some(reason) = prelogin_error {
                        self.state = HandshakeState::Rejected;
                        out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                            error_msg: reason.to_string(),
                        }));
                        out.push(HandshakeEvent::Disconnect { reason: reason.to_string() });
                        return out;
                    }
                }
                if let Some(required_pw) = &cfg.server_password
                    && !required_pw.is_empty()
                {
                    // Stock `AShooterGameSession::ApproveLogin`: split the
                    // (rewritten) `ClientResponse` at `"|||"`; the right part
                    // with leading `|`s stripped is the password. In
                    // no-steam-auth (rig/Goldberg) mode keep the legacy
                    // first-pipe extraction on the original response, and in
                    // both modes accept `?Password=` / `?ServerPassword=` URL
                    // options for legacy/smoke clients.
                    let got_owned;
                    let got: &str = if require_steam_ticket {
                        let claimed = claimed_id.unwrap_or(0);
                        let rewritten = format!("{claimed}|{client_response}");
                        let (_, tail) = split_login_client_response(&rewritten);
                        if !tail.is_empty() {
                            got_owned = tail.to_string();
                            &got_owned
                        } else {
                            extract_login_password(&client_response, &opts)
                        }
                    } else {
                        extract_login_password(&client_response, &opts)
                    };
                    if got.is_empty() {
                        self.state = HandshakeState::Rejected;
                        let reason = "Invalid Server Password(Empty Password Field).".to_string();
                        out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                            error_msg: reason.clone(),
                        }));
                        out.push(HandshakeEvent::Disconnect { reason });
                        return out;
                    }
                    if got != required_pw {
                        self.state = HandshakeState::Rejected;
                        let reason = "Invalid Server Password.".to_string();
                        out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                            error_msg: reason.clone(),
                        }));
                        out.push(HandshakeEvent::Disconnect { reason });
                        return out;
                    }
                }
                let steam_id = match unique_id.as_steam_id() {
                    Some(id) => id,
                    None if cfg.no_steam_auth => {
                        // Goldberg / offline rig fallback when UniqueNetIdRepl is absent or non-numeric.
                        76561198000000000u64.saturating_add(self.client_id.unsigned_abs() as u64)
                    }
                    None => {
                        self.state = HandshakeState::Rejected;
                        let reason = "A valid login was not provided.".to_string();
                        out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                        out.push(HandshakeEvent::Disconnect { reason });
                        return out;
                    }
                };

                self.steam_id = Some(steam_id);
                self.player_name = opts
                    .get("name")
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Survivor_{}", steam_id % 10000));
                self.options = opts;

                // Stock inline-auth gate (`ApproveLogin` -> `InlineCheckAuthToken`):
                // after the password check, the rewritten token
                // `"<PlayerId>|<hex ticket>"` (password tail already split
                // off) must parse, match the claimed UniqueNetId, pass the
                // SteamID validity block, and be approved by the Steam
                // backend. Shape alone never admits: `Unavailable`/`Denied`
                // reject fail-closed; `Pending` parks the login (stock
                // `CurrentUsersTryingToAuthAndGetLoginLock` entry) with no
                // Welcome until GameMode Tick completes it.
                if require_steam_ticket {
                    let claimed = claimed_id.unwrap_or(0);
                    let rewritten = format!("{claimed}|{client_response}");
                    let (token, _) = split_login_client_response(&rewritten);
                    let reject = |state: &mut HandshakeState| {
                        *state = HandshakeState::Rejected;
                        vec![
                            HandshakeEvent::SendControl(ControlMessage::Failure {
                                error_msg: INVALID_AUTH_TOKEN.to_string(),
                            }),
                            HandshakeEvent::Disconnect {
                                reason: INVALID_AUTH_TOKEN.to_string(),
                            },
                        ]
                    };
                    match parse_auth_token(token, claimed) {
                        Err(e) => {
                            let reason = e.reason().to_string();
                            self.state = HandshakeState::Rejected;
                            out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                                error_msg: reason.clone(),
                            }));
                            out.push(HandshakeEvent::Disconnect { reason });
                            return out;
                        }
                        Ok((_, ticket)) => {
                            let verdict = cfg
                                .ticket_verifier
                                .as_ref()
                                .map(|v| v.verify(claimed, &ticket))
                                .unwrap_or(SteamTicketVerdict::Unavailable);
                            match verdict {
                                SteamTicketVerdict::Approved => {}
                                SteamTicketVerdict::Pending => {
                                    self.state = HandshakeState::AwaitingAuth;
                                    self.auth_started_secs = None;
                                    return out;
                                }
                                SteamTicketVerdict::Denied | SteamTicketVerdict::Unavailable => {
                                    out.extend(reject(&mut self.state));
                                    return out;
                                }
                            }
                        }
                    }
                }

                self.state = HandshakeState::AwaitingJoin;
                out.extend(self.welcome_events(cfg));
            }
            (_, ControlMessage::Netspeed { net_speed }) => {
                let clamped = net_speed.clamp(cfg.min_net_speed, cfg.max_net_speed) as u32;
                self.net_speed = clamped;
                out.push(HandshakeEvent::UpdateNetSpeed(clamped));
            }
            (HandshakeState::AwaitingJoin, ControlMessage::ArkModInfo { .. }) => {
                // Real `ShooterGame.exe` sends `NMT_ArkModInfo(id=0, name="alive")` keepalive
                // heartbeats while loading Workshop mods in `AwaitingJoin` before `NMT_Join`.
            }
            (HandshakeState::AwaitingJoin, ControlMessage::Join { join_token }) => {
                self.state = HandshakeState::Joined;
                out.push(HandshakeEvent::SpawnPlayerController {
                    client_id: self.client_id,
                    steam_id: self.steam_id.unwrap_or(0),
                    player_name: self.player_name.clone(),
                    options: self.options.clone(),
                    join_token,
                    net_speed: self.net_speed,
                });
            }
            (
                HandshakeState::Joined,
                ControlMessage::Abort { .. }
                | ControlMessage::Skip { .. }
                | ControlMessage::ArkModInfo { .. },
            ) => {
                // Stock UE 4.5 `UWorld::NotifyControlMessage` tolerates per-channel `NMT_Abort`
                // (e.g., an unstreamed sublevel actor channel), `NMT_Skip`, `NMT_DebugText`, and
                // mod-info heartbeats on an already-joined connection without dropping the player.
            }
            (state, other) => {
                self.state = HandshakeState::Rejected;
                let reason = format!("unexpected control message {:?} in state {:?}", other.opcode(), state);
                out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                out.push(HandshakeEvent::Disconnect { reason });
            }
        }
        out
    }
}

/// Extracts the server join password from `NMT_Login` `ClientResponse` or URL options.
///
/// Matches stock `AShooterGameSession::ApproveLogin` (`0x140d70c08`): splits `ClientResponse`
/// on the first `|` delimiter and strips any leading `|` characters from the password field
/// (handling `<ticket>|<pw>`, `<ticket>||<pw>`, and `<ticket>|||<pw>` identically), with
/// `?ServerPassword=` / `?Password=` URL fallback for legacy/smoke clients.
fn extract_login_password<'a>(client_response: &'a str, opts: &'a BTreeMap<String, String>) -> &'a str {
    if let Some((_, rest)) = client_response.split_once('|') {
        let pw = rest.trim_start_matches('|');
        if !pw.is_empty() {
            return pw;
        }
    }
    opts.get("serverpassword")
        .or_else(|| opts.get("password"))
        .map(String::as_str)
        .unwrap_or("")
}

fn extract_hello_mods(client_info: &str) -> Option<&str> {
    for seg in client_info.split([';', '?']) {
        if let Some((k, v)) = seg.split_once('=')
            && (k.eq_ignore_ascii_case("mods") || k.eq_ignore_ascii_case("gamemodids"))
        {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_messages_round_trip_exact_wire_format() {
        let msgs = vec![
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: "Mods=731604991,1404697612".into(),
                remote_network_version: 358,
                remote_network_features: 0,
                checksum_guid: Guid([1, 2, 3, 4]),
                client_checksum: 0xDEAD_BEEF,
            },
            ControlMessage::Challenge { client_id: 7, challenge: "ARKCHAL:7:ABCD".into() },
            ControlMessage::Login {
                client_response: "resp".into(),
                request_url: "TheIsland?Name=Bob?Password=secret".into(),
                unique_id: UniqueNetIdRepl::steam(76561198000000123),
                flags: 1,
            },
            ControlMessage::Welcome {
                level_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                game_name: "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C".into(),
            },
            ControlMessage::Netspeed { net_speed: 65000 },
            ControlMessage::Join { join_token: 0x1122_3344_5566_7788 },
            ControlMessage::NetGuidAssign {
                net_guid: NetworkGuid(11),
                path: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            },
            ControlMessage::ArkModInfo {
                mod_name: "StructuresPlus".into(),
                mod_id: 731604991,
                mod_guid: Guid([0xE3E2E416, 0x44CFFFCC, 0x8E42AA8B, 0x8D748948]),
            },
        ];

        for m in msgs {
            let b = m.to_bunch(false);
            let decoded = ControlMessage::decode_bunch(&b).unwrap();
            assert_eq!(decoded, vec![m]);
        }
    }

    #[test]
    fn handshake_state_machine_accepts_valid_and_rejects_bad_password_or_version() {
        let cfg = HandshakeConfig {
            server_password: Some("hunter2".into()),
            expected_checksum: Some(0x1234),
            active_mods: vec![(731604991, Guid([1, 2, 3, 4]))],
            ..Default::default()
        };

        // Bad BuildId -> NMT_BuildIdMismatch (19).
        let mut h_bad_build = HandshakeDriver::new(1, 99);
        let evs = h_bad_build.on_message(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: ARK_ENGINE_NET_VERSION_WIN,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: 0,
            },
            &cfg,
            0,
        );
        assert_eq!(h_bad_build.state, HandshakeState::Rejected);
        assert!(matches!(evs[0], HandshakeEvent::SendControl(ControlMessage::SecurityViolation { code: 0x1234 })));

        // Bad version -> Upgrade.
        let mut h_bad_ver = HandshakeDriver::new(1, 99);
        let evs = h_bad_ver.on_message(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: 1,
                remote_network_features: 2,
                checksum_guid: Guid::ZERO,
                client_checksum: 0x1234,
            },
            &cfg,
            0,
        );
        assert_eq!(h_bad_ver.state, HandshakeState::Rejected);
        assert!(matches!(evs[0], HandshakeEvent::SendControl(ControlMessage::Upgrade { .. })));

        // Happy path: Hello -> Challenge -> Login -> Welcome -> Netspeed -> Join -> SpawnPlayerController.
        let mut h = HandshakeDriver::new(2, 42);
        let evs = h.on_message(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: "Mods=731604991".into(),
                remote_network_version: cfg.network_version,
                remote_network_features: cfg.network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0x1234,
            },
            &cfg,
            0,
        );
        assert_eq!(h.state, HandshakeState::AwaitingLogin);
        assert!(matches!(evs[0], HandshakeEvent::SendControl(ControlMessage::Challenge { .. })));

        let evs = h.on_message(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: "TheIsland?Name=Jon?Password=hunter2".into(),
                unique_id: UniqueNetIdRepl::steam(76561198012345678),
                flags: 0,
            },
            &cfg,
            0,
        );
        assert_eq!(h.state, HandshakeState::AwaitingJoin);
        assert!(evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));

        let evs = h.on_message(ControlMessage::Netspeed { net_speed: 50_000 }, &cfg, 0);
        assert_eq!(evs, vec![HandshakeEvent::UpdateNetSpeed(50_000)]);

        // Stock `AShooterGameSession::ApproveLogin` (`0x140d70c08`) pipe-delimited passwords:
        // single `|`, double `||`, and triple `|||` must all extract the password cleanly,
        // while trailing `|` with no password must return empty.
        let empty_opts = BTreeMap::new();
        assert_eq!(extract_login_password("AABBCC|2y8sarc9", &empty_opts), "2y8sarc9");
        assert_eq!(extract_login_password("AABBCC||2y8sarc9", &empty_opts), "2y8sarc9");
        assert_eq!(extract_login_password("AABBCC|||2y8sarc9", &empty_opts), "2y8sarc9");
        assert_eq!(extract_login_password("AABBCC|", &empty_opts), "");
        assert_eq!(extract_login_password("AABBCC", &empty_opts), "");

        // Client keepalive heartbeat while loading Workshop mods must not disconnect.
        let evs = h.on_message(
            ControlMessage::ArkModInfo {
                mod_id: 0,
                mod_name: "alive".into(),
                mod_guid: Guid::ZERO,
            },
            &cfg,
            0,
        );
        assert!(evs.is_empty());
        assert_eq!(h.state, HandshakeState::AwaitingJoin);

        let evs = h.on_message(ControlMessage::Join { join_token: 77 }, &cfg, 0);
        assert_eq!(h.state, HandshakeState::Joined);
        assert!(matches!(
            evs.as_slice(),
            [HandshakeEvent::SpawnPlayerController { steam_id: 76561198012345678, player_name, join_token: 77, net_speed: 50_000, .. }]
                if player_name == "Jon"
        ));
    }

    /// Test double mirroring a Steam backend that approves exactly one
    /// `(steam_id, ticket)` pair (the `GSClientApprove_t` outcome), or parks
    /// every well-formed ticket when `pending` is set.
    #[derive(Debug)]
    struct StaticVerifier {
        approved: Option<(u64, Vec<u8>)>,
        pending: bool,
    }

    impl SteamTicketVerifier for StaticVerifier {
        fn verify(&self, steam_id: u64, ticket: &[u8]) -> SteamTicketVerdict {
            if self.pending {
                return SteamTicketVerdict::Pending;
            }
            match &self.approved {
                Some((id, bytes)) if *id == steam_id && *bytes == ticket => {
                    SteamTicketVerdict::Approved
                }
                _ => SteamTicketVerdict::Denied,
            }
        }
    }

    fn login_after_hello(
        client_id: i32,
        cfg: &HandshakeConfig,
        client_response: &str,
        unique_id: UniqueNetIdRepl,
    ) -> (HandshakeDriver, Vec<HandshakeEvent>) {
        let mut h = HandshakeDriver::new(client_id, 7);
        let _ = h.on_message(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: cfg.network_version,
                remote_network_features: cfg.network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            },
            cfg,
            0,
        );
        assert_eq!(h.state, HandshakeState::AwaitingLogin);
        let evs = h.on_message(
            ControlMessage::Login {
                client_response: client_response.to_string(),
                request_url: "TheIsland?Name=TicketTester".into(),
                unique_id,
                flags: 0,
            },
            cfg,
            0,
        );
        (h, evs)
    }

    #[test]
    fn steam_auth_gate_rejects_goldberg_and_fake_tickets_and_parks_pending() {
        let claimed: u64 = 76561198000000101;
        let url_id = UniqueNetIdRepl::steam(claimed);
        let ticket_bytes = vec![0xcd_u8; 64];
        let ticket_hex = "cd".repeat(64);
        let good_response = format!("{ticket_hex}"); // client sends raw hex; server rewrites to <id>|<hex>
        let secure = HandshakeConfig {
            no_steam_auth: false,
            require_steam_ticket: true,
            ticket_verifier: Some(Arc::new(StaticVerifier {
                approved: Some((claimed, ticket_bytes.clone())),
                pending: false,
            })),
            ..Default::default()
        };

        // Goldberg/rig shapes reject: placeholder "OK", empty, missing
        // UniqueNetId, and non-numeric UniqueNetId.
        for bad in ["OK", "", "|||"] {
            let (h, evs) = login_after_hello(1, &secure, bad, url_id.clone());
            assert_eq!(h.state, HandshakeState::Rejected, "response {bad:?} must reject");
            assert!(evs.iter().any(|e| matches!(
                e,
                HandshakeEvent::SendControl(ControlMessage::Failure { error_msg })
                    if error_msg == INVALID_AUTH_TOKEN
            )));
            assert!(!evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));
        }
        let (h, evs) = login_after_hello(2, &secure, "OK", UniqueNetIdRepl(None));
        assert_eq!(h.state, HandshakeState::Rejected);
        assert!(evs.iter().any(|e| matches!(
            e,
            HandshakeEvent::SendControl(ControlMessage::Failure { error_msg })
                if error_msg == VALID_LOGIN_NOT_PROVIDED
        )));
        let (h, evs) = login_after_hello(3, &secure, &good_response, UniqueNetIdRepl(Some("notanumber".into())));
        assert_eq!(h.state, HandshakeState::Rejected);
        assert!(evs.iter().any(|e| matches!(
            e,
            HandshakeEvent::SendControl(ControlMessage::Failure { error_msg })
                if error_msg == INVALID_AUTH_TOKEN
        )));

        // Well-formed hex the backend denies (fake ticket) rejects — shape
        // alone never admits.
        let (h, _) = login_after_hello(4, &secure, &"ef".repeat(64), url_id.clone());
        assert_eq!(h.state, HandshakeState::Rejected);

        // Token whose embedded ID is not the claimed UniqueNetId rejects
        // before the backend (client pre-pends its own id in the response).
        let (h, _) = login_after_hello(
            5,
            &secure,
            &format!("76561198000000999|{ticket_hex}"),
            url_id.clone(),
        );
        assert_eq!(h.state, HandshakeState::Rejected);

        // Backend-approved ticket admits and Welcomes.
        let (h, evs) = login_after_hello(6, &secure, &good_response, url_id.clone());
        assert_eq!(h.state, HandshakeState::AwaitingJoin);
        assert!(evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));

        // No backend loaded: fail-closed deny even for a well-formed ticket.
        let no_backend = HandshakeConfig {
            no_steam_auth: false,
            require_steam_ticket: true,
            ticket_verifier: None,
            ..Default::default()
        };
        let (h, _) = login_after_hello(7, &no_backend, &good_response, url_id.clone());
        assert_eq!(h.state, HandshakeState::Rejected);

        // Pending verdict parks without Welcome; stock Tick completion
        // approves (Welcome) or denies (InvalidAuthToken), and the 120 s
        // timeout kicks with "Timed Out Authenticating".
        let pending_cfg = HandshakeConfig {
            no_steam_auth: false,
            require_steam_ticket: true,
            ticket_verifier: Some(Arc::new(StaticVerifier { approved: None, pending: true })),
            ..Default::default()
        };
        let (mut h, evs) = login_after_hello(8, &pending_cfg, &good_response, url_id.clone());
        assert_eq!(h.state, HandshakeState::AwaitingAuth);
        assert!(!evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));
        h.auth_started_secs = Some(100.0);
        assert!(h.poll_auth_timeout(150.0).is_empty(), "within 120 s stock timeout");
        let evs = h.on_auth_verdict(&pending_cfg, true);
        assert_eq!(h.state, HandshakeState::AwaitingJoin);
        assert!(evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));

        let (mut h, _) = login_after_hello(9, &pending_cfg, &good_response, url_id.clone());
        let evs = h.on_auth_verdict(&pending_cfg, false);
        assert_eq!(h.state, HandshakeState::Rejected);
        assert!(evs.iter().any(|e| matches!(
            e,
            HandshakeEvent::SendControl(ControlMessage::Failure { error_msg })
                if error_msg == INVALID_AUTH_TOKEN
        )));

        let (mut h, _) = login_after_hello(10, &pending_cfg, &good_response, url_id.clone());
        h.auth_started_secs = Some(0.0);
        let evs = h.poll_auth_timeout(121.0);
        assert_eq!(h.state, HandshakeState::Rejected);
        assert!(evs.iter().any(|e| matches!(
            e,
            HandshakeEvent::SendControl(ControlMessage::Failure { error_msg })
                if error_msg == TIMED_OUT_AUTHENTICATING
        )));

        // Goldberg/rig mode: no ticket demanded, missing UniqueNetId
        // synthesizes the historical fallback ID.
        let goldberg = HandshakeConfig {
            no_steam_auth: true,
            require_steam_ticket: false,
            ..Default::default()
        };
        let (h, evs) = login_after_hello(11, &goldberg, "OK", UniqueNetIdRepl(None));
        assert_eq!(h.state, HandshakeState::AwaitingJoin, "Goldberg login must accept as before");
        assert!(evs.iter().any(|e| matches!(e, HandshakeEvent::SendControl(ControlMessage::Welcome { .. }))));
    }
}
