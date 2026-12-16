//! Golden real-stock `ShooterGameServer` wire-parity regression tests (Stage 88.16).
//!
//! Every hex fixture below was captured live from stock Linux `ShooterGameServer` (v361.7,
//! TheIsland + 8 mods, `-NoBattlEye`) on `ark-contabo` and cross-checked against
//! `ShooterGameServer.pdb` disassembly.

use ark_server_net::a2s::{A2sState, parse_a2s_info, parse_a2s_rules};
use ark_server_net::actor_channel::ActorSpawnHeader;
use ark_server_net::bitstream::{
    BitReader, BitWriter, Guid, MAX_NETWORKED_HARDCODED_NAME, NetName, RepMovement, Rotator,
    UniqueNetIdRepl, Vec3,
};
use ark_server_net::control::{
    ARK_ENGINE_MIN_NET_VERSION, ARK_PROJECT_ID, ControlMessage, HandshakeConfig, HandshakeDriver,
    HandshakeEvent,
};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{
    ARK_BUILD_ID, ARK_PRECONNECT_MAGIC, ARK_PRECONNECT_MIN_LEN, Bunch, ChannelType, NetConnection,
    build_ark_preconnect, parse_ark_preconnect,
};
use ark_server_net::rcon::{
    RconPacket, RconServer, SERVERDATA_AUTH, SERVERDATA_EXECCOMMAND,
};
use ark_server_net::server::DedicatedNetServer;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn hex_decode(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0, "hex length must be even");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Real stock Linux `ShooterGameServer` `A2S_INFO` (249 bytes), `A2S_PLAYER` (6 bytes),
/// and `A2S_RULES` (26 pairs, 676 bytes) captured live on `ark-contabo`.
#[test]
fn stock_a2s_info_player_and_rules_byte_exact() {
    const STOCK_A2S_INFO_HEX: &str =
        "ffffffff49115769726541756469742049736c616e64202d2028763336312e37290054686549736c616e6400\
         61726b5f737572766976616c5f65766f6c7665640041524b3a20537572766976616c2045766f6c7665640000\
         00000a00646c0101312e302e302e3000b171450330bd7213cf40012c4f574e494e4749443a39303239393637\
         343938333733393339352c4f574e494e474e414d453a39303239393637343938333733393339352c4e554d4f\
         50454e505542434f4e4e3a31302c503250414444523a39303239393637343938333733393339352c50325050\
         4f52543a31373737372c4c45474143595f693a3000fe47050000000000";

    const STOCK_A2S_PLAYER_HEX: &str = "ffffffff4400";

    const STOCK_A2S_RULES_HEX: &str =
        "ffffffff451a00414c4c4f57444f574e4c4f414443484152535f69003100414c4c4f57444f574e4c4f414449\
         54454d535f69003100436c757374657249645f730061726b2d77697265617564697400435553544f4d534552\
         5645524e414d455f73007769726561756469742069736c616e640044617954696d655f7300300047616d654d\
         6f64655f73005465737447616d654d6f64655f43004841534143544956454d4f44535f690031004c45474143\
         595f690030004d4154434854494d454f55545f66003132302e303030303030004d4f44305f73003733313630\
         343939313a4533453245343136343443464646434338453432414138423844373438393438004d4f44315f73\
         00323031363333383132323a4444344437453436343436383344433339384344303939324536303444433731\
         004d4f44325f7300313430343639373631323a38374342394531443439304335464136443446323535423239\
         35324638333032004d4f44335f7300313432383539363536363a334239383131453434323637334138333543\
         4646423441424139364431383644004d6f6449645f6c0030004e6574776f726b696e675f690030004e554d4f\
         50454e505542434f4e4e003130004f4646494349414c5345525645525f690030004f574e494e474944003930\
         323939363734393833373339333935004f574e494e474e414d45003930323939363734393833373339333935\
         005032504144445200393032393936373439383337333933393500503250504f525400313737373700534541\
         5243484b4559574f5244535f7300437573746f6d0053657276657250617373776f72645f6200747275650053\
         455256455255534553424154544c4559455f620066616c73650053455353494f4e464c414753003638330053\
         455353494f4e49535056455f69003100";

    let mut state = A2sState::stock_ark(
        "WireAudit Island",
        "TheIsland",
        17777,
        90299674983739395,
    );
    state.max_players = 10;
    state.password_protected = true;
    state.vac_secure = true;
    state.is_pve = true;
    state.battleye = false;
    state.raw_sockets = false; // non-LAN capture had Networking_i = 0
    state.environment_override = Some(b'l');
    state.cluster_id = Some("ark-wireaudit".into());
    state.mods = vec![
        (731604991, Guid([0xE3E2E416, 0x44CFFFCC, 0x8E42AA8B, 0x8D748948])),
        (2016338122, Guid([0xDD4D7E46, 0x44683DC3, 0x98CD0992, 0xE604DC71])),
        (1404697612, Guid([0x87CB9E1D, 0x490C5FA6, 0xD4F255B2, 0x952F8302])),
        (1428596566, Guid([0x3B9811E4, 0x42673A83, 0x5CFFB4AB, 0xA96D186D])),
        (1967741708, Guid([0x11111111, 0x22222222, 0x33333333, 0x44444444])),
    ];

    let got_info = state.encode_info();
    assert_eq!(
        hex_encode(&got_info),
        STOCK_A2S_INFO_HEX,
        "A2S_INFO must match stock 249-byte frame byte-for-byte"
    );
    assert_eq!(parse_a2s_info(&got_info).unwrap().server_name, "WireAudit Island - (v361.7)");

    let got_players = state.encode_players();
    assert_eq!(hex_encode(&got_players), STOCK_A2S_PLAYER_HEX);

    let got_rules = state.encode_rules();
    assert_eq!(
        hex_encode(&got_rules),
        STOCK_A2S_RULES_HEX,
        "A2S_RULES must match stock 676-byte (26-pair) frame byte-for-byte"
    );
    assert_eq!(parse_a2s_rules(&got_rules).unwrap().len(), 26);
}

/// Real stock Linux `ShooterGameServer` Source RCON wire frames (single AUTH_RESPONSE packet,
/// exact `" \n "` command trailers) captured live on `ark-contabo`.
#[test]
fn stock_rcon_auth_and_commands_byte_exact() {
    const STOCK_BAD_AUTH_HEX: &str = "0a000000ffffffff020000000000";
    const STOCK_GOOD_AUTH_HEX: &str = "0a00000001000000020000000000";
    const STOCK_LIST_PLAYERS_HEX: &str =
        "2100000002000000000000004e6f20506c617965727320436f6e6e6563746564200a200000";
    const STOCK_SAVE_WORLD_HEX: &str =
        "180000000300000000000000576f726c64205361766564200a200000";
    const STOCK_SERVER_CHAT_HEX: &str =
        "2f00000004000000000000005365727665722072656365697665642c20427574206e6f20726573706f6e73652121200a200000";
    const STOCK_GET_CHAT_HEX: &str =
        "2300000005000000000000005345525645523a2057697265417564697450696e670a200a200000";

    let server = Arc::new(Mutex::new(DedicatedNetServer::new(HandshakeConfig::stock_ark())));
    let srv_ref = Arc::clone(&server);
    let mut rcon = RconServer::bind("127.0.0.1:0", "wireauditadmin", move |cmd| {
        srv_ref.lock().unwrap().handle_rcon_command(cmd)
    })
    .unwrap();
    let addr = rcon.local_addr();
    let timeout = Duration::from_secs(2);

    fn read_raw_frame(stream: &mut TcpStream) -> Vec<u8> {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).unwrap();
        let sz = i32::from_le_bytes(len_buf) as usize;
        let mut body = vec![0u8; sz];
        stream.read_exact(&mut body).unwrap();
        let mut full = Vec::with_capacity(4 + sz);
        full.extend_from_slice(&len_buf);
        full.extend_from_slice(&body);
        full
    }

    // 1. Bad auth -> single AUTH_RESPONSE with id = -1.
    {
        let mut s = TcpStream::connect_timeout(&addr, timeout).unwrap();
        s.set_read_timeout(Some(timeout)).unwrap();
        RconPacket::new(1, SERVERDATA_AUTH, "wrongpw").write_to(&mut s).unwrap();
        let raw = read_raw_frame(&mut s);
        assert_eq!(hex_encode(&raw), STOCK_BAD_AUTH_HEX);
    }

    // 2. Good auth + ListPlayers + SaveWorld + ServerChat + GetChat.
    {
        let mut s = TcpStream::connect_timeout(&addr, timeout).unwrap();
        s.set_read_timeout(Some(timeout)).unwrap();
        RconPacket::new(1, SERVERDATA_AUTH, "wireauditadmin").write_to(&mut s).unwrap();
        assert_eq!(hex_encode(&read_raw_frame(&mut s)), STOCK_GOOD_AUTH_HEX);

        RconPacket::new(2, SERVERDATA_EXECCOMMAND, "ListPlayers").write_to(&mut s).unwrap();
        assert_eq!(hex_encode(&read_raw_frame(&mut s)), STOCK_LIST_PLAYERS_HEX);

        RconPacket::new(3, SERVERDATA_EXECCOMMAND, "SaveWorld").write_to(&mut s).unwrap();
        assert_eq!(hex_encode(&read_raw_frame(&mut s)), STOCK_SAVE_WORLD_HEX);

        RconPacket::new(4, SERVERDATA_EXECCOMMAND, "ServerChat WireAuditPing")
            .write_to(&mut s)
            .unwrap();
        assert_eq!(hex_encode(&read_raw_frame(&mut s)), STOCK_SERVER_CHAT_HEX);

        RconPacket::new(5, SERVERDATA_EXECCOMMAND, "GetChat").write_to(&mut s).unwrap();
        assert_eq!(hex_encode(&read_raw_frame(&mut s)), STOCK_GET_CHAT_HEX);
    }

    rcon.stop();
}

/// Real stock Linux `ShooterGameServer` raw-UDP pre-connection packet + exact UE 4.5 control
/// handshake & rejection packets captured live on `ark-contabo` (bit-for-bit parity).
#[test]
fn stock_udp_preconnect_and_control_rejections_bit_exact() {
    // Exact stock packets captured live from `ShooterGameServer` (`?bIsLanMatch` raw sockets):
    const STOCK_BAD_BUILD_ID_RECV0: &str = "000001000480a0c0445a000040";
    const STOCK_CH0_CLOSE_RECV1: &str = "01800a004000040002";
    const STOCK_BAD_NET_VER_RECV0: &str = "000001000480208180df06000000000040";
    const STOCK_BAD_PROJ_GUID_RECV0: &str =
        "0000010004806084810700004092dbd85b1b5c185d9a185b19c859585b19c8d89b9b5bd9185dda9b9b0b40";
    const STOCK_EMPTY_PW_FAILURE_RECV1: &str =
        "014000800000044040c3e005000020c9cd2e8c2d8d0c64aa4cceae4c0e042a6c6eeeee4d8e0ca5a80d8e2e0f\
         042a6c6eeeee4d8e0cc428ad8c8d2cc50520";
    const STOCK_CHALLENGE_RECV0_SAMPLE: &str =
        "00000100048040c20000000040020000800c8e8ccc100c0e0c40";

    // Pre-connection packet round-trip.
    let preconn = build_ark_preconnect(ARK_BUILD_ID);
    assert_eq!(preconn.len(), ARK_PRECONNECT_MIN_LEN);
    assert_eq!(&preconn[0x40..0x50], &ARK_PRECONNECT_MAGIC);
    let parsed_pre = parse_ark_preconnect(&preconn).expect("valid ARK preconnect");
    assert_eq!(parsed_pre.build_id, ARK_BUILD_ID);
    assert_eq!(parsed_pre.tiny_token, 0);

    let make_server = || {
        let mut cfg = HandshakeConfig::stock_ark();
        cfg.server_password = Some("wireauditpw".into());
        DedicatedNetServer::new(cfg)
    };

    // Helper: send pre-connection packet + single client `NMT_Hello` packet.
    let send_hello = |srv: &mut DedicatedNetServer, peer: SocketAddr, msg: ControlMessage| {
        let (pre_out, pre_evs) = srv.on_udp_packet(peer, &preconn, 1.0).unwrap();
        assert!(pre_out.is_empty() && pre_evs.is_empty(), "preconnect must not send UDP reply");
        let mut cc = NetConnection::new_ark_client();
        cc.send_bunch(msg.to_bunch(true)).unwrap();
        let pkts = cc.flush_net(1.01);
        assert_eq!(pkts.len(), 1);
        (cc, srv.on_udp_packet(peer, &pkts[0].1, 1.02).unwrap())
    };

    // Case 1: Bad BuildId (360 != 361) -> NMT_BuildIdMismatch(361) + channel-0 close.
    {
        let mut srv = make_server();
        let peer: SocketAddr = "127.0.0.1:51001".parse().unwrap();
        let (_, (replies, _)) = send_hello(
            &mut srv,
            peer,
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: 0,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: 360,
            },
        );
        assert_eq!(replies.len(), 2, "expected NMT_BuildIdMismatch + ch0 close");
        assert_eq!(hex_encode(&replies[0].1), STOCK_BAD_BUILD_ID_RECV0);
        assert_eq!(hex_encode(&replies[1].1), STOCK_CH0_CLOSE_RECV1);
    }

    // Case 2: Bad NetworkVersion (remote_net=1 <= 7038) -> NMT_Upgrade(7038, 0) + channel-0 close.
    {
        let mut srv = make_server();
        let peer: SocketAddr = "127.0.0.1:51002".parse().unwrap();
        let (_, (replies, _)) = send_hello(
            &mut srv,
            peer,
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: 1,
                remote_network_features: 1,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: ARK_BUILD_ID,
            },
        );
        assert_eq!(replies.len(), 2, "expected NMT_Upgrade + ch0 close");
        assert_eq!(hex_encode(&replies[0].1), STOCK_BAD_NET_VER_RECV0);
        assert_eq!(hex_encode(&replies[1].1), STOCK_CH0_CLOSE_RECV1);
    }

    // Case 3: Bad ProjectID GUID -> NMT_Failure("Incompatible game connection.") + ch0 close.
    {
        let mut srv = make_server();
        let peer: SocketAddr = "127.0.0.1:51003".parse().unwrap();
        let (_, (replies, _)) = send_hello(
            &mut srv,
            peer,
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: 0,
                checksum_guid: Guid([0xDEAD_BEEF, 0, 0, 0]),
                client_checksum: ARK_BUILD_ID,
            },
        );
        assert_eq!(replies.len(), 2, "expected NMT_Failure + ch0 close");
        assert_eq!(hex_encode(&replies[0].1), STOCK_BAD_PROJ_GUID_RECV0);
        assert_eq!(hex_encode(&replies[1].1), STOCK_CH0_CLOSE_RECV1);
    }

    // Case 4: Valid Hello -> Challenge (exact 206-bit packet structure, matching stock prefix & bit length)
    //         followed by Login with empty password -> exact 493-bit `ACK(0) | NMT_Failure(...)`!
    {
        let mut srv = make_server();
        let peer: SocketAddr = "127.0.0.1:51004".parse().unwrap();
        let (mut cc, (replies, _)) = send_hello(
            &mut srv,
            peer,
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: 0,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: ARK_BUILD_ID,
            },
        );
        assert_eq!(replies.len(), 1, "Challenge must flush in single packet without ACK(0)");
        let stock_chal = hex_decode(STOCK_CHALLENGE_RECV0_SAMPLE);
        assert_eq!(
            replies[0].1.len(),
            stock_chal.len(),
            "Challenge packet byte length must match stock (26 bytes / 206 bits)"
        );
        // Header + op=3 + NegotiatedVer=0 + FString length=9 (first 16 bytes) are identical!
        assert_eq!(&replies[0].1[..16], &stock_chal[..16]);
        let chal_rx = cc.received_packet(&replies[0].1, 1.03).unwrap();
        let chal_msgs = ControlMessage::decode_bunch(&chal_rx.delivered_bunches[0]).unwrap();
        match &chal_msgs[..] {
            [ControlMessage::Challenge { client_id: 0, challenge }] => {
                assert_eq!(challenge.len(), 8);
                assert!(challenge.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
            }
            other => panic!("unexpected Challenge decode: {other:?}"),
        }

        // Send NMT_Login with empty ClientResponse (no `|||<password>`).
        cc.send_bunch(
            ControlMessage::Login {
                client_response: String::new(),
                request_url: "TheIsland?Name=Probe".into(),
                unique_id: UniqueNetIdRepl::steam(76561198000000001),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
        let login_pkts = cc.flush_net(1.04);
        assert_eq!(login_pkts.len(), 1);
        let (fail_replies, _) = srv.on_udp_packet(peer, &login_pkts[0].1, 1.05).unwrap();
        assert_eq!(fail_replies.len(), 2, "expected ACK(0)+NMT_Failure then ch0 close");
        assert_eq!(
            hex_encode(&fail_replies[0].1),
            STOCK_EMPTY_PW_FAILURE_RECV1,
            "RECV[1] (ACK(0) + NMT_Failure empty password) must match stock 493-bit frame bit-for-bit!"
        );
    }
}

/// Verifies stock keepalive (`0440` at pid=4), asymmetric 16th-packet ACK ping-hash,
/// `SerializeNewActor`, `FRepMovement`, `UPackageMap::SerializeName`, and stock `WelcomePlayer` order.
#[test]
fn stock_keepalive_ack_hash_welcome_sequence_and_replication_codecs() {
    // 1. Keepalive at pid=4 matches exact stock bytes `0440`.
    let mut ka_conn = NetConnection::new_ark_server();
    ka_conn.out_packet_id = 4;
    let (_, ka_bytes) = ka_conn.send_keepalive(2.0);
    assert_eq!(hex_encode(&ka_bytes), "0440");

    // 2. Asymmetric 16th-packet ACK ping hash (`client->server` writes hash bit; `server->client` does not).
    let mut srv = NetConnection::new_ark_server();
    let mut cli = NetConnection::new_ark_client();
    let mut w = BitWriter::new();
    w.write_u32(0x1234_5678);
    cli.send_bunch(Bunch::new(0, ChannelType::Control, true, w)).unwrap();
    let c_pkts = cli.flush_net(0.1);
    let rx = srv.received_packet(&c_pkts[0].1, 0.11).unwrap();
    assert_eq!(rx.packet_id, 0);
    let s_acks = srv.flush_net(0.12);
    // Server ACK of pid=0 must have NO ping-hash bit (`14 + 1 + 14 = 29` bits -> 4 bytes).
    assert_eq!(s_acks[0].1.len(), 4);
    let c_rx = cli.received_packet(&s_acks[0].1, 0.13).unwrap();
    assert_eq!(c_rx.acked_packets, vec![0]);
    let c_acks = cli.flush_net(0.14);
    // Client ACK of pid=0 MUST include the 1-bit `has_hash` flag (`14 + 1 + 14 + 1 = 30` bits -> 4 bytes)
    // and server must decode it cleanly without trailing bits error.
    let s_rx = srv.received_packet(&c_acks[0].1, 0.15).unwrap();
    assert_eq!(s_rx.acked_packets, vec![0]);

    // 3. Stock `WelcomePlayer` sequence (`29 -> 30 -> 20* -> 1 -> 22`) + `|||<password>` split.
    let mut cfg = HandshakeConfig::stock_ark();
    cfg.server_password = Some("secretpw".into());
    cfg.active_event = Some("WinterWonderland".into());
    cfg.world_modifier = Some("ModA".into());
    cfg.active_mods = vec![(731604991, Guid([1, 2, 3, 4]))];
    cfg.mod_names.insert(731604991, "Structures Plus".into());
    cfg.battleye_enabled = true;

    let mut hs = HandshakeDriver::new(1, 0x1234_5678);
    let _ = hs.on_message(
        ControlMessage::Hello {
            is_little_endian: 1,
            client_info: String::new(),
            remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
            remote_network_features: 0,
            checksum_guid: ARK_PROJECT_ID,
            client_checksum: ARK_BUILD_ID,
        },
        &cfg,
        0,
    );
    let evs = hs.on_message(
        ControlMessage::Login {
            client_response: "steam_ticket_hex|||secretpw".into(),
            request_url: "TheIsland?Name=Survivor".into(),
            unique_id: UniqueNetIdRepl::steam(76561198000000099),
            flags: 0,
        },
        &cfg,
        0,
    );
    let opcodes: Vec<u8> = evs
        .iter()
        .filter_map(|e| match e {
            HandshakeEvent::SendControl(m) => Some(m.opcode()),
            _ => None,
        })
        .collect();
    assert_eq!(opcodes, vec![29, 30, 20, 1, 22]);

    // 4. `UPackageMap::SerializeName` (`MAX_NETWORKED_HARDCODED_NAME = 0x19B`).
    assert_eq!(MAX_NETWORKED_HARDCODED_NAME, 0x19B);
    let mut nw = BitWriter::new();
    nw.write_net_name(&NetName::Hardcoded(0x19A));
    nw.write_net_name(&NetName::Dynamic { name: "PrimalCharacter".into(), number: 0 });
    let mut nr = BitReader::new(nw.as_bytes(), nw.num_bits()).unwrap();
    assert_eq!(nr.read_net_name().unwrap(), NetName::Hardcoded(0x19A));
    assert_eq!(
        nr.read_net_name().unwrap(),
        NetName::Dynamic { name: "PrimalCharacter".into(), number: 0 }
    );

    // 5. `SerializeNewActor` + `FRepMovement` round-trip.
    let mut scache = NetGuidCache::new();
    let mut ccache = NetGuidCache::new();
    let mut spm = PackageMapClient::new();
    let mut cpm = PackageMapClient::new();
    let arch = scache.register_static_path(
        "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
        Guid([1, 2, 3, 4]),
    );
    let actor = scache.assign_dynamic(NetworkGuid::INVALID, "Dodo_0");
    let spawn = ActorSpawnHeader {
        actor_guid: actor,
        archetype_guid: arch,
        location: Some(Vec3::new(1234.5, -567.2, 88.9)),
        rotation: Some(Rotator::new(10.0, 90.0, 0.0)),
        scale: None,
        velocity: Some(Vec3::new(25.0, -10.5, 0.0)),
        net_player_index: None,
    };
    let mut sw = BitWriter::new();
    spawn.write_to(&mut sw, &mut spm, &scache);
    let mut sr = BitReader::new(sw.as_bytes(), sw.num_bits()).unwrap();
    let dec_spawn = ActorSpawnHeader::read_from(&mut sr, &mut cpm, &mut ccache).unwrap();
    assert_eq!(dec_spawn.actor_guid, actor);
    assert!((dec_spawn.location.unwrap().x - 1234.5).abs() < 0.2);
    assert!((dec_spawn.velocity.unwrap().x - 25.0).abs() < 0.2);

    let rm = RepMovement {
        simulated_physic_sleep: false,
        rep_physics: true,
        compressed_rotation: false,
        compressed_rotation_pitch: false,
        linear_velocity_hq: false,
        location: Vec3::new(-4321.2, 9876.5, 123.4),
        rotation: Rotator::new(15.0, 180.0, 5.0),
        linear_velocity: Vec3::new(30.0, -15.0, 2.0),
        angular_velocity: Vec3::new(1.0, 2.0, 3.0),
    };
    let mut rw = BitWriter::new();
    rw.write_rep_movement(&rm);
    let mut rr = BitReader::new(rw.as_bytes(), rw.num_bits()).unwrap();
    let dec_rm = rr.read_rep_movement().unwrap();
    assert!(dec_rm.rep_physics);
    assert!((dec_rm.location.x - rm.location.x).abs() < 1.1);
    assert!((dec_rm.linear_velocity.x - rm.linear_velocity.x).abs() < 1.1);
}

#[test]
fn stock_pc_net_player_index_and_gns_ark_ack_hash() {
    // 1. `APlayerController::OnSerializeNewActor` (`14262ab90`) writes 1 byte `NetPlayerIndex`
    //    immediately after `SerializeNewActor` (`Velocity`) and before the first content block.
    let mut scache = NetGuidCache::new();
    let mut ccache = NetGuidCache::new();
    let mut spm = PackageMapClient::new();
    let mut cpm = PackageMapClient::new();
    let pc_arch = scache.register_static_path(
        "/Script/ShooterGame.Default__ShooterPlayerController",
        Guid::ZERO,
    );
    let pc_actor = scache.assign_dynamic(NetworkGuid::INVALID, "ShooterPlayerController_1");
    let mut spawn = ActorSpawnHeader::dynamic(pc_actor, pc_arch, Vec3::ZERO, Rotator::ZERO);
    spawn.net_player_index = Some(0);
    let mut sw = BitWriter::new();
    spawn.write_to(&mut sw, &mut spm, &scache);
    let mut sr = BitReader::new(sw.as_bytes(), sw.num_bits()).unwrap();
    let _dec = ActorSpawnHeader::read_from(&mut sr, &mut cpm, &mut ccache).unwrap();
    assert_eq!(sr.bits_left(), 8, "exact 1-byte NetPlayerIndex must follow SerializeNewActor");
    assert_eq!(sr.read_u8().unwrap(), 0);

    // 2. Real `ShooterGame.exe` over `FSocketSteamOpenSource` (GNS) sends 1-byte `[0x00]` probe
    //    and always sets ARK's 16th-packet ACK ping-hash bit (`UNetConnection::SendAck` `1425f5c80`).
    let mut srv = DedicatedNetServer::new(HandshakeConfig::stock_ark());
    let peer: SocketAddr = "127.0.0.1:45123".parse().unwrap();
    srv.ensure_ark_gns_client(peer, 1.0);
    let (r0, e0) = srv.on_udp_packet(peer, &[0u8], 1.01).unwrap();
    assert!(r0.is_empty() && e0.is_empty());

    let mut client = NetConnection::new_ark_client();
    client
        .send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: 2,
                remote_network_features: 0,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: ARK_BUILD_ID,
            }
            .to_bunch(true),
        )
        .unwrap();
    let mut got_challenge = false;
    for (_pid, pkt) in client.flush_net(1.02) {
        let (replies, _) = srv.on_udp_packet(peer, &pkt, 1.03).unwrap();
        for (_to, rep) in replies {
            let rx = client.received_packet(&rep, 1.04).unwrap();
            for b in rx.delivered_bunches {
                if ControlMessage::decode_bunch(&b)
                    .unwrap()
                    .iter()
                    .any(|m| matches!(m, ControlMessage::Challenge { .. }))
                {
                    got_challenge = true;
                }
            }
        }
    }
    assert!(got_challenge, "GNS peer must receive NMT_Challenge");

    // Client now sends `NMT_Login` piggybacking `ACK(0)` with ARK's 16th-packet ping-hash bit.
    client
        .send_bunch(
            ControlMessage::Login {
                client_response: "OK".into(),
                request_url: "/Game/Maps/TheIslandSubMaps/TheIsland?Name=GnsPlayer".into(),
                unique_id: ark_server_net::bitstream::UniqueNetIdRepl::steam(76561198000000777),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    let mut got_welcome = false;
    for (_pid, pkt) in client.flush_net(1.05) {
        let (replies, _) = srv.on_udp_packet(peer, &pkt, 1.06).unwrap();
        for (_to, rep) in replies {
            let rx = client.received_packet(&rep, 1.07).unwrap();
            for b in rx.delivered_bunches {
                if ControlMessage::decode_bunch(&b)
                    .unwrap()
                    .iter()
                    .any(|m| matches!(m, ControlMessage::Welcome { .. }))
                {
                    got_welcome = true;
                }
            }
        }
    }
    assert!(got_welcome, "GNS peer ACK(0) ping-hash + NMT_Login must produce NMT_Welcome");
    assert!(srv.disconnect_peer(peer, "gns_closed").is_some());
}
