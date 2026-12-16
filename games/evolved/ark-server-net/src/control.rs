//! UE 4.5 / ARK Control Channel (`UControlChannel`, channel 0) messages and handshake state machine.
//!
//! Wire layouts verified against `ShooterGameServer.pdb`:
//! - `NMT_Hello (0)`: `FNetControlMessage<0>::Send` (`0x02430250`) -> `(u8 is_little_endian, FString extra, i32 local_net_ver, i32 build_id, FGuid mod_guid, u32 flags)`
//! - `NMT_Welcome (1)`: `FNetControlMessage<1>::Discard` (`0x024f7720`) -> `(FString map_name, FString game_mode)`
//! - `NMT_Upgrade (2)`: `FNetControlMessage<2>::Send` (`0x02430430`) -> `(i32 remote_net_ver, i32 build_id)`
//! - `NMT_Challenge (3)`: `FNetControlMessage<3>::Send` (`0x027465a0`) -> `(i32 challenge_value, FString challenge_string)`
//! - `NMT_Netspeed (4)`: `FNetControlMessage<4>::Send` (`0x02430650`) -> `(i32 netspeed)`
//! - `NMT_Login (5)`: `FNetControlMessage<5>::Discard` (`0x024f79b0`) -> `(FString client_response, FString request_url, FUniqueNetIdRepl unique_id, u8 flags)`
//! - `NMT_Failure (6)`: `FNetControlMessage<6>::Send` (`0x00c89770`) -> `(FString reason)`
//! - `NMT_Join (9)`: `FNetControlMessage<9>::Send` (`0x02614fe0`) -> `(u64 client_token)` (ARK extension over empty UE 4.5 Join)
//! - `NMT_NetGUIDAssign (18)`: `FNetControlMessage<18>::Receive` (`0x024f7880`) -> `(FNetworkGUID, FString path)`
//! - `NMT_GameSpecific (20)`: `FNetControlMessage<20>::Send` (`0x00c5bee0`) -> `(FString, u64, FGuid)`

use std::collections::BTreeMap;

use crate::bitstream::{BitError, BitReader, BitWriter};
use crate::packet::{Bunch, BunchHeader, ChannelType};

/// Control message type IDs (`NMT_*`).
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
    pub const SKIP: u8 = 12;
    pub const ABORT: u8 = 13;
    pub const PC_SWAP: u8 = 15;
    pub const ACTOR_CHANNEL_FAILURE: u8 = 16;
    pub const DEBUG_TEXT: u8 = 17;
    pub const NET_GUID_ASSIGN: u8 = 18;
    pub const SECURITY_VIOLATION: u8 = 19;
    pub const GAME_SPECIFIC: u8 = 20;
}

/// `FUniqueNetIdRepl` wire representation (`0x02613d50`: `i32 size`, and when `size > 0`, `FString` Steam64 ID).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UniqueNetIdRepl {
    pub id: String,
}

impl UniqueNetIdRepl {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }

    pub fn is_valid(&self) -> bool {
        !self.id.is_empty()
    }

    pub fn write_to(&self, w: &mut BitWriter) {
        if self.id.is_empty() {
            w.write_i32(0);
        } else {
            w.write_i32(self.id.len() as i32);
            w.write_fstring(&self.id);
        }
    }

    pub fn read_from(r: &mut BitReader<'_>) -> Result<Self, BitError> {
        let size = r.read_i32()?;
        if size <= 0 {
            return Ok(Self::default());
        }
        let id = r.read_fstring()?;
        Ok(Self { id })
    }
}

/// Decoded UE 4.5 / ARK control channel message (`NMT_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlMessage {
    Hello {
        is_little_endian: u8,
        extra: String,
        local_network_version: i32,
        build_id: i32,
        mod_guid: [u8; 16],
        flags: u32,
    },
    Welcome {
        map_name: String,
        game_mode: String,
    },
    Upgrade {
        remote_network_version: i32,
        build_id: i32,
    },
    Challenge {
        challenge_value: i32,
        challenge_string: String,
    },
    Netspeed {
        netspeed: i32,
    },
    Login {
        client_response: String,
        request_url: String,
        unique_id: UniqueNetIdRepl,
        flags: u8,
    },
    Failure {
        reason: String,
    },
    Join {
        client_token: u64,
    },
    JoinSplit {
        unique_id: UniqueNetIdRepl,
        request_url: String,
    },
    Skip {
        package_guid: [u8; 16],
    },
    Abort {
        package_guid: [u8; 16],
    },
    PcSwap {
        new_index: i32,
    },
    ActorChannelFailure {
        ch_index: i32,
    },
    DebugText {
        text: String,
    },
    NetGuidAssign {
        net_guid: u32,
        path: String,
    },
    SecurityViolation {
        code: u32,
    },
    GameSpecific {
        message: String,
        param: u64,
        guid: [u8; 16],
    },
}

impl ControlMessage {
    pub fn message_type(&self) -> u8 {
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
            Self::PcSwap { .. } => nmt::PC_SWAP,
            Self::ActorChannelFailure { .. } => nmt::ACTOR_CHANNEL_FAILURE,
            Self::DebugText { .. } => nmt::DEBUG_TEXT,
            Self::NetGuidAssign { .. } => nmt::NET_GUID_ASSIGN,
            Self::SecurityViolation { .. } => nmt::SECURITY_VIOLATION,
            Self::GameSpecific { .. } => nmt::GAME_SPECIFIC,
        }
    }

    /// Serializes this control message into a `BitWriter`.
    pub fn write_to(&self, w: &mut BitWriter) {
        w.write_u8(self.message_type());
        match self {
            Self::Hello { is_little_endian, extra, local_network_version, build_id, mod_guid, flags } => {
                w.write_u8(*is_little_endian);
                w.write_fstring(extra);
                w.write_i32(*local_network_version);
                w.write_i32(*build_id);
                w.write_guid(mod_guid);
                w.write_u32(*flags);
            }
            Self::Welcome { map_name, game_mode } => {
                w.write_fstring(map_name);
                w.write_fstring(game_mode);
            }
            Self::Upgrade { remote_network_version, build_id } => {
                w.write_i32(*remote_network_version);
                w.write_i32(*build_id);
            }
            Self::Challenge { challenge_value, challenge_string } => {
                w.write_i32(*challenge_value);
                w.write_fstring(challenge_string);
            }
            Self::Netspeed { netspeed } => w.write_i32(*netspeed),
            Self::Login { client_response, request_url, unique_id, flags } => {
                w.write_fstring(client_response);
                w.write_fstring(request_url);
                unique_id.write_to(w);
                w.write_u8(*flags);
            }
            Self::Failure { reason } => w.write_fstring(reason),
            Self::Join { client_token } => w.write_u64(*client_token),
            Self::JoinSplit { unique_id, request_url } => {
                unique_id.write_to(w);
                w.write_fstring(request_url);
            }
            Self::Skip { package_guid } | Self::Abort { package_guid } => w.write_guid(package_guid),
            Self::PcSwap { new_index } => w.write_i32(*new_index),
            Self::ActorChannelFailure { ch_index } => w.write_i32(*ch_index),
            Self::DebugText { text } => w.write_fstring(text),
            Self::NetGuidAssign { net_guid, path } => {
                w.write_u32(*net_guid);
                w.write_fstring(path);
            }
            Self::SecurityViolation { code } => w.write_u32(*code),
            Self::GameSpecific { message, param, guid } => {
                w.write_fstring(message);
                w.write_u64(*param);
                w.write_guid(guid);
            }
        }
    }

    /// Reads one control message from a channel 0 bunch reader.
    pub fn read_from(r: &mut BitReader<'_>) -> Result<Self, BitError> {
        let kind = r.read_u8()?;
        match kind {
            nmt::HELLO => Ok(Self::Hello {
                is_little_endian: r.read_u8()?,
                extra: r.read_fstring()?,
                local_network_version: r.read_i32()?,
                build_id: r.read_i32()?,
                mod_guid: r.read_guid()?,
                flags: r.read_u32()?,
            }),
            nmt::WELCOME => Ok(Self::Welcome { map_name: r.read_fstring()?, game_mode: r.read_fstring()? }),
            nmt::UPGRADE => Ok(Self::Upgrade { remote_network_version: r.read_i32()?, build_id: r.read_i32()? }),
            nmt::CHALLENGE => Ok(Self::Challenge { challenge_value: r.read_i32()?, challenge_string: r.read_fstring()? }),
            nmt::NETSPEED => Ok(Self::Netspeed { netspeed: r.read_i32()? }),
            nmt::LOGIN => Ok(Self::Login {
                client_response: r.read_fstring()?,
                request_url: r.read_fstring()?,
                unique_id: UniqueNetIdRepl::read_from(r)?,
                flags: r.read_u8()?,
            }),
            nmt::FAILURE => Ok(Self::Failure { reason: r.read_fstring()? }),
            nmt::JOIN => Ok(Self::Join { client_token: r.read_u64()? }),
            nmt::JOIN_SPLIT => Ok(Self::JoinSplit {
                unique_id: UniqueNetIdRepl::read_from(r)?,
                request_url: r.read_fstring()?,
            }),
            nmt::SKIP => Ok(Self::Skip { package_guid: r.read_guid()? }),
            nmt::ABORT => Ok(Self::Abort { package_guid: r.read_guid()? }),
            nmt::PC_SWAP => Ok(Self::PcSwap { new_index: r.read_i32()? }),
            nmt::ACTOR_CHANNEL_FAILURE => Ok(Self::ActorChannelFailure { ch_index: r.read_i32()? }),
            nmt::DEBUG_TEXT => Ok(Self::DebugText { text: r.read_fstring()? }),
            nmt::NET_GUID_ASSIGN => Ok(Self::NetGuidAssign { net_guid: r.read_u32()?, path: r.read_fstring()? }),
            nmt::SECURITY_VIOLATION => Ok(Self::SecurityViolation { code: r.read_u32()? }),
            nmt::GAME_SPECIFIC => Ok(Self::GameSpecific {
                message: r.read_fstring()?,
                param: r.read_u64()?,
                guid: r.read_guid()?,
            }),
            other => Err(BitError::InvalidData(format!("unknown NMT control message {other}"))),
        }
    }

    /// Wraps this control message in a reliable channel-0 [`Bunch`].
    pub fn to_bunch(&self, is_open: bool) -> Bunch {
        let mut w = BitWriter::new();
        self.write_to(&mut w);
        Bunch::from_writer(
            BunchHeader {
                ch_index: 0,
                ch_type: ChannelType::Control,
                ch_sequence: 0,
                is_open,
                is_close: false,
                is_dormant: false,
                is_reliable: true,
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: false,
                has_must_be_mapped_guids: false,
            },
            w,
        )
    }
}

/// Parses UE4 URL query options (`?Name=Bob?Password=secret?SpectatorOnly=0`) into key/value pairs.
pub fn parse_url_options(url: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for part in url.split('?').skip(1) {
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            out.insert(k.to_string(), v.to_string());
        } else {
            out.insert(part.to_string(), String::new());
        }
    }
    out
}

/// Server-side handshake configuration (version, map, game mode, mods, optional password).
#[derive(Clone, Debug)]
pub struct HandshakeConfig {
    pub network_version: i32,
    pub build_id: i32,
    pub map_name: String,
    pub game_mode: String,
    pub mod_ids: Vec<u64>,
    pub expected_mod_guid: Option<[u8; 16]>,
    pub server_password: Option<String>,
    pub min_netspeed: i32,
    pub max_netspeed: i32,
    pub challenge_secret: i32,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        Self {
            network_version: 358,
            build_id: 358_025,
            map_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            game_mode: "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C".into(),
            mod_ids: Vec::new(),
            expected_mod_guid: None,
            server_password: None,
            min_netspeed: 2_600,
            max_netspeed: 200_000,
            challenge_secret: 0x5A3C_19F1,
        }
    }
}

impl HandshakeConfig {
    /// Formats the Welcome `map_name` string with ARK's `?GameModIds=...` suffix when mods are active.
    pub fn welcome_map_url(&self) -> String {
        if self.mod_ids.is_empty() {
            self.map_name.clone()
        } else {
            let list: Vec<String> = self.mod_ids.iter().map(|m| m.to_string()).collect();
            format!("{}?GameModIds={}", self.map_name, list.join(","))
        }
    }
}

/// Handshake progression phase for one client connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeState {
    AwaitHello,
    AwaitLogin,
    AwaitJoin,
    Joined,
    Rejected(String),
}

/// Verified player session emitted when `NMT_Join` completes the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnPlayerRequest {
    pub steam_id: String,
    pub player_name: String,
    pub options: BTreeMap<String, String>,
    pub netspeed: i32,
    pub client_token: u64,
}

/// Actions produced by stepping [`ServerHandshake`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerHandshakeEvent {
    Send(ControlMessage),
    SetNetspeed(i32),
    SpawnPlayer(SpawnPlayerRequest),
    Disconnect(String),
}

/// Server-side UE 4.5 / ARK control handshake state machine:
/// `Hello -> Challenge -> Login -> Welcome -> Netspeed -> Join -> SpawnPlayer`.
#[derive(Clone, Debug)]
pub struct ServerHandshake {
    config: HandshakeConfig,
    state: HandshakeState,
    issued_challenge: i32,
    steam_id: String,
    player_name: String,
    options: BTreeMap<String, String>,
    netspeed: i32,
}

impl ServerHandshake {
    pub fn new(config: HandshakeConfig) -> Self {
        let netspeed = config.max_netspeed.min(100_000);
        Self {
            config,
            state: HandshakeState::AwaitHello,
            issued_challenge: 0,
            steam_id: String::new(),
            player_name: String::new(),
            options: BTreeMap::new(),
            netspeed,
        }
    }

    pub fn state(&self) -> &HandshakeState {
        &self.state
    }

    pub fn steam_id(&self) -> &str {
        &self.steam_id
    }

    pub fn player_name(&self) -> &str {
        &self.player_name
    }

    pub fn netspeed(&self) -> i32 {
        self.netspeed
    }

    /// Processes one incoming client [`ControlMessage`] and returns zero or more actions.
    pub fn on_message(&mut self, msg: ControlMessage) -> Vec<ServerHandshakeEvent> {
        if matches!(self.state, HandshakeState::Rejected(_)) {
            return Vec::new();
        }
        match msg {
            ControlMessage::Netspeed { netspeed } => {
                let clamped = netspeed.clamp(self.config.min_netspeed, self.config.max_netspeed);
                self.netspeed = clamped;
                vec![ServerHandshakeEvent::SetNetspeed(clamped)]
            }
            ControlMessage::Hello {
                local_network_version,
                build_id,
                mod_guid,
                ..
            } => {
                if self.state != HandshakeState::AwaitHello {
                    return self.reject("unexpected NMT_Hello");
                }
                if local_network_version != self.config.network_version || build_id != self.config.build_id {
                    self.state = HandshakeState::Rejected("version mismatch".into());
                    return vec![
                        ServerHandshakeEvent::Send(ControlMessage::Upgrade {
                            remote_network_version: self.config.network_version,
                            build_id: self.config.build_id,
                        }),
                        ServerHandshakeEvent::Disconnect("version mismatch".into()),
                    ];
                }
                if let Some(expected) = self.config.expected_mod_guid {
                    if mod_guid != expected {
                        return self.reject("ModVersionMismatch");
                    }
                }
                self.issued_challenge = self.config.challenge_secret ^ local_network_version;
                self.state = HandshakeState::AwaitLogin;
                vec![ServerHandshakeEvent::Send(ControlMessage::Challenge {
                    challenge_value: self.issued_challenge,
                    challenge_string: format!("ARKChallenge:{:08x}", self.issued_challenge as u32),
                })]
            }
            ControlMessage::Login {
                client_response,
                request_url,
                unique_id,
                ..
            } => {
                if self.state != HandshakeState::AwaitLogin {
                    return self.reject("unexpected NMT_Login");
                }
                let expected_resp = format!("ARKChallenge:{:08x}", self.issued_challenge as u32);
                if !client_response.is_empty() && client_response != expected_resp {
                    return self.reject("Invalid challenge response");
                }
                if !unique_id.is_valid() {
                    return self.reject("Invalid authentication token");
                }
                let opts = parse_url_options(&request_url);
                if let Some(req_pw) = &self.config.server_password {
                    let got_pw = opts
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("Password"))
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("");
                    if got_pw != req_pw {
                        return self.reject("Invalid Server Password");
                    }
                }
                self.steam_id = unique_id.id;
                self.player_name = opts
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("Name"))
                    .map(|(_, v)| v.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| format!("Survivor_{}", &self.steam_id[self.steam_id.len().saturating_sub(4)..]));
                self.options = opts;
                self.state = HandshakeState::AwaitJoin;
                vec![ServerHandshakeEvent::Send(ControlMessage::Welcome {
                    map_name: self.config.welcome_map_url(),
                    game_mode: self.config.game_mode.clone(),
                })]
            }
            ControlMessage::Join { client_token } => {
                if self.state != HandshakeState::AwaitJoin {
                    return self.reject("unexpected NMT_Join before Welcome");
                }
                self.state = HandshakeState::Joined;
                vec![ServerHandshakeEvent::SpawnPlayer(SpawnPlayerRequest {
                    steam_id: self.steam_id.clone(),
                    player_name: self.player_name.clone(),
                    options: self.options.clone(),
                    netspeed: self.netspeed,
                    client_token,
                })]
            }
            _ => Vec::new(),
        }
    }

    fn reject(&mut self, reason: &str) -> Vec<ServerHandshakeEvent> {
        self.state = HandshakeState::Rejected(reason.to_string());
        vec![
            ServerHandshakeEvent::Send(ControlMessage::Failure { reason: reason.to_string() }),
            ServerHandshakeEvent::Disconnect(reason.to_string()),
        ]
    }
}

/// Client-side handshake driver used for loopback verification and client simulation.
#[derive(Clone, Debug)]
pub struct ClientHandshake {
    pub network_version: i32,
    pub build_id: i32,
    pub mod_guid: [u8; 16],
    pub steam_id: String,
    pub player_name: String,
    pub password: Option<String>,
    pub netspeed: i32,
    pub state: HandshakeState,
    pub welcome_map: Option<String>,
    pub welcome_game_mode: Option<String>,
}

impl ClientHandshake {
    pub fn new(steam_id: impl Into<String>, player_name: impl Into<String>) -> Self {
        let defaults = HandshakeConfig::default();
        Self {
            network_version: defaults.network_version,
            build_id: defaults.build_id,
            mod_guid: [0u8; 16],
            steam_id: steam_id.into(),
            player_name: player_name.into(),
            password: None,
            netspeed: 100_000,
            state: HandshakeState::AwaitHello,
            welcome_map: None,
            welcome_game_mode: None,
        }
    }

    /// Builds the initial `NMT_Hello` message.
    pub fn start(&mut self) -> ControlMessage {
        self.state = HandshakeState::AwaitLogin;
        ControlMessage::Hello {
            is_little_endian: 1,
            extra: String::new(),
            local_network_version: self.network_version,
            build_id: self.build_id,
            mod_guid: self.mod_guid,
            flags: 0,
        }
    }

    /// Processes a server control message and returns client replies to send.
    pub fn on_server_message(&mut self, msg: ControlMessage) -> Vec<ControlMessage> {
        match msg {
            ControlMessage::Challenge { challenge_string, .. } => {
                let mut url = format!("/Game/Maps/TheIsland?Name={}", self.player_name);
                if let Some(pw) = &self.password {
                    url.push_str(&format!("?Password={pw}"));
                }
                vec![ControlMessage::Login {
                    client_response: challenge_string,
                    request_url: url,
                    unique_id: UniqueNetIdRepl::new(self.steam_id.clone()),
                    flags: 0,
                }]
            }
            ControlMessage::Welcome { map_name, game_mode } => {
                self.welcome_map = Some(map_name);
                self.welcome_game_mode = Some(game_mode);
                self.state = HandshakeState::Joined;
                vec![
                    ControlMessage::Netspeed { netspeed: self.netspeed },
                    ControlMessage::Join { client_token: 0x0102_0304_0506_0708 },
                ]
            }
            ControlMessage::Failure { reason } => {
                self.state = HandshakeState::Rejected(reason);
                Vec::new()
            }
            ControlMessage::Upgrade { remote_network_version, build_id } => {
                self.state = HandshakeState::Rejected(format!(
                    "upgrade required: server net={remote_network_version} build={build_id}"
                ));
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_control_messages_round_trip_wire_codec() {
        let msgs = vec![
            ControlMessage::Hello {
                is_little_endian: 1,
                extra: "token".into(),
                local_network_version: 358,
                build_id: 358025,
                mod_guid: [7u8; 16],
                flags: 3,
            },
            ControlMessage::Welcome {
                map_name: "/Game/Maps/TheIsland?GameModIds=731604991".into(),
                game_mode: "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C".into(),
            },
            ControlMessage::Upgrade { remote_network_version: 358, build_id: 358025 },
            ControlMessage::Challenge { challenge_value: 12345, challenge_string: "ARKChallenge:00003039".into() },
            ControlMessage::Netspeed { netspeed: 65_536 },
            ControlMessage::Login {
                client_response: "ARKChallenge:00003039".into(),
                request_url: "?Name=Jon?Password=pw".into(),
                unique_id: UniqueNetIdRepl::new("76561198000000001"),
                flags: 1,
            },
            ControlMessage::Failure { reason: "Server Full".into() },
            ControlMessage::Join { client_token: 0xfeed_face_cafe_babe },
            ControlMessage::NetGuidAssign { net_guid: 42, path: "/Game/PrimalEarth/Dinos/Dodo".into() },
            ControlMessage::GameSpecific { message: "arkmods".into(), param: 99, guid: [2u8; 16] },
        ];
        for m in msgs {
            let b = m.to_bunch(false);
            let mut r = b.reader().unwrap();
            let decoded = ControlMessage::read_from(&mut r).unwrap();
            assert_eq!(decoded, m);
            assert!(r.at_end());
        }
    }

    #[test]
    fn full_handshake_succeeds_and_spawns_player_controller() {
        let mut cfg = HandshakeConfig::default();
        cfg.server_password = Some("openark".into());
        cfg.mod_ids = vec![731604991, 2016338122];
        cfg.expected_mod_guid = Some([0xab; 16]);

        let mut server = ServerHandshake::new(cfg);
        let mut client = ClientHandshake::new("76561198012345678", "Jon");
        client.password = Some("openark".into());
        client.mod_guid = [0xab; 16];

        let hello = client.start();
        let mut spawn = None;
        let mut queue = vec![hello];
        while let Some(cmsg) = queue.pop() {
            for ev in server.on_message(cmsg) {
                match ev {
                    ServerHandshakeEvent::Send(smsg) => {
                        let replies = client.on_server_message(smsg);
                        for r in replies.into_iter().rev() {
                            queue.push(r);
                        }
                    }
                    ServerHandshakeEvent::SpawnPlayer(req) => spawn = Some(req),
                    ServerHandshakeEvent::Disconnect(why) => panic!("unexpected disconnect: {why}"),
                    ServerHandshakeEvent::SetNetspeed(_) => {}
                }
            }
        }
        assert_eq!(server.state(), &HandshakeState::Joined);
        assert_eq!(client.state, HandshakeState::Joined);
        let req = spawn.expect("expected SpawnPlayer");
        assert_eq!(req.steam_id, "76561198012345678");
        assert_eq!(req.player_name, "Jon");
        assert!(client.welcome_map.as_deref().unwrap().contains("GameModIds=731604991,2016338122"));
    }

    #[test]
    fn handshake_rejects_bad_version_mod_guid_and_password() {
        // Bad version -> NMT_Upgrade
        let mut s = ServerHandshake::new(HandshakeConfig::default());
        let mut c = ClientHandshake::new("76561198000000001", "Bob");
        c.build_id = 1;
        let evs = s.on_message(c.start());
        assert!(matches!(evs[0], ServerHandshakeEvent::Send(ControlMessage::Upgrade { .. })));

        // Bad mod GUID -> NMT_Failure("ModVersionMismatch")
        let mut cfg = HandshakeConfig::default();
        cfg.expected_mod_guid = Some([1u8; 16]);
        let mut s = ServerHandshake::new(cfg);
        let mut c = ClientHandshake::new("76561198000000001", "Bob");
        let evs = s.on_message(c.start());
        assert!(matches!(
            &evs[0],
            ServerHandshakeEvent::Send(ControlMessage::Failure { reason }) if reason == "ModVersionMismatch"
        ));

        // Bad password -> NMT_Failure("Invalid Server Password")
        let mut cfg = HandshakeConfig::default();
        cfg.server_password = Some("secret".into());
        let mut s = ServerHandshake::new(cfg);
        let mut c = ClientHandshake::new("76561198000000001", "Bob");
        c.password = Some("wrong".into());
        let evs = s.on_message(c.start());
        let ServerHandshakeEvent::Send(challenge) = evs[0].clone() else { panic!() };
        let login = c.on_server_message(challenge).pop().unwrap();
        let evs2 = s.on_message(login);
        assert!(matches!(
            &evs2[0],
            ServerHandshakeEvent::Send(ControlMessage::Failure { reason }) if reason == "Invalid Server Password"
        ));
    }
}
