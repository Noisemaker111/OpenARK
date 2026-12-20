    use super::*;
    use crate::a2s::{A2sState, parse_a2s_info};

    #[test]
    fn optional_packet_rows_preserve_ack_only_receipts_and_ignore_duplicates() {
        let mut client = NetConnection::new_ark_client();
        let mut server = NetConnection::new_ark_server();
        let (_, sent) = client.send_keepalive(1.0);
        server.received_packet(&sent, 1.0).unwrap();
        let (_, ack) = server.flush_net(1.0).pop().unwrap();
        let mut trace = String::new();
        for (dir, bytes) in [(WireDir::C2S, &sent), (WireDir::S2C, &ack), (WireDir::S2C, &ack)] {
            let mut row = WireEvent::new(1000, dir, "datagram");
            row.hex = Some(hex_prefix(bytes, bytes.len()));
            trace.push_str(&row.to_json_line());
            trace.push('\n');
        }
        assert!(redecode_trace(&trace).unwrap().1.is_empty());
        let (_, events) = redecode_trace_with_packets(&trace, true).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "packet");
        assert_eq!(events[1].dir, WireDir::S2C);
        assert!(events[1].to_json_line().contains(r#""args":{"id":0,"acks":[0]}"#));
    }

    #[test]
    fn replay_rejects_reassigned_channels_before_sending() {
        let mut input = WireEvent::new(0, WireDir::C2S, "rpc");
        input.name = Some("ServerUpdateLevelVisibility".into());
        input.target = Some("PlayerControllerBlueprint_C".into());
        let expected = [input.clone()];
        assert!(same_requests(&expected, &[input.clone()]));
        assert!(!same_requests(&expected, &[]));
        input.name = Some("ServerCallAttackTarget".into());
        assert!(!same_requests(&expected, &[input]));
        let unknown = WireEvent::new(0, WireDir::C2S, "raw_undecoded");
        assert!(!same_requests(&[], &[unknown]));
    }

    #[test]
    fn a2s_game_port_rewrite_only_touches_edf_port() {
        let state = A2sState {
            server_name: "Wire Server".into(),
            game_port: 7777,
            ..Default::default()
        };
        let info = state.encode_info();
        assert_eq!(parse_a2s_info(&info).unwrap().game_port, Some(7777));
        let rewritten = rewrite_a2s_game_port(&info, 27015);
        assert_eq!(rewritten.len(), info.len());
        assert_eq!(parse_a2s_info(&rewritten).unwrap().game_port, Some(27015));
        // Non-INFO and garbage packets pass through untouched.
        assert_eq!(rewrite_a2s_game_port(b"hello", 1), b"hello".to_vec());
        assert_eq!(rewrite_a2s_game_port(&info[..5], 1).len(), 5);
    }

    #[test]
    fn exported_layouts_separate_classes_and_reject_non_package_paths() {
        let mut hints = ItemLayouts::default();
        assert_eq!(hints.hint("/Game/A/PrimalItem_WeaponMetalPick.PrimalItem_WeaponMetalPick_C"), Some(true));
        assert_eq!(hints.hint("/Game/A/PrimalItem_WeaponSpyglass.PrimalItem_WeaponSpyglass_C"), Some(false));
        assert_eq!(hints.hint("/Game/../A/A.A_C"), None);
        assert_eq!(hints.hint("/Game/A/A.B_C"), None);
        assert_eq!(hints.hint("/Game/A/A.A_C.Part"), None);
    }

    #[test]
    fn passive_decoder_never_panics_on_garbage() {
        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        dec.observe(WireDir::C2S, &[0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3], peer, 1000, &mut stats, &mut events);
        dec.observe(WireDir::S2C, &[], peer, 1001, &mut stats, &mut events);
        dec.observe(WireDir::C2S, &[0xFF, 0xFF, 0xFF, 0xFF, b'T'], peer, 1002, &mut stats, &mut events);
        assert!(events.iter().any(|e| e.kind == "a2s"));
        assert!(stats.total_datagrams >= 3);
    }

    /// Regression for the three real Stock C++ v361.7 handshake bugs that decoded 0% of a real
    /// 1,941-datagram trace: S2C `0x21`/`0x23` controls must never reach the UE4 decoder (they
    /// poisoned `in_packet_id`), C2S data frames carry the server-assigned `to_conn_id` the
    /// mirror session must patch around, and C2S UE payloads carry a `PerPacketTinyToken`
    /// armed by the SNS-wrapped ARK preconnect packet.
    #[test]
    fn real_stock_sns_handshake_controls_conn_id_and_tiny_token() {
        fn sns_data(to_conn: u32, seq: u16, msg_num: u32, payload: &[u8]) -> Vec<u8> {
            let mut pkt = vec![0x80u8];
            pkt.extend_from_slice(&to_conn.to_le_bytes());
            pkt.extend_from_slice(&seq.to_le_bytes());
            pkt.extend_from_slice(&[0x80, 0x00, 0x37]);
            pkt.extend_from_slice(&msg_num.to_le_bytes());
            pkt.extend_from_slice(payload);
            pkt
        }
        fn hex(s: &str) -> Vec<u8> {
            decode_hex(s).expect("fixture hex")
        }

        let c2s_peer: SocketAddr = "127.0.0.1:64298".parse().unwrap();
        let s2c_peer: SocketAddr = "127.0.0.1:7778".parse().unwrap();
        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();

        // S2C ChallengeReply + ConnectOK (sanitized real handshake bytes).
        dec.observe(
            WireDir::S2C,
            &hex("210d5aff7bdb11bfb82dbe366f0338192167657f5b0200002005"),
            s2c_peer,
            1797455014685,
            &mut stats,
            &mut events,
        );
        dec.observe(
            WireDir::S2C,
            &hex("230d5aff7bdb1100000000000000001976db657f5b02000020a94b2d19c682563a0042004805"),
            s2c_peer,
            1797455014723,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_s2c.in_packet_id, -1, "SNS controls must not poison in_packet_id");
        assert!(
            events.iter().any(|e| e.name.as_deref() == Some("sns_connect_ok")
                && e.detail.as_deref().is_some_and(|d| d.contains("server_conn=0x5682c619"))),
            "ConnectOK server_conn_id must be parsed: {events:?}"
        );

        // C2S ConnectRequest builds the mirror session (with its own fake server_conn_id).
        dec.observe(
            WireDir::C2S,
            &hex("220d5aff7bdb11bfb82dbe366f033819000000000000000022002976db657f5b020000301e3a004005"),
            c2s_peer,
            1797455014687,
            &mut stats,
            &mut events,
        );

        // C2S data frame addressed to the REAL server_conn_id 0x5682c619 (not the mirror's):
        // payload is the 156-byte ARK preconnect carrying the tiny token at 0x84 (and a
        // high-bit copy at offset 0).
        let token: u32 = 0x726b4799;
        let mut pre = crate::packet::build_ark_preconnect(0x169);
        pre[0x54] = 1; // has_hmac path -> tiny_token field is read
        pre[0x84..0x88].copy_from_slice(&token.to_le_bytes());
        pre[0..4].copy_from_slice(&(token | 0x8000_0000).to_le_bytes());
        dec.observe(
            WireDir::C2S,
            &sns_data(0x5682c619, 1, 1, &pre),
            c2s_peer,
            1797455014725,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.c2s_tiny_token, Some(token));
        assert!(dec.conn_c2s.using_per_packet_tiny_token);
        assert!(
            events.iter().any(|e| e.kind == "preconnect"),
            "unwrapped preconnect must be recorded: {events:?}"
        );

        // Next C2S UE packet: tiny-token prefix + a real UE packet (keepalive from a client
        // connection). Must decode instead of failing on the token bytes.
        let mut sender = NetConnection::new_ark_client();
        let (_, ue_pkt) = sender.send_keepalive(1.0);
        let mut payload = token.to_le_bytes().to_vec();
        payload.extend_from_slice(&ue_pkt);
        let before = events.len();
        dec.observe(
            WireDir::C2S,
            &sns_data(0x5682c619, 2, 2, &payload),
            c2s_peer,
            1797455014861,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_c2s.in_packet_id, 0, "token-prefixed UE packet must be accepted");
        assert!(
            !events[before..].iter().any(|e| e.kind == "raw_undecoded"),
            "no undecoded C2S events after tiny-token arming: {:?}",
            &events[before..]
        );

        // S2C data after the controls still decodes (packet_id 0, not dropped as a duplicate
        // of the poisoned 3361 the old code recorded from the `0x21` byte).
        let mut s2c_sender = NetConnection::new_ark_server();
        let (_, s2c_pkt) = s2c_sender.send_keepalive(1.0);
        dec.observe(
            WireDir::S2C,
            &sns_data(0xdb7bff5a, 1, 1, &s2c_pkt),
            s2c_peer,
            1797455015020,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_s2c.in_packet_id, 0);
        assert!(
            !events.iter().any(|e| e.name.as_deref() == Some("sns_wrong_conn_id")),
            "mirrored conn ids must never reject real frames: {events:?}"
        );
        assert!(
            !events.iter().any(|e| e.kind == "raw_undecoded"),
            "clean handshake fixtures must fully decode: {events:?}"
        );
    }

    #[test]
    fn synthetic_connect_request_primes_sns_session() {
        let mut transport = SnsTransport::new(0);
        let peer: SocketAddr = "127.0.0.1:40100".parse().unwrap();
        let inbound = transport.handle_inbound(peer, &synthetic_connect_request(), 1.0);
        assert!(matches!(inbound, SnsInbound::Control { .. }), "{inbound:?}");
        assert!(transport.is_sns_peer(&peer));
    }

    /// Regression (stock trace `run-bWyLH7` lines 8008/8013/8015): after the first SNS
    /// `ConnectionClosed` removes the session, stock retransmits the same 512-byte
    /// zero-padded close frame. Those repeats must stay `sns` events, not UE packets
    /// failing on the missing trailing termination bit; on a session with no SNS
    /// handshake the same bytes must still reach the UE decoder untouched.
    #[test]
    fn repeated_sns_close_frames_are_not_ue_packets() {
        fn close_frame() -> Vec<u8> {
            // Real-frame shape (`240d0018e80725b68288342d27f235b1` + zero padding).
            let mut pkt = decode_hex("240d0018e80725b68288342d27f235b1").unwrap();
            pkt.resize(512, 0);
            pkt
        }
        let c2s_peer: SocketAddr = "127.0.0.1:64298".parse().unwrap();

        // No SNS handshake seen: the frame is not classified as SNS.
        let mut raw_dec = PassiveDecoder::new();
        let mut raw_stats = DecodeStats::default();
        let mut raw_events = Vec::new();
        raw_dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 10, &mut raw_stats, &mut raw_events);
        assert!(
            raw_events.iter().any(|e| e.kind == "raw_undecoded"
                && e.error.as_deref().is_some_and(|err| err.contains("termination"))),
            "raw-session close bytes must reach the UE decoder: {raw_events:?}"
        );

        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();
        // C2S ConnectRequest builds the mirror SNS session (sanitized real handshake).
        dec.observe(
            WireDir::C2S,
            &decode_hex("220d5aff7bdb11bfb82dbe366f033819000000000000000022002976db657f5b020000301e3a004005")
                .unwrap(),
            c2s_peer,
            1797455014687,
            &mut stats,
            &mut events,
        );
        // First close: consumed by the transport (session removed).
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015000, &mut stats, &mut events);
        // Retransmitted closes: no live session, still SNS transport frames.
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015003, &mut stats, &mut events);
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015010, &mut stats, &mut events);

        let closes = events
            .iter()
            .filter(|e| e.kind == "sns" && e.name.as_deref() == Some("sns_connection_closed"))
            .count();
        assert_eq!(closes, 3, "first close plus two classified repeats: {events:?}");
        assert!(
            events.iter().any(|e| e.detail.as_deref()
                .is_some_and(|d| d.contains("(repeat; no live SNS session)"))),
            "repeats must be marked as repeats: {events:?}"
        );
        assert!(
            !events.iter().any(|e| e.kind == "raw_undecoded"),
            "SNS close frames must never reach the UE packet decoder: {events:?}"
        );
        assert_eq!(stats.undecoded_bunches, 0);
    }

    #[test]
    fn wire_value_approx_eq_uses_epsilon() {
        let a = WireValue::Float(27.4);
        let b = WireValue::Float(27.4001);
        let c = WireValue::Float(0.0);
        assert!(a.approx_eq(&b, 1e-2), "27.4001 must be within epsilon of 27.4");
        assert!(!a.approx_eq(&c, 1e-2), "0.0 must diverge from 27.4");
    }

    #[test]
    fn stage149c_class_resolution_patterns() {
        // Component instance-name mapping (real Stock v361.7 trace names).
        assert_eq!(
            component_class_for_instance("HierarchicalInstancedStaticMeshComponent_1"),
            Some("HierarchicalInstancedStaticMeshComponent")
        );
        assert_eq!(
            component_class_for_instance("InstancedStaticMeshComponent_0"),
            Some("InstancedStaticMeshComponent")
        );
        assert_eq!(component_class_for_instance("Digestion_Inventory"), Some("PrimalInventoryComponent"));
        assert_eq!(component_class_for_instance("BaseInventory"), Some("PrimalInventoryComponent"));
        assert_eq!(
            component_class_for_instance("PrimalInventoryBP_StandingTorch_C0"),
            Some("PrimalInventoryComponent")
        );
        // Blueprint actor fallback parents.
        assert_eq!(fallback_parent_class("MatineeActor1_Blueprint_C"), Some("MatineeActor"));
        assert_eq!(
            fallback_parent_class("SupplyCrate_Level15_C"),
            Some("PrimalStructureItemContainer_SupplyCrate")
        );
        assert_eq!(fallback_parent_class("Wall_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Doorframe_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Door_Stone_C"), Some("PrimalStructureDoor"));
        assert_eq!(fallback_parent_class("PrimalItemStructure_Doorframe_Stone_C"), None);
        assert_eq!(fallback_parent_class("Doorframe_Stone_Modded_C"), None);
        assert_eq!(fallback_parent_class("Ceiling_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Floor_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Floor_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Ceiling_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Wall_Small_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("PrimalItemStructure_Thatch_Floor_C"), None);
        assert_eq!(fallback_parent_class("Metal_FloorLamp_C"), None);
        assert_eq!(fallback_parent_class("SimpleBed_C"), Some("PrimalStructureBed"));
        assert_eq!(fallback_parent_class("StandingTorch_C"), Some("PrimalStructureItemContainer"));
        let mut cache = HashMap::new();
        for class in ["SimpleBed_C", "MortarAndPestle_C", "Thatch_Floor_C", "Door_Stone_C", "Doorframe_Stone_C"] {
            assert!(resolve_class(&mut cache, class).0.is_some(), "{class}");
        }
        assert_eq!(fallback_parent_class("DroppedItemTorch_C"), Some("DroppedItem"));
        // Pre-existing patterns unchanged.
        assert_eq!(fallback_parent_class("WeapMetalPick_C"), Some("ShooterWeapon"));
        assert_eq!(fallback_parent_class("Dodo_Character_BP_C"), Some("PrimalDinoCharacter"));
    }

    /// Recorded Stock trace (`run-GyPPd6`/`cpp.trace`): `Turtle_Character_BP_C` (39x),
    /// `BionicRaptor_Character_BP_C` (12x) and `Raptor_Character_BP_C` (12x) hit
    /// "unknown RPC field_net_index 96 in PrimalDinoCharacter". Resolution is verified:
    /// the hand-verified stock `PrimalDinoCharacter` cache only carries indices 121/214,
    /// while the generated inherited cache (via the `PrimalDinoCharacter` fallback parent
    /// for these Blueprint classes, absent from the generated table) resolves 96 to
    /// `PrimalCharacter::PlayHitEffectPoint` at the same `max_field_index` (243), so the
    /// retry runs — and its parameter failure must stay visible instead of being masked
    /// by the stock "unknown index" error.
    #[test]
    fn dino_bp_index96_resolves_in_generated_cache_only() {
        let stock = find_stock_class("PrimalDinoCharacter")
            .expect("stock PrimalDinoCharacter spec")
            .build_class_net_cache();
        assert!(stock.get_by_index(96).is_none(), "stock cache stays sparse at 96");
        assert_eq!(stock.max_field_index, 243);
        for class in [
            "Turtle_Character_BP_C",
            "BionicRaptor_Character_BP_C",
            "Raptor_Character_BP_C",
        ] {
            assert_eq!(fallback_parent_class(class), Some("PrimalDinoCharacter"), "{class}");
            let gen_cache = gen_net_cache_for(class).unwrap_or_else(|| panic!("{class} gen cache"));
            assert_eq!(gen_cache.max_field_index, stock.max_field_index, "{class} retry gate");
            let def = gen_cache.get_by_index(96).unwrap_or_else(|| panic!("{class} index 96"));
            assert_eq!(def.name, "PlayHitEffectPoint", "{class}");
            let params: Vec<&str> = def.params.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(params, ["DamageTaken", "DamageEvent", "PawnInstigator", "DamageCauser"], "{class}");
        }
        // The retry failure is reported, never suppressed behind the stock error.
        let err = rpc_retry_error(
            "unknown RPC field_net_index 96 in PrimalDinoCharacter",
            "FString narrow length 159383553 exceeds cap",
        );
        assert!(err.contains("unknown RPC field_net_index 96"), "{err}");
        assert!(err.contains("generated-cache retry failed"), "{err}");
        assert!(err.contains("FString narrow length 159383553"), "{err}");
    }

    /// Synthetic actor bunch: export block (actor + subobject outer chains),
    /// stably-named (classless static) spawn, then one stable subobject block.
    fn static_actor_bunch(
        ch_index: u32,
        actor_guid: NetworkGuid,
        sub_guid: NetworkGuid,
        cache: &NetGuidCache,
    ) -> Bunch {
        use crate::bitstream::BitWriter;
        let mut pm = PackageMapClient::new();
        let mut w = BitWriter::new();
        pm.write_export_block(&mut w, &[actor_guid, sub_guid], cache, 0);
        ActorSpawnHeader::stably_named(actor_guid).write_to(&mut w, &mut pm, cache);
        ContentBlockHeader::stable_subobject(true, sub_guid, false)
            .write_to(&mut w, &mut pm, cache);
        w.write_int_packed(0);
        let mut bunch = Bunch::new(ch_index, ChannelType::Actor, true, w);
        bunch.open = true;
        bunch.has_guids = true;
        bunch
    }

    /// Regression (run-R7qCUf): 134 stock / 52 Rust foliage subobjects sit on
    /// classless static actors, so decoded names alone (`Hierarchical..._1`
    /// on `InstancedFoliageActor_0`) collide across sublevels. The verified
    /// exported outer chain must ride along as `;object_path=...` on both the
    /// spawn and subobject events, identical across sessions whose static
    /// NetGUID assignments differ (paired captures), and distinct per sublevel.
    #[test]
    fn static_spawn_and_subobject_record_verified_object_path_across_sublevels() {
        use crate::bitstream::Guid;
        const ACTOR_A: &str = "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP:PersistentLevel.InstancedFoliageActor_0";
        const SUB_A: &str = "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP:PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1";
        const ACTOR_B: &str = "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP:PersistentLevel.InstancedFoliageActor_0";
        const SUB_B: &str = "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP:PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1";
        let build = |shift: usize| {
            let mut cache = NetGuidCache::new();
            for i in 0..shift {
                cache.register_static_path(
                    &format!("/Game/Dummy{i}.Dummy{i}_C"),
                    Guid::ZERO,
                );
            }
            let guids = [
                cache.register_static_path(ACTOR_A, Guid::ZERO),
                cache.register_static_path(SUB_A, Guid::ZERO),
                cache.register_static_path(ACTOR_B, Guid::ZERO),
                cache.register_static_path(SUB_B, Guid::ZERO),
            ];
            (cache, guids)
        };
        let decode_pair = |shift: usize| {
            let (cache, guids) = build(shift);
            let mut dec = PassiveDecoder::new();
            let mut events = Vec::new();
            for (slot, ch) in [(0usize, 7u32), (2, 8)] {
                let bunch = static_actor_bunch(ch, guids[slot], guids[slot + 1], &cache);
                let (mut evs, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
                events.append(&mut evs);
            }
            (events, guids)
        };
        let (events_a, guids_a) = decode_pair(0);
        // Paired capture: dummy registrations shift every static GUID, the
        // stable object paths must not move with them.
        let (events_b, guids_b) = decode_pair(3);
        assert_ne!(guids_a, guids_b, "paired captures must assign different static GUIDs");
        let detail = |events: &[WireEvent], kind: &str, guid: NetworkGuid| {
            events
                .iter()
                .find(|e| e.kind == kind && e.guid == Some(guid.0))
                .unwrap_or_else(|| panic!("{kind} for {guid:?} in {events:?}"))
                .detail
                .clone()
        };
        for (slot, expected_actor, expected_sub) in [
            (
                0usize,
                "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP.PersistentLevel.InstancedFoliageActor_0",
                "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP.PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1",
            ),
            (
                2,
                "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP.PersistentLevel.InstancedFoliageActor_0",
                "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP.PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1",
            ),
        ] {
            assert_eq!(
                detail(&events_a, "spawn", guids_a[slot]).as_deref(),
                Some(format!(";object_path={expected_actor}").as_str()),
            );
            assert_eq!(
                detail(&events_a, "subobject", guids_a[slot + 1]).as_deref(),
                Some(format!(";object_path={expected_sub}").as_str()),
            );
            assert_eq!(
                detail(&events_b, "spawn", guids_b[slot]),
                detail(&events_a, "spawn", guids_a[slot]),
                "paired spawn path must be GUID-independent",
            );
            assert_eq!(
                detail(&events_b, "subobject", guids_b[slot + 1]),
                detail(&events_a, "subobject", guids_a[slot + 1]),
                "paired subobject path must be GUID-independent",
            );
        }
        // Same decoded names in both sublevels (the collision), different paths.
        let target = |events: &[WireEvent], guid: NetworkGuid| {
            events
                .iter()
                .find(|e| e.kind == "subobject" && e.guid == Some(guid.0))
                .unwrap()
                .target
                .clone()
        };
        assert_eq!(
            target(&events_a, guids_a[1]),
            target(&events_a, guids_a[3]),
            "leaf subobject names collide across sublevels: {events_a:?}",
        );
        assert_ne!(
            detail(&events_a, "subobject", guids_a[1]),
            detail(&events_a, "subobject", guids_a[3]),
        );
    }

    /// Negative cases: an exported entry whose outer was never exported must
    /// record no `object_path` (never guess), and neither must a dynamic GUID
    /// or a path containing the detail-token separator.
    #[test]
    fn static_object_path_requires_a_verified_outer_chain() {
        use crate::bitstream::Guid;
        use crate::netguid::NetGuidEntry;
        let mut cache = NetGuidCache::new();
        // Actor 301's outer 299 is absent from the export chain.
        cache.register_imported(NetGuidEntry {
            guid: NetworkGuid(301),
            outer: NetworkGuid(299),
            path_name: "InstancedFoliageActor_0".into(),
            package_guid: None,
            no_load: false,
        });
        cache.register_imported(NetGuidEntry {
            guid: NetworkGuid(303),
            outer: NetworkGuid(301),
            path_name: "HierarchicalInstancedStaticMeshComponent_1".into(),
            package_guid: None,
            no_load: false,
        });
        assert_eq!(verified_static_object_path(&cache, NetworkGuid(301)), None);
        assert_eq!(verified_static_object_path(&cache, NetworkGuid(303)), None);
        let dyn_guid = cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        assert_eq!(verified_static_object_path(&cache, dyn_guid), None);
        let bad = cache.register_static_path(
            "/Game/Bad;Map.Bad;Map:PersistentLevel.Actor_0",
            Guid::ZERO,
        );
        assert_eq!(verified_static_object_path(&cache, bad), None);

        let bunch = static_actor_bunch(9, NetworkGuid(301), NetworkGuid(303), &cache);
        let mut dec = PassiveDecoder::new();
        let (events, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
        let spawn = events.iter().find(|e| e.kind == "spawn").expect("spawn event");
        assert_eq!(spawn.detail, None, "missing outer must not invent a path: {events:?}");
        let sub = events
            .iter()
            .find(|e| e.kind == "subobject")
            .expect("subobject event");
        assert_eq!(sub.detail, None, "missing outer must not invent a path: {events:?}");
        assert_eq!(
            sub.target.as_deref(),
            Some("HierarchicalInstancedStaticMeshComponent_1"),
            "decoded leaf identity is still recorded: {events:?}",
        );
    }

    /// Dynamic spawns keep their exact existing `loc`/`vel` detail and gain no
    /// `object_path` token (their NetGUID is session-volatile).
    #[test]
    fn dynamic_spawn_detail_is_preserved_without_object_path() {
        use crate::bitstream::{BitWriter, Guid, Rotator, Vec3};
        let mut cache = NetGuidCache::new();
        let archetype = cache.register_static_path(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
            Guid::ZERO,
        );
        let actor = cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        let mut pm = PackageMapClient::new();
        let mut w = BitWriter::new();
        pm.write_export_block(&mut w, &[archetype], &cache, 0);
        ActorSpawnHeader::dynamic(
            actor,
            archetype,
            Vec3 { x: 1.0, y: 2.0, z: 3.0 },
            Rotator::ZERO,
        )
        .write_to(&mut w, &mut pm, &cache);
        let mut bunch = Bunch::new(4, ChannelType::Actor, true, w);
        bunch.open = true;
        bunch.has_guids = true;
        let mut dec = PassiveDecoder::new();
        let (events, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
        let spawn = events.iter().find(|e| e.kind == "spawn").expect("spawn event");
        assert_eq!(
            spawn.detail.as_deref(),
            Some("loc=[1.0,2.0,3.0] vel=[0.0,0.0,0.0]"),
            "{events:?}",
        );
    }

    #[test]
    fn wire_event_jsonl_round_trips_shape() {
        let mut ev = WireEvent::new(42, WireDir::S2C, "props");
        ev.actor = Some("ShooterCharacter".into());
        ev.target = Some("ShooterCharacter/MyCharacterStatusComponent".into());
        ev.props = vec![("ReplicatedCurrentStatusValues[7]".into(), WireValue::Float(27.4))];
        let line = ev.to_json_line();
        assert!(line.contains("\"dir\":\"S2C\""), "{line}");
        assert!(line.contains("\"ReplicatedCurrentStatusValues[7]\":27.4"), "{line}");
        assert_eq!(
            extract_json_string_field(&line, "target").unwrap(),
            "ShooterCharacter/MyCharacterStatusComponent"
        );
    }
