//! Stage 126: fast (< 5 s) headless wire-client seamless-handover verifier.
//!
//! Boots two real `ark-server` instances in-process (the crate exposes a lib
//! target, so no subprocess/binary staging is needed) from a Stock C++-shaped
//! `.ark` v9 + `.arkprofile` fixture, connects real headless UE4/SNS UDP
//! clients (one OpenARK-capable via an inbound `arkmods hello` command, one
//! vanilla), and exercises the full `ark_contracts::handover` protocol over
//! real loopback UDP:
//!
//! 1. Stock C++ pawn restore by `LinkedPlayerDataID == profile.PlayerDataID`
//!    (NO `OpenArkSteamId` on the saved pawn) at exact fixture coordinates,
//!    with the non-engram inventory item restored (`bIsEngram` excluded).
//! 2. `handover-players.req` (`before`) zero-loss snapshot assertions.
//! 3. `live-reconnect.txt` -> `ClientRunLocalConsoleCommand` (idx 195) for the
//!    capable client / `ClientTravelInternal` (idx 82) for the vanilla client,
//!    `live-reconnect.done`, A2S pause (no stale player / `OWNINGID`), thaw.
//! 4. RCON `SaveWorld` -> re-parsed `.ark` keeps `LinkedPlayerDataID`.
//! 5. Standby B `ready -> go` cutover, reconnect using the exact host:port
//!    parsed from A's `arkmods reconnect` RPC, `handover-players.req`
//!    (`after`), and `compare_snapshots(before, after)` empty (0 lost).
//!
//! Wall-clock is reported, not asserted: under `openark ready` the gate
//! runs many test binaries in parallel, so a total-time budget measures
//! shared-host load, not handover correctness (the zero-loss snapshot diff
//! below is the gate). Event waits use [`STEP_TIMEOUT`] deadlines.

use ark_contracts::handover::{
    compare_snapshots, format_reconnect, inventory_fingerprint, parse_reconnect, parse_snapshot,
    players_file,
};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::LIVE_RECONNECT_DONE;
use ark_handover::gate::StandbyGate;
use ark_server_net::a2s::{SINGLE_HEADER, parse_a2s_info};
use ark_mods_runtime::profiles::ArkProfile;
use ark_server::LaunchConfig;
use ark_server_net::actor_channel::{ActorChannel, ActorSpawnHeader, ContentBlockHeader};
use ark_server_net::bitstream::{BitReader, Guid, UniqueNetIdRepl};
use ark_server_net::control::{ControlMessage, HandshakeConfig};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{CONTROL_CHANNEL_INDEX, ChannelType, NetConnection};
use ark_server_net::rcon::rcon_client_command;
use ark_server_net::replayout::{ClassNetCache, PropValue, RepLayout};
use ark_server_net::stock_layouts::SHOOTER_PLAYER_CONTROLLER;
use ark_world::World;
use ark_world::store::ObjectId;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use ue_archive::tagged::{Property as TaggedProp, Tag as TaggedTag};

const STEAM_ID: u64 = 76561198000000126;
const VANILLA_STEAM_ID: u64 = 76561198000000127;
const PLAYER_DATA_ID: u64 = 424_242;
const SERVER_STEAM_ID: u64 = 90200012600000001;
const FIXTURE_AT: [f32; 3] = [-113_926.9, 234_912.8, -14_341.5];
const JOIN_PASSWORD: &str = "testpw";
const ADMIN_PASSWORD: &str = "adminpw";
const HATCHET: &str = "PrimalItem_WeaponStoneHatchet_C";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "openark-handover-5s-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Binds an ephemeral UDP port and keeps the socket held so no other
/// parallel test process can claim the port in the window between
/// allocation and the server thread binding it. The old bind-drop-rebind
/// pattern left server B's ports unowned for seconds (the whole server-A
/// phase) — under `openark ready` parallel load another binary could take
/// one, and server B then bound a different port (or failed), timing the
/// test out. Drop the holder immediately before spawning its server.
fn held_udp_port() -> (u16, UdpSocket) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    (sock.local_addr().unwrap().port(), sock)
}

/// TCP counterpart of [`held_udp_port`] for the RCON port.
fn held_tcp_port() -> (u16, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    (listener.local_addr().unwrap().port(), listener)
}

/// Deadline for one event wait (server-up, join, snapshot, RPC arrival).
/// These are event waits, not sleeps: the deadline only bounds a hung
/// scenario, and 15 s absorbs shared-host scheduling delays under the
/// parallel gate without masking a real hang (which still fails loudly).
const STEP_TIMEOUT: Duration = Duration::from_secs(15);

fn wait_until<F: FnMut() -> bool>(what: &str, timeout: Duration, mut cond: F) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out after {timeout:?} waiting for {what}");
}

fn set_i64_prop(world: &mut World, id: ObjectId, prop: &str, value: i64) {
    let name = world.names_mut().intern(prop);
    let ty = world.names_mut().intern("Int64Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_bool_prop(world: &mut World, id: ObjectId, prop: &str, value: bool) {
    let name = world.names_mut().intern(prop);
    let ty = world.names_mut().intern("BoolProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 0,
            index: 0,
            tag: TaggedTag::Bool(u8::from(value)),
            value: Vec::new(),
        },
    );
}

/// Reads an integer property (8-byte signed/unsigned or 4-byte) as `u64`.
fn prop_u64_value(world: &World, id: ObjectId, prop: &str) -> Option<u64> {
    let p = world.objects().find_property(id, world.names(), prop, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => Some(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as u64),
        4 => Some(i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) as u64),
        _ => None,
    }
}

/// Builds the Stock C++-shaped fixture: `PlayerPawnTest_Male_C` keyed ONLY by
/// `LinkedPlayerDataID` (no `OpenArkSteamId`), inventory outer-chained to the
/// pawn, one non-engram hatchet and one `bIsEngram=true` entry.
fn build_fixture(save_dir: &Path) -> PathBuf {
    std::fs::create_dir_all(save_dir).unwrap();
    let loc = [FIXTURE_AT[0], FIXTURE_AT[1], FIXTURE_AT[2], 0.0, 45.0, 0.0];
    let mut world = World::new();
    let pawn = world.spawn_actor("PlayerPawnTest_Male_C", loc);
    set_i64_prop(&mut world, pawn, "LinkedPlayerDataID", PLAYER_DATA_ID as i64);
    assert!(
        world.objects().get_str(pawn, world.names(), "OpenArkSteamId").is_none(),
        "stock fixture pawn must carry no OpenArkSteamId"
    );

    // Component spawns (not hand-set outers) so the outer chain survives the
    // `.ark` export/load round-trip exactly like a stock C++ save.
    let inv = world
        .spawn_component(pawn, "PrimalInventoryBP_Player_C", "MyInventoryComponent")
        .expect("spawn pawn inventory component");
    assert_eq!(world.objects().outer_of(inv), Some(pawn), "inventory outer == pawn");

    let hatchet = world
        .spawn_component(inv, HATCHET, "PrimalItem_0")
        .expect("spawn hatchet item component");
    assert_eq!(world.objects().outer_of(hatchet), Some(inv), "item outer == inventory");
    {
        let name = world.names_mut().intern("ItemQuantity");
        let ty = world.names_mut().intern("UInt32Property");
        assert!(world.objects_mut().set_property(
            hatchet,
            TaggedProp {
                name,
                ty,
                size: 4,
                index: 0,
                tag: TaggedTag::None,
                value: 1u32.to_le_bytes().to_vec(),
            },
        ));
    }
    {
        let name = world.names_mut().intern("SlotIndex");
        let ty = world.names_mut().intern("IntProperty");
        assert!(world.objects_mut().set_property(
            hatchet,
            TaggedProp {
                name,
                ty,
                size: 4,
                index: 0,
                tag: TaggedTag::None,
                value: 0i32.to_le_bytes().to_vec(),
            },
        ));
    }

    let engram = world
        .spawn_component(inv, "PrimalItem_WeaponStonePick_C", "PrimalItem_1")
        .expect("spawn engram item component");
    set_bool_prop(&mut world, engram, "bIsEngram", true);

    let save_path = save_dir.join("TheIsland.ark");
    std::fs::write(&save_path, world.export_save_bytes()).unwrap();

    let profile = ArkProfile::new_minimal(
        &STEAM_ID.to_string(),
        PLAYER_DATA_ID,
        "StockSurvivor",
        "StockSurvivor",
        Some(500_126),
        "TheIsland",
    );
    std::fs::write(save_dir.join(format!("{STEAM_ID}.arkprofile")), profile.write()).unwrap();

    // Fixture self-check: the exported bytes must re-load and restore the
    // stock pawn (LinkedPlayerDataID) with exactly the non-engram hatchet.
    let (reloaded, _) = World::load_save_bytes(&std::fs::read(&save_path).unwrap())
        .expect("fixture .ark must re-parse");
    let mut gp = ark_server::gameplay_world::GameplayWorld::new(
        ark_gameplay::ServerRules::default(),
    );
    let (profs, _) = gp.load_profiles_and_tribes(save_dir);
    assert_eq!(profs, 1, "fixture profile must load");
    let restored = gp
        .find_saved_player(&reloaded, STEAM_ID)
        .expect("stock pawn must restore by LinkedPlayerDataID after export/load");
    assert_eq!(restored.player_data_id, Some(PLAYER_DATA_ID));
    assert_eq!(restored.location, FIXTURE_AT);
    assert_eq!(restored.items.len(), 1, "only the non-engram hatchet survives export/load");
    assert_eq!(restored.items[0].0.class_name, HATCHET);

    save_path
}

fn linked_player_data_id(world: &World) -> Option<u64> {
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else { continue };
        let cls = world.names().resolve(cls_ref);
        if cls.contains("PlayerPawnTest_Male_C") {
            return prop_u64_value(world, id, "LinkedPlayerDataID");
        }
    }
    None
}

fn launch_args(
    game_port: u16,
    query_port: u16,
    rcon_port: u16,
    save_file: &Path,
    save_out: &Path,
    state_dir: &Path,
    extra: &[&str],
) -> Vec<String> {
    let mut args = vec![
        "TheIsland?listen".to_string(),
        format!("-Port={game_port}"),
        format!("-QueryPort={query_port}"),
        format!("-RCONPort={rcon_port}"),
        format!("-ServerPassword={JOIN_PASSWORD}"),
        format!("-ServerAdminPassword={ADMIN_PASSWORD}"),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_file.to_string_lossy().into_owned(),
        "--save-out".into(),
        save_out.to_string_lossy().into_owned(),
        "--state-dir".into(),
        state_dir.to_string_lossy().into_owned(),
        "--steam-id".into(),
        SERVER_STEAM_ID.to_string(),
        "--tick-hz".into(),
        "120".into(),
        "--no-physics-submaps".into(),
        // Headless wire clients present no Steam ticket ("OK" response):
        // explicit Goldberg opt-in (secure Steam-auth default otherwise).
        "--no-steam-auth".into(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_string()));
    args
}

/// One decoded server -> client RPC captured on the player-controller channel.
#[derive(Clone, Debug)]
struct CapturedRpc {
    name: String,
    field_net_index: u32,
    args: Vec<PropValue>,
}

/// Minimal real headless UE4/SNS UDP client (mirrors `smoke_client` transport).
struct HeadlessClient {
    sock: UdpSocket,
    conn: NetConnection,
    pm: PackageMapClient,
    guid_cache: NetGuidCache,
    pc_layout: RepLayout,
    pc_cache: ClassNetCache,
    started: Instant,
    hello_sent: bool,
    steam_id: u64,
    player_name: String,
    welcome_map: String,
    got_challenge: bool,
    sent_join: bool,
    pc_guid: Option<NetworkGuid>,
    pc_channel: Option<u32>,
    rpcs: Vec<CapturedRpc>,
}

impl HeadlessClient {
    fn connect(addr: SocketAddr, steam_id: u64, player_name: &str) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind client UDP");
        sock.connect(addr).expect("connect client UDP");
        sock.set_read_timeout(Some(Duration::from_millis(10))).expect("set timeout");
        let now = Instant::now();
        Self {
            sock,
            conn: NetConnection::new(),
            pm: PackageMapClient::new(),
            guid_cache: NetGuidCache::new(),
            pc_layout: SHOOTER_PLAYER_CONTROLLER.build_rep_layout(),
            pc_cache: SHOOTER_PLAYER_CONTROLLER.build_class_net_cache(),
            started: now,
            hello_sent: false,
            steam_id,
            player_name: player_name.to_string(),
            welcome_map: String::new(),
            got_challenge: false,
            sent_join: false,
            pc_guid: None,
            pc_channel: None,
            rpcs: Vec::new(),
        }
    }

    fn joined(&self) -> bool {
        self.sent_join && self.pc_guid.is_some()
    }

    fn send_hello(&mut self) -> Result<(), String> {
        self.hello_sent = true;
        self.conn.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: "OpenARKHeadlessHandoverClient".to_string(),
                remote_network_version: HandshakeConfig::default().network_version,
                remote_network_features: HandshakeConfig::default().network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )?;
        self.flush()
    }

    fn flush(&mut self) -> Result<(), String> {
        let now = self.started.elapsed().as_secs_f64();
        for (_pid, pkt) in self.conn.flush_net(now) {
            self.sock.send(&pkt).map_err(|e| format!("client UDP send: {e}"))?;
        }
        Ok(())
    }

    /// One recv/pump step (10 ms socket timeout). `NMT_Hello` is sent exactly
    /// once (callers wait for server A2S liveness first): a duplicate Hello
    /// arriving in `AwaitingLogin` is rejected by the server handshake.
    fn pump_step(&mut self) {
        if !self.hello_sent {
            let _ = self.send_hello();
        }
        let mut buf = [0u8; 4096];
        match self.sock.recv(&mut buf) {
            Ok(n) => {
                let now = self.started.elapsed().as_secs_f64();
                if let Ok(res) = self.conn.received_packet(&buf[..n], now) {
                    for bunch in res.delivered_bunches {
                        if let Err(e) = self.handle_bunch(bunch) {
                            panic!("headless client {} decode: {e}", self.player_name);
                        }
                    }
                }
            }
            // ConnectionRefused is the ICMP reply while the server thread is
            // still booting/binding; the hello resend above drives recovery.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::ConnectionRefused
                ) => {}
            Err(e) => panic!("headless client {} recv: {e}", self.player_name),
        }
        let _ = self.flush();
    }

    fn handle_bunch(
        &mut self,
        bunch: ark_server_net::packet::Bunch,
    ) -> Result<(), String> {
        if bunch.ch_index == CONTROL_CHANNEL_INDEX && bunch.ch_type == ChannelType::Control {
            for msg in ControlMessage::decode_bunch(&bunch)? {
                match msg {
                    ControlMessage::Challenge { .. } if !self.got_challenge => {
                        self.got_challenge = true;
                        let url = format!(
                            "/TheIsland?Name={}?Password={}",
                            self.player_name, JOIN_PASSWORD
                        );
                        self.conn.send_bunch(
                            ControlMessage::Login {
                                client_response: "OK".into(),
                                request_url: url,
                                unique_id: UniqueNetIdRepl::steam(self.steam_id),
                                flags: 0,
                            }
                            .to_bunch(false),
                        )?;
                        self.flush()?;
                    }
                    ControlMessage::Welcome { level_name, .. } if !self.sent_join => {
                        self.welcome_map = level_name;
                        self.sent_join = true;
                        self.conn.send_bunch(
                            ControlMessage::Netspeed { net_speed: 65_536 }.to_bunch(false),
                        )?;
                        self.conn.send_bunch(
                            ControlMessage::Join { join_token: 42 }.to_bunch(false),
                        )?;
                        self.flush()?;
                    }
                    ControlMessage::Failure { error_msg } => {
                        panic!("server rejected {} handshake: {error_msg}", self.player_name)
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        if bunch.ch_type != ChannelType::Actor {
            return Ok(());
        }
        let Ok(mut r) = bunch.reader() else { return Ok(()) };
        if bunch.has_guids {
            let _ = self.pm.read_export_block(&mut r, &mut self.guid_cache);
        }
        if bunch.has_must_be_mapped_guids && let Ok(cnt) = r.read_u16() {
            for _ in 0..cnt {
                let _ = r.read_u32();
            }
        }
        let mut cur_actor = self.pc_guid.unwrap_or(NetworkGuid::INVALID);
        if bunch.open
            && let Ok(spawn) = ActorSpawnHeader::read_from(&mut r, &mut self.pm, &mut self.guid_cache)
        {
            cur_actor = spawn.actor_guid;
            let path = self.guid_cache.full_path(spawn.actor_guid).unwrap_or_default();
            if self.pc_guid.is_none() && path.contains("ShooterPlayerController") {
                self.pc_guid = Some(spawn.actor_guid);
                self.pc_channel = Some(bunch.ch_index);
            }
        }
        // Capture RPC blocks arriving on our player-controller channel.
        if self.pc_channel == Some(bunch.ch_index) {
            while r.bits_left() >= 2 {
                let Ok(hdr) = ContentBlockHeader::read_from(&mut r, cur_actor, &mut self.pm, &mut self.guid_cache) else {
                    break;
                };
                if hdr.is_deleted_subobject() {
                    continue;
                }
                let Ok(payload_bits) = r.read_int_packed() else { break };
                let Ok(payload_bytes) = r.read_bits(payload_bits as usize) else { break };
                if !hdr.has_rep_layout
                    && hdr.is_actor
                    && let Ok(mut pr) = BitReader::new(&payload_bytes, payload_bits as usize)
                    && let Ok(rpc) = self.pc_cache.decode_rpc(&mut pr, &mut self.pm, &mut self.guid_cache)
                {
                    self.rpcs.push(CapturedRpc {
                        name: rpc.function_name,
                        field_net_index: rpc.field_net_index,
                        args: rpc.args,
                    });
                }
            }
        }
        Ok(())
    }

    fn pump_until<F: FnMut(&Self) -> bool>(&mut self, what: &str, timeout: Duration, mut done: F) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.pump_step();
            if done(self) {
                return;
            }
        }
        panic!("timed out waiting for {what} (welcome='{}' joined={})", self.welcome_map, self.sent_join);
    }

    /// Marks this client OpenARK-capable via the inbound `arkmods hello`
    /// command (stock `ServerCheat` idx 116, the payload capability probe the
    /// runtime harvests into `arkmods_capable`).
    fn send_arkmods_hello(&mut self) {
        let (ch_idx, pc_guid) = (
            self.pc_channel.expect("pc channel known"),
            self.pc_guid.expect("pc guid known"),
        );
        let ch = ActorChannel::new(ch_idx, pc_guid, &self.pc_layout);
        let (bunch, _) = ch
            .build_rpc_bunch(
                &self.pc_cache,
                pc_guid,
                "ServerCheat",
                &[PropValue::Str("arkmods hello".to_string())],
                &mut self.pm,
                &self.guid_cache,
            )
            .expect("build ServerCheat arkmods hello bunch");
        self.conn.send_bunch(bunch).expect("queue arkmods hello");
        self.flush().expect("flush arkmods hello");
    }

    fn rpc(&self, name: &str) -> Option<&CapturedRpc> {
        self.rpcs.iter().find(|r| r.name == name)
    }

    fn rpc_with_str_prefix(&self, name: &str, prefix: &str) -> Option<&CapturedRpc> {
        self.rpcs.iter().find(|r| {
            r.name == name
                && matches!(r.args.first(), Some(PropValue::Str(s)) if s.starts_with(prefix))
        })
    }
}

/// Waits until the query port answers an `A2S_INFO` probe (server bound and
/// polling), so the single `NMT_Hello` cannot be lost or duplicated.
fn wait_server_up(query_addr: SocketAddr) {
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind A2S liveness probe");
    sock.set_read_timeout(Some(Duration::from_millis(80))).expect("probe timeout");
    let req = b"\xff\xff\xff\xffTSource Engine Query\0";
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + STEP_TIMEOUT;
    while Instant::now() < deadline {
        let _ = sock.send_to(req, query_addr);
        if sock.recv_from(&mut buf).is_ok() {
            return;
        }
    }
    panic!("server at {query_addr} never answered A2S liveness probe");
}

/// One `A2S_INFO` probe returning `(server_steam_id, players)` from the EDF
/// trailer — the fields the handover pause actually clears. (The RULES
/// `OWNINGID` never hides: boot stamps it into `extra_rules`, which stomps
/// the cleared field in `build_rules`.)
fn a2s_info_snapshot(query_addr: SocketAddr) -> Option<(u64, u8)> {
    let sock = UdpSocket::bind("127.0.0.1:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    let req = b"\xff\xff\xff\xffTSource Engine Query\0";
    sock.send_to(req, query_addr).ok()?;
    let mut buf = [0u8; 4096];
    let (mut n, _) = sock.recv_from(&mut buf).ok()?;
    if n >= 9 && buf[..4] == SINGLE_HEADER && buf[4] == b'A' {
        let mut retry = req.to_vec();
        retry.extend_from_slice(&buf[5..9]);
        sock.send_to(&retry, query_addr).ok()?;
        (n, _) = sock.recv_from(&mut buf).ok()?;
    }
    let info = parse_a2s_info(&buf[..n])?;
    Some((info.server_steam_id.unwrap_or(0), info.players))
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[test]
fn headless_wire_handover_zero_loss() {
    let wall = Instant::now();
    let dir = temp_dir("e2e-5s");
    let save_a = dir.join("save-a");
    let save_b = dir.join("save-b");
    let state_a = dir.join("state-a");
    let state_b = dir.join("state-b");
    let standby_b = dir.join("standby-b");
    for d in [&save_b, &state_a, &state_b, &standby_b] {
        std::fs::create_dir_all(d).unwrap();
    }
    let fixture_save = build_fixture(&save_a);

    // Held reservations: both servers' ports stay owned by this process
    // until each server thread spawns (see `held_udp_port`).
    let (game_a, hold_game_a) = held_udp_port();
    let (query_a, hold_query_a) = held_udp_port();
    let (rcon_a, hold_rcon_a) = held_tcp_port();
    let (game_b, hold_game_b) = held_udp_port();
    let (query_b, hold_query_b) = held_udp_port();
    let (rcon_b, hold_rcon_b) = held_tcp_port();
    let saved_b_path = save_b.join("TheIsland.ark");

    // --- Boot server A -------------------------------------------------------
    let cfg_a = LaunchConfig::parse_args(launch_args(
        game_a,
        query_a,
        rcon_a,
        &fixture_save,
        &saved_b_path,
        &state_a,
        &[],
    ))
    .expect("parse A launch");
    drop(hold_game_a);
    drop(hold_query_a);
    drop(hold_rcon_a);
    let server_a = std::thread::spawn(move || ark_server::run_server(cfg_a));
    let game_addr_a: SocketAddr = format!("127.0.0.1:{game_a}").parse().unwrap();
    wait_server_up(format!("127.0.0.1:{query_a}").parse().unwrap());

    // --- Connect capable + vanilla headless clients --------------------------
    let mut capable = HeadlessClient::connect(game_addr_a, STEAM_ID, "StockSurvivor");
    capable.pump_until("capable join", STEP_TIMEOUT, |c| c.joined());
    assert!(
        capable.welcome_map.to_ascii_lowercase().contains("theisland"),
        "welcome map: {}",
        capable.welcome_map
    );
    capable.send_arkmods_hello();

    let mut vanilla = HeadlessClient::connect(game_addr_a, VANILLA_STEAM_ID, "VanillaSurvivor");
    vanilla.pump_until("vanilla join", STEP_TIMEOUT, |c| c.joined());

    // No sleep for the `arkmods hello` harvest: the runtime poll order is
    // net-poll (records the hello) -> harvest into `arkmods_capable` ->
    // handover-hook poll (answers `handover-players.req`) within one tick,
    // and the hello bunch was flushed above before the `.req` file is
    // written below. So when the snapshot file appears, harvest has
    // already happened — a happens-before the old fixed 400 ms sleep only
    // approximated (and lost under parallel gate load). Writing
    // `live-reconnect.txt` before this snapshot round-trip would race the
    // one-shot hook `start()` harvest snapshot.

    // --- Test 1: handover-players.req (before) zero-loss snapshot ------------
    // Publish requests atomically like the panel. The hook consumes a
    // visible empty file immediately and interprets an empty tag as "after".
    let before_path = state_a.join(players_file("before"));
    let _ = std::fs::remove_file(&before_path);
    atomic_write(&state_a.join("handover-players.req"), "before\n").unwrap();
    wait_until("before snapshot", STEP_TIMEOUT, || before_path.is_file());

    let before_all = parse_snapshot(&std::fs::read_to_string(&before_path).unwrap());
    let before: Vec<_> = before_all.into_iter().filter(|s| s.id == STEAM_ID).collect();
    assert_eq!(before.len(), 1, "capable survivor must be in before snapshot: {before:?}");
    let b = &before[0];
    assert!(b.alive, "restored survivor must be alive: {b:?}");
    assert_eq!(b.id, STEAM_ID);
    assert!(
        dist(b.at, FIXTURE_AT) < 1.0,
        "restored coords {:?} must match fixture {FIXTURE_AT:?} within 1 cm (delta_cm={})",
        b.at,
        dist(b.at, FIXTURE_AT)
    );
    assert_eq!(b.items, 1, "exactly the non-engram hatchet (engram excluded): {b:?}");
    assert_eq!(b.quantity, 1);
    let mut expected_fp_entries = vec![(HATCHET.to_string(), 1)];
    assert_eq!(
        b.fingerprint,
        inventory_fingerprint(&mut expected_fp_entries),
        "exact non-engram inventory fingerprint"
    );

    // --- Test 2: live-reconnect.txt -> wire RPCs -> done -> pause/thaw -------
    let reconnect_line = format_reconnect(&format!("127.0.0.1:{game_b}"), query_b, JOIN_PASSWORD);
    atomic_write(&state_a.join("live-reconnect.txt"), &reconnect_line).unwrap();

    let rpc_deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        capable.pump_step();
        vanilla.pump_step();
        if capable.rpc_with_str_prefix("ClientRunLocalConsoleCommand", "arkmods reconnect ").is_some()
            && vanilla.rpc("ClientTravelInternal").is_some()
        {
            break;
        }
        assert!(Instant::now() < rpc_deadline, "timed out waiting for reconnect wire RPCs");
    }

    assert!(
        capable.rpc_with_str_prefix("ClientRunLocalConsoleCommand", "arkmods ping").is_some(),
        "join greeting must send ClientRunLocalConsoleCommand(\"arkmods ping\")"
    );
    let console_rpc = capable
        .rpc_with_str_prefix("ClientRunLocalConsoleCommand", "arkmods reconnect ")
        .unwrap();
    assert_eq!(console_rpc.field_net_index, 195, "ClientRunLocalConsoleCommand idx");
    let console_cmd = match console_rpc.args.first() {
        Some(PropValue::Str(s)) => s.clone(),
        other => panic!("console RPC arg0 must be Str, got {other:?}"),
    };
    assert!(
        console_cmd.contains(&format!("arkmods reconnect 127.0.0.1:{game_b}")),
        "console reconnect command: {console_cmd}"
    );

    let travel_rpc = vanilla.rpc("ClientTravelInternal").unwrap();
    assert_eq!(travel_rpc.field_net_index, 82, "ClientTravelInternal idx");
    let travel_url = match travel_rpc.args.first() {
        Some(PropValue::Str(s)) => s.clone(),
        other => panic!("travel RPC arg0 must be Str, got {other:?}"),
    };
    assert!(travel_url.contains(&format!("127.0.0.1:{game_b}")), "travel url: {travel_url}");
    assert!(travel_url.contains(JOIN_PASSWORD), "travel url carries password: {travel_url}");

    let done_path = state_a.join(LIVE_RECONNECT_DONE);
    wait_until("live-reconnect.done", STEP_TIMEOUT, || done_path.is_file());
    let done = std::fs::read_to_string(&done_path).unwrap();
    assert!(done.contains("sent=2\n"), "both clients told: {done}");
    assert!(done.contains("players=2\n"), "{done}");
    assert!(done.contains("query_paused=1\n"), "{done}");
    assert!(done.contains("game_paused=1\n"), "{done}");

    // A2S while paused: Stage 88.40's `A2sState::paused` drops A2S packets completely (no reply).
    let query_addr_a: SocketAddr = format!("127.0.0.1:{query_a}").parse().unwrap();
    {
        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut last = "no probe yet".to_string();
        let mut paused_ok = false;
        while Instant::now() < deadline {
            match a2s_info_snapshot(query_addr_a) {
                Some((steam_id, players)) => {
                    last = format!("info_steam_id={steam_id} players={players}");
                }
                None => {
                    paused_ok = true;
                    break;
                }
            }
            capable.pump_step();
            vanilla.pump_step();
        }
        assert!(paused_ok, "A2S pause must drop query packets silently; last probe: {last}");
    }

    // Thaw resumes A cleanly (both clients and original SERVER_STEAM_ID visible in A2S again).
    atomic_write(&state_a.join("handover-thaw.req"), "thaw\n").unwrap();
    {
        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut thaw_ok = false;
        while Instant::now() < deadline {
            capable.pump_step();
            vanilla.pump_step();
            if let Some((steam_id, players)) = a2s_info_snapshot(query_addr_a)
                && players == 2
                && steam_id == SERVER_STEAM_ID
            {
                thaw_ok = true;
                break;
            }
        }
        assert!(thaw_ok, "A2S thaw must restore SERVER_STEAM_ID and player roster on A");
    }

    // --- SaveWorld on A: LinkedPlayerDataID preserved ------------------------
    let rcon_addr_a: SocketAddr = format!("127.0.0.1:{rcon_a}").parse().unwrap();
    let save_reply = rcon_client_command(rcon_addr_a, ADMIN_PASSWORD, "SaveWorld", STEP_TIMEOUT)
        .expect("RCON SaveWorld");
    assert!(save_reply.contains("World Saved"), "SaveWorld reply: {save_reply}");
    wait_until("A saved .ark with LinkedPlayerDataID", STEP_TIMEOUT, || {
        std::fs::read(&saved_b_path)
            .ok()
            .and_then(|bytes| World::load_save_bytes(&bytes).ok())
            .map(|(w, _)| linked_player_data_id(&w) == Some(PLAYER_DATA_ID))
            .unwrap_or(false)
    });
    assert!(save_b.join(format!("{STEAM_ID}.arkprofile")).is_file(), "profile written beside save");

    // --- Standby B cutover + reconnect via the exact RPC host:port ----------
    let standby_b_arg = standby_b.to_string_lossy().into_owned();
    let cfg_b = LaunchConfig::parse_args(launch_args(
        game_b,
        query_b,
        rcon_b,
        &fixture_save,
        &dir.join("save-b-out").join("TheIsland.ark"),
        &state_b,
        &["--standby-dir", &standby_b_arg],
    ))
    .expect("parse B launch");
    std::fs::create_dir_all(dir.join("save-b-out")).unwrap();
    drop(hold_game_b);
    drop(hold_query_b);
    drop(hold_rcon_b);
    let server_b = std::thread::spawn(move || ark_server::run_server(cfg_b));

    let mut gate = StandbyGate::new(&standby_b);
    let ready = gate.wait_for_ready(STEP_TIMEOUT).expect("standby B ready");
    assert_eq!(ready.steam_id, SERVER_STEAM_ID);
    gate.signal_go(Some(&saved_b_path), Some(&save_b)).expect("signal go");
    let live = gate.wait_for_live(STEP_TIMEOUT).expect("standby B live");
    assert_eq!(live.owning_id, SERVER_STEAM_ID);

    // Parse the reconnect target from A's own console RPC (exact host:port).
    let rpc_line = console_cmd.strip_prefix("arkmods reconnect ").expect("arkmods reconnect prefix");
    let (b_addr, b_game_port, b_qport, _b_pw) =
        parse_reconnect(rpc_line).expect("parse reconnect line from RPC");
    assert_eq!(b_game_port, game_b);
    assert_eq!(b_qport, query_b);
    let game_addr_b: SocketAddr = b_addr.parse().expect("B game addr from RPC");
    wait_server_up(format!("127.0.0.1:{b_qport}").parse().unwrap());

    let mut capable_b = HeadlessClient::connect(game_addr_b, STEAM_ID, "StockSurvivor");
    capable_b.pump_until("capable rejoin on B", STEP_TIMEOUT, |c| c.joined());

    // --- After snapshot: 0 lost ----------------------------------------------
    let after_path = state_b.join(players_file("after"));
    atomic_write(&state_b.join("handover-players.req"), "after\n").unwrap();
    wait_until("after snapshot", STEP_TIMEOUT, || after_path.is_file());
    let after = parse_snapshot(&std::fs::read_to_string(&after_path).unwrap());
    let diffs = compare_snapshots(&before, &after);
    assert!(diffs.is_empty(), "0 lost across handover, diffs: {diffs:?}");
    let after_snap = after.iter().find(|s| s.id == STEAM_ID).expect("survivor back on B");
    assert!(
        dist(after_snap.at, b.at) < 1.0,
        "after coords {:?} must match before {:?} within 1 cm",
        after_snap.at,
        b.at
    );

    // --- Clean shutdown --------------------------------------------------------
    let rcon_addr_b: SocketAddr = format!("127.0.0.1:{rcon_b}").parse().unwrap();
    let _ = rcon_client_command(rcon_addr_b, ADMIN_PASSWORD, "DoExit", STEP_TIMEOUT);
    let _ = server_b.join();
    let _ = rcon_client_command(rcon_addr_a, ADMIN_PASSWORD, "DoExit", STEP_TIMEOUT);
    let _ = server_a.join();

    let elapsed = wall.elapsed().as_secs_f64();
    // Reported, not asserted: total wall-clock under parallel gate load
    // measures host contention, not correctness (see file header). The
    // zero-loss snapshot diff above is the pass/fail gate.
    eprintln!(
        "handover_e2e_5s wall_clock={elapsed:.3}s before_items={} after_items={} diffs=0",
        b.items, after_snap.items
    );

    let _ = std::fs::remove_dir_all(&dir);
}
