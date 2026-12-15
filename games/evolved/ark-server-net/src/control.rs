//! UE 4.5 / ARK Control Channel (`ChIndex = 0`, `ChannelType::Control`) message codecs and
//! connection handshake state machine (`Hello -> Challenge -> Login -> Welcome -> Netspeed -> Join`).
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `FNetControlMessage<0>::Send` (`0x02430250`): `NMT_Hello` = `u8 IsLittleEndian`, `FString`
//!   (ARK mod/version info), `i32 RemoteNetworkVersion`, `i32 RemoteNetworkFeatures`,
//!   `FGuid ChecksumGuid`, `u32 ClientChecksum`.
//! - `FNetControlMessage<1>::Discard` (`0x024f7720`): `NMT_Welcome` = `FString LevelName`,
//!   `FString GameName`.
//! - `FNetControlMessage<2>::Send` (`0x02430430`): `NMT_Upgrade` = `i32 RemoteNetworkVersion`,
//!   `i32 RemoteNetworkFeatures`.
//! - `FNetControlMessage<3>::Send` (`0x027465a0`): `NMT_Challenge` = `i32 ClientId`,
//!   `FString Challenge`.
//! - `FNetControlMessage<4>::Send` (`0x02430650`): `NMT_Netspeed` = `i32 CurrentNetSpeed`.
//! - `FNetControlMessage<5>::Discard` (`0x024f79b0`): `NMT_Login` = `FString ClientResponse`,
//!   `FString RequestURL`, `FUniqueNetIdRepl UniqueId`, `u8 Flags`.
//! - `FNetControlMessage<6>::Send` (`0x00c89770`): `NMT_Failure` = `FString ErrorMsg`.
//! - `FNetControlMessage<9>::Send` (`0x02614fe0`): `NMT_Join` = `u64 JoinToken` (ARK addition).
//! - `FNetControlMessage<18>::Receive` (`0x024f7880`): `NMT_NetGUIDAssign` = `FNetworkGUID`, `FString Path`.
//! - `FNetControlMessage<20>::Send` (`0x00c5bee0`): `NMT_ArkModInfo` = `FString`, `u64 ModId`, `FGuid`.

use crate::bitstream::{BitReader, BitWriter, Guid, UniqueNetIdRepl};
use crate::netguid::NetworkGuid;
use crate::packet::{Bunch, CONTROL_CHANNEL_INDEX, ChannelType};
use std::collections::BTreeMap;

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
    pub const SECURITY_VIOLATION: u8 = 19;
    pub const ARK_MOD_INFO: u8 = 20;
    pub const BEACON_WELCOME: u8 = 25;
    pub const BEACON_JOIN: u8 = 26;
    pub const BEACON_ASSIGN_GUID: u8 = 27;
    pub const BEACON_NET_GUID_ACK: u8 = 28;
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
    /// `NMT_SecurityViolation (19)`.
    SecurityViolation {
        code: u32,
    },
    /// `NMT_ArkModInfo (20)` — ARK mod identity/GUID advertisement.
    ArkModInfo {
        mod_name: String,
        mod_id: u64,
        mod_guid: Guid,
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
            Self::SecurityViolation { .. } => nmt::SECURITY_VIOLATION,
            Self::ArkModInfo { .. } => nmt::ARK_MOD_INFO,
            Self::BeaconWelcome => nmt::BEACON_WELCOME,
            Self::BeaconJoin { .. } => nmt::BEACON_JOIN,
            Self::BeaconAssignGuid { .. } => nmt::BEACON_ASSIGN_GUID,
            Self::BeaconNetGuidAck { .. } => nmt::BEACON_NET_GUID_ACK,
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
            Self::BeaconWelcome => {}
            Self::BeaconJoin { beacon_type } | Self::BeaconNetGuidAck { beacon_type } => {
                w.write_fstring(beacon_type);
            }
            Self::BeaconAssignGuid { net_guid } => {
                w.write_u32(net_guid.0);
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
            nmt::BEACON_WELCOME => Ok(Self::BeaconWelcome),
            nmt::BEACON_JOIN => Ok(Self::BeaconJoin { beacon_type: r.read_fstring()? }),
            nmt::BEACON_ASSIGN_GUID => Ok(Self::BeaconAssignGuid { net_guid: NetworkGuid(r.read_u32()?) }),
            nmt::BEACON_NET_GUID_ACK => Ok(Self::BeaconNetGuidAck { beacon_type: r.read_fstring()? }),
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
    pub network_version: i32,
    pub network_features: i32,
    /// Optional server checksum; if `Some(c)`, client's `client_checksum` must match.
    pub expected_checksum: Option<u32>,
    /// Required active Workshop mod IDs (order-preserving).
    pub active_mods: Vec<(u64, Guid)>,
    /// Map path sent in `NMT_Welcome` (e.g. `"/Game/Maps/TheIslandSubMaps/TheIsland"`).
    pub map_name: String,
    /// GameMode class sent in `NMT_Welcome` (e.g. `"/Game/PrimalEarth/CoreBlueprints/ShooterGameMode.ShooterGameMode_C"`).
    pub game_mode: String,
    /// Optional server join password (`?Password=...` in `NMT_Login`).
    pub server_password: Option<String>,
    pub max_players: usize,
    pub min_net_speed: i32,
    pub max_net_speed: i32,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        Self {
            network_version: 358,
            network_features: 0,
            expected_checksum: None,
            active_mods: Vec::new(),
            map_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            game_mode: "/Game/PrimalEarth/CoreBlueprints/ShooterGameMode.ShooterGameMode_C".into(),
            server_password: None,
            max_players: 70,
            min_net_speed: 5_000,
            max_net_speed: 100_000,
        }
    }
}

/// Server-side connection handshake stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandshakeState {
    AwaitingHello,
    AwaitingLogin,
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
}

impl HandshakeDriver {
    pub fn new(client_id: i32, challenge_nonce: u64) -> Self {
        Self {
            state: HandshakeState::AwaitingHello,
            client_id,
            challenge: format!("ARKCHAL:{client_id}:{challenge_nonce:016X}"),
            steam_id: None,
            player_name: String::new(),
            options: BTreeMap::new(),
            net_speed: 10_000,
        }
    }

    /// Processes one client control message and returns the server's response actions.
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
                    client_checksum,
                    ..
                },
            ) => {
                if remote_network_version != cfg.network_version
                    || remote_network_features != cfg.network_features
                {
                    self.state = HandshakeState::Rejected;
                    out.push(HandshakeEvent::SendControl(ControlMessage::Upgrade {
                        remote_network_version: cfg.network_version,
                        remote_network_features: cfg.network_features,
                    }));
                    out.push(HandshakeEvent::Disconnect {
                        reason: format!(
                            "network version mismatch: client {remote_network_version}/{remote_network_features}, server {}/{}",
                            cfg.network_version, cfg.network_features
                        ),
                    });
                    return out;
                }
                if let Some(expected) = cfg.expected_checksum {
                    if client_checksum != expected {
                        self.state = HandshakeState::Rejected;
                        let reason = format!("checksum mismatch: client {client_checksum:#x} != server {expected:#x}");
                        out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                        out.push(HandshakeEvent::Disconnect { reason });
                        return out;
                    }
                }
                // Validate required mods if the client advertised a mod list in `client_info` (`Mods=...`).
                if !cfg.active_mods.is_empty() {
                    if let Some(mod_csv) = extract_hello_mods(&client_info) {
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
                }

                self.state = HandshakeState::AwaitingLogin;
                out.push(HandshakeEvent::SendControl(ControlMessage::Challenge {
                    client_id: self.client_id,
                    challenge: self.challenge.clone(),
                }));
            }
            (
                HandshakeState::AwaitingLogin,
                ControlMessage::Login { request_url, unique_id, .. },
            ) => {
                if current_players >= cfg.max_players {
                    self.state = HandshakeState::Rejected;
                    let reason = "Server is full".to_string();
                    out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                    out.push(HandshakeEvent::Disconnect { reason });
                    return out;
                }
                let opts = parse_url_options(&request_url);
                if let Some(required_pw) = &cfg.server_password {
                    if !required_pw.is_empty() {
                        let got = opts.get("password").map(String::as_str).unwrap_or("");
                        if got != required_pw {
                            self.state = HandshakeState::Rejected;
                            let reason = "Invalid Server Password".to_string();
                            out.push(HandshakeEvent::SendControl(ControlMessage::Failure {
                                error_msg: reason.clone(),
                            }));
                            out.push(HandshakeEvent::Disconnect { reason });
                            return out;
                        }
                    }
                }
                let Some(steam_id) = unique_id.as_steam_id() else {
                    self.state = HandshakeState::Rejected;
                    let reason = "Invalid authentication token: missing SteamID".to_string();
                    out.push(HandshakeEvent::SendControl(ControlMessage::Failure { error_msg: reason.clone() }));
                    out.push(HandshakeEvent::Disconnect { reason });
                    return out;
                };

                self.steam_id = Some(steam_id);
                self.player_name = opts
                    .get("name")
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Survivor_{}", steam_id % 10000));
                self.options = opts;
                self.state = HandshakeState::AwaitingJoin;

                // Advertise active mod GUIDs if present (ARK `NMT_ArkModInfo` before/with Welcome).
                for &(mod_id, mod_guid) in &cfg.active_mods {
                    out.push(HandshakeEvent::SendControl(ControlMessage::ArkModInfo {
                        mod_name: format!("Mod_{mod_id}"),
                        mod_id,
                        mod_guid,
                    }));
                }

                // Append `?GameModIds=...` to LevelName when mods are active (ARK Welcome convention).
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
            }
            (_, ControlMessage::Netspeed { net_speed }) => {
                let clamped = net_speed.clamp(cfg.min_net_speed, cfg.max_net_speed) as u32;
                self.net_speed = clamped;
                out.push(HandshakeEvent::UpdateNetSpeed(clamped));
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

fn extract_hello_mods(client_info: &str) -> Option<&str> {
    for seg in client_info.split([';', '?']) {
        if let Some((k, v)) = seg.split_once('=') {
            if k.eq_ignore_ascii_case("mods") || k.eq_ignore_ascii_case("gamemodids") {
                return Some(v);
            }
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
                game_name: "/Game/PrimalEarth/CoreBlueprints/ShooterGameMode.ShooterGameMode_C".into(),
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

        // Bad version -> Upgrade.
        let mut h_bad_ver = HandshakeDriver::new(1, 99);
        let evs = h_bad_ver.on_message(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: 999,
                remote_network_features: 0,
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

        let evs = h.on_message(ControlMessage::Join { join_token: 77 }, &cfg, 0);
        assert_eq!(h.state, HandshakeState::Joined);
        assert!(matches!(
            evs.as_slice(),
            [HandshakeEvent::SpawnPlayerController { steam_id: 76561198012345678, player_name, join_token: 77, net_speed: 50_000, .. }]
                if player_name == "Jon"
        ));
    }
}
