    use super::*;

    #[test]
    fn delta_replication_shadow_state_conditions_role_swap_and_arrays() {
        let mut b = RepLayout::builder("ADodoCharacter").do_checksum(true);
        b.add("Health", PropType::Float, LifetimeCondition::None, Some("OnRep_Health".into()))
            .add("OwnerSecret", PropType::Int32, LifetimeCondition::OwnerOnly, None)
            .add("Role", PropType::Byte, LifetimeCondition::None, None)
            .add("RemoteRole", PropType::Byte, LifetimeCondition::None, None)
            .add(
                "InventoryIds",
                PropType::DynamicArray(Box::new(PropType::Int32)),
                LifetimeCondition::None,
                Some("OnRep_Inventory".into()),
            );
        let layout = b.build();

        let mut server_cache = NetGuidCache::new();
        let mut client_cache = NetGuidCache::new();
        let mut server_pm = PackageMapClient::new();
        let mut client_pm = PackageMapClient::new();

        // Server live values: Role = 3 (Authority), RemoteRole = 1 (SimulatedProxy).
        let mut live = vec![
            PropValue::Float(100.0),
            PropValue::Int32(999),
            PropValue::Byte(3),
            PropValue::Byte(1),
            PropValue::Array(vec![PropValue::Int32(10), PropValue::Int32(20)]),
        ];
        let mut shadow = RepState::new(&layout);
        let mut client_state = layout.default_values();

        // Non-owner initial replication: must skip OwnerSecret, swap Role<->RemoteRole!
        let flags_non_owner = ReplicationFlags { net_initial: true, net_owner: false, net_simulated: true, ..Default::default() };
        let mut w = BitWriter::new();
        let n = layout
            .send_properties(&mut w, &live, &mut shadow, flags_non_owner, &mut server_pm, &server_cache)
            .unwrap();
        assert_eq!(n, 4); // Health, Role, RemoteRole, InventoryIds (OwnerSecret skipped!)

        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        let res = layout.receive_properties(&mut r, &mut client_state, &mut client_pm, &mut client_cache).unwrap();
        assert!(r.at_end());
        assert_eq!(client_state[0], PropValue::Float(100.0));
        assert_eq!(client_state[1], PropValue::Int32(0), "OwnerOnly must not reach non-owner");
        assert_eq!(client_state[2], PropValue::Byte(1), "client Role gets server RemoteRole");
        assert_eq!(client_state[3], PropValue::Byte(3), "client RemoteRole gets server Role");
        assert_eq!(client_state[4], PropValue::Array(vec![PropValue::Int32(10), PropValue::Int32(20)]));
        assert!(res.rep_notifies.contains(&"OnRep_Health".to_string()));

        // No change -> 0 bits written!
        let flags_steady = ReplicationFlags { net_initial: false, net_owner: false, net_simulated: true, ..Default::default() };
        let mut w_empty = BitWriter::new();
        assert_eq!(
            layout
                .send_properties(&mut w_empty, &live, &mut shadow, flags_steady, &mut server_pm, &server_cache)
                .unwrap(),
            0
        );
        assert_eq!(w_empty.num_bits(), 0);

        // Delta update: mutate only element 1 of InventoryIds and append element 2.
        live[4] = PropValue::Array(vec![PropValue::Int32(10), PropValue::Int32(25), PropValue::Int32(30)]);
        let mut w_delta = BitWriter::new();
        assert_eq!(
            layout
                .send_properties(&mut w_delta, &live, &mut shadow, flags_steady, &mut server_pm, &server_cache)
                .unwrap(),
            1
        );
        let mut r_delta = BitReader::new(w_delta.as_bytes(), w_delta.num_bits()).unwrap();
        let res2 = layout
            .receive_properties(&mut r_delta, &mut client_state, &mut client_pm, &mut client_cache)
            .unwrap();
        assert_eq!(res2.changed_properties, vec!["InventoryIds"]);
        assert_eq!(
            client_state[4],
            PropValue::Array(vec![PropValue::Int32(10), PropValue::Int32(25), PropValue::Int32(30)])
        );
        let _ = &mut server_cache;
    }

    #[test]
    fn rpc_encode_decode_and_dispatch() {
        let cache = ClassNetCache::new(
            "AShooterPlayerController",
            1,
            vec![RpcFunctionDef {
                name: "ServerSendChatMessage".into(),
                flags: func_flags::NET | func_flags::NET_RELIABLE | func_flags::NET_SERVER,
                params: vec![
                    ("Message".into(), PropType::Str),
                    ("Mode".into(), PropType::Byte),
                    ("bIsGlobal".into(), PropType::Bool),
                ],
            }],
        );
        let guid_cache = NetGuidCache::new();
        let mut client_cache = NetGuidCache::new();
        let mut spm = PackageMapClient::new();
        let mut cpm = PackageMapClient::new();

        let (reliable, bits) = cache
            .encode_rpc(
                "ServerSendChatMessage",
                &[PropValue::Str("hello world".into()), PropValue::Byte(0), PropValue::Bool(true)],
                &mut spm,
                &guid_cache,
            )
            .unwrap();
        assert!(reliable);

        let mut r = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
        let decoded = cache.decode_rpc(&mut r, &mut cpm, &mut client_cache).unwrap();
        assert!(r.at_end());
        assert_eq!(decoded.function_name, "ServerSendChatMessage");
        assert_eq!(decoded.direction, RpcDirection::Server);
        assert_eq!(
            decoded.args,
            vec![PropValue::Str("hello world".into()), PropValue::Byte(0), PropValue::Bool(true)]
        );
    }

    #[test]
    fn item_net_info_net_serialize_roundtrip_resource_and_tool() {
        let mut cache = NetGuidCache::new();
        let (_, stone_cls, _) = cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone",
            "PrimalItemResource_Stone_C",
            crate::bitstream::Guid::ZERO,
        );
        let (_, pick_cls, _) = cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick",
            "PrimalItem_WeaponStonePick_C",
            crate::bitstream::Guid::ZERO,
        );
        let mut spm = PackageMapClient::new();
        let mut cpm = PackageMapClient::new();

        // 1. Resource item (`use_item_stats = false`)
        let stone = ItemNetInfo {
            item_archetype: stone_cls,
            item_id1: 1001,
            item_id2: 1,
            item_quantity: 25,
            slot_index: -1,
            creation_time: 42.5,
            use_item_stats: false,
            ..ItemNetInfo::default()
        };
        let mut w = BitWriter::new();
        stone.write_net_serialize(&mut w, &mut spm, &cache);
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        let decoded_stone = ItemNetInfo::read_net_serialize(&mut r, &mut cpm, false).unwrap();
        assert!(r.at_end(), "exact bit consumption for resource ItemNetInfo");
        assert_eq!(decoded_stone.item_archetype, stone_cls);
        assert_eq!(decoded_stone.item_id1, 1001);
        assert_eq!(decoded_stone.item_quantity, 25);
        assert_eq!(decoded_stone.slot_index, -1);

        // 2. Tool/weapon item (`use_item_stats = true`, durability, hotbar slot 0)
        let pick = ItemNetInfo {
            item_archetype: pick_cls,
            item_id1: 1002,
            item_id2: 1,
            item_quantity: 1,
            slot_index: 0,
            creation_time: 42.5,
            durability: 40.0,
            default_durability: 40.0,
            use_item_stats: true,
            item_stat_values: [100, 0, 0, 0, 0, 0, 0, 0],
            ..ItemNetInfo::default()
        };
        let mut w2 = BitWriter::new();
        pick.write_net_serialize(&mut w2, &mut spm, &cache);
        let mut r2 = BitReader::new(w2.as_bytes(), w2.num_bits()).unwrap();
        let decoded_pick = ItemNetInfo::read_net_serialize(&mut r2, &mut cpm, true).unwrap();
        assert!(r2.at_end(), "exact bit consumption for tool ItemNetInfo");
        assert_eq!(decoded_pick.item_archetype, pick_cls);
        assert_eq!(decoded_pick.slot_index, 0);
        assert_eq!(decoded_pick.item_stat_values[0], 100);

        // 3. Broken primitive tool (`durability == 0.0`, `quality == 0`) omits the durability
        // section (matching `0x1408ac318`) -> client keeps `ItemDurability = 0.0` (broken red icon).
        let broken_hatchet = ItemNetInfo {
            item_archetype: pick_cls,
            item_id1: 1003,
            item_id2: 1,
            item_quantity: 0,
            slot_index: 2,
            creation_time: 42.5,
            durability: 0.0,
            default_durability: 40.0,
            use_item_stats: true,
            ..ItemNetInfo::default()
        };
        let mut w3 = BitWriter::new();
        broken_hatchet.write_net_serialize(&mut w3, &mut spm, &cache);
        let mut r3 = BitReader::new(w3.as_bytes(), w3.num_bits()).unwrap();
        let decoded_broken = ItemNetInfo::read_net_serialize(&mut r3, &mut cpm, true).unwrap();
        assert!(r3.at_end(), "exact bit consumption for broken tool ItemNetInfo");
        assert_eq!(decoded_broken.durability, 0.0);
        assert_eq!(decoded_broken.slot_index, 2);

        // 4. Broken Apprentice armor (`durability == 0.0`, `quality == 2`, `default_durability == 40.0`)
        // emits the durability section with explicit `0.0 != 40.0` so client reads `0.0` (broken red icon).
        let broken_ghillie = ItemNetInfo {
            item_archetype: pick_cls,
            item_id1: 1004,
            item_id2: 1,
            item_quantity: 0,
            slot_index: 0,
            creation_time: 42.5,
            durability: 0.0,
            default_durability: 40.0,
            item_rating: 2.9,
            item_quality_index: 2,
            use_item_stats: true,
            ..ItemNetInfo::default()
        };
        let mut w4 = BitWriter::new();
        broken_ghillie.write_net_serialize(&mut w4, &mut spm, &cache);
        let mut r4 = BitReader::new(w4.as_bytes(), w4.num_bits()).unwrap();
        let decoded_ghillie = ItemNetInfo::read_net_serialize(&mut r4, &mut cpm, true).unwrap();
        assert!(r4.at_end(), "exact bit consumption for broken Apprentice ItemNetInfo");
        assert_eq!(decoded_ghillie.durability, 0.0);
        assert_eq!(decoded_ghillie.item_quality_index, 2);
    }

    #[test]
    fn generic_item_net_info_decode_uses_per_package_map_stats_hint() {
        // Passive (generic property/RPC) decoding must consume the eight-stat
        // block exactly when the archetype's hint says so, leaving the following
        // field bit-aligned; hints are per-`PackageMapClient` instance state.
        let mut cache = NetGuidCache::new();
        let (_, stone_cls, _) = cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone",
            "PrimalItemResource_Stone_C",
            crate::bitstream::Guid::ZERO,
        );
        let (_, pick_cls, _) = cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponMetalPick",
            "PrimalItem_WeaponMetalPick_C",
            crate::bitstream::Guid::ZERO,
        );
        let stat_values = [100u16, 7, 0, 65535, 1, 0, 0, 42];
        let pick = ItemNetInfo {
            item_archetype: pick_cls,
            item_id1: 2002,
            item_id2: 1,
            item_quantity: 1,
            slot_index: 0,
            creation_time: 42.5,
            durability: 40.0,
            default_durability: 40.0,
            use_item_stats: true,
            item_stat_values: stat_values,
            ..ItemNetInfo::default()
        };
        let stone = ItemNetInfo {
            item_archetype: stone_cls,
            item_id1: 2001,
            item_id2: 1,
            item_quantity: 25,
            slot_index: -1,
            creation_time: 42.5,
            use_item_stats: false,
            ..ItemNetInfo::default()
        };
        const SENTINEL: u32 = 0x1234_5678;

        // Wire bytes: ItemNetInfo value immediately followed by a UInt32 field,
        // written through the generic writer for both items.
        let encode = |item: &ItemNetInfo| {
            let mut spm = PackageMapClient::new();
            let mut w = BitWriter::new();
            write_prop_value(&mut w, &PropType::ItemNetInfo, &PropValue::ItemNetInfo(Box::new(item.clone())), &mut spm, &cache).unwrap();
            write_prop_value(&mut w, &PropType::UInt32, &PropValue::UInt32(SENTINEL), &mut spm, &cache).unwrap();
            (w.as_bytes().to_vec(), w.num_bits())
        };

        let decode_pair = |bytes: &[u8], bits: usize, pm: &mut PackageMapClient| {
            let mut client_cache = NetGuidCache::new();
            let mut r = BitReader::new(bytes, bits).unwrap();
            let item = read_prop_value(&mut r, &PropType::ItemNetInfo, pm, &mut client_cache).unwrap();
            let next = read_prop_value(&mut r, &PropType::UInt32, pm, &mut client_cache).unwrap();
            (item, next, r.at_end())
        };

        // Stats ON: hint recorded for the pick archetype -> stat block consumed,
        // following field intact, reader exactly at end.
        let (pick_bytes, pick_bits) = encode(&pick);
        let mut hinted_pm = PackageMapClient::new();
        hinted_pm.set_item_stats_hint(pick_cls, true);
        hinted_pm.set_item_stats_hint(stone_cls, false);
        let (decoded, next, at_end) = decode_pair(&pick_bytes, pick_bits, &mut hinted_pm);
        assert!(at_end, "hinted stats-on decode must consume exactly the written bits");
        assert_eq!(next, PropValue::UInt32(SENTINEL), "field after stats-on item must stay aligned");
        let PropValue::ItemNetInfo(decoded_pick) = &decoded else { panic!("expected ItemNetInfo") };
        assert_eq!(decoded_pick.item_archetype, pick_cls);
        assert!(decoded_pick.use_item_stats);
        assert_eq!(decoded_pick.item_stat_values, stat_values);

        // Stats OFF: hinted `false` for the resource archetype -> no stat block,
        // following field intact.
        let (stone_bytes, stone_bits) = encode(&stone);
        let (decoded, next, at_end) = decode_pair(&stone_bytes, stone_bits, &mut hinted_pm);
        assert!(at_end, "hinted stats-off decode must consume exactly the written bits");
        assert_eq!(next, PropValue::UInt32(SENTINEL), "field after stats-off item must stay aligned");
        let PropValue::ItemNetInfo(decoded_stone) = &decoded else { panic!("expected ItemNetInfo") };
        assert_eq!(decoded_stone.item_archetype, stone_cls);
        assert!(!decoded_stone.use_item_stats);
        assert_eq!(decoded_stone.item_stat_values, [0; 8]);

        // An offline mod install with the opposite default must not shift the HUD flags.
        for (bytes,bits,stats) in [(&pick_bytes,pick_bits,true), (&stone_bytes,stone_bits,false)] {
            let mut reader = BitReader::new(bytes,bits).unwrap();
            let mut peer = PackageMapClient::new();
            peer.set_item_stats_hint(if stats {pick_cls} else {stone_cls}, !stats);
            assert_eq!(ItemNetInfo::read_framed(&mut reader,&mut peer,32).unwrap().use_item_stats,stats);
            assert_eq!(reader.read_u32().unwrap(),SENTINEL);
            let mut truncated = BitReader::new(bytes,bits-1).unwrap();
            assert!(ItemNetInfo::read_framed(&mut truncated,&mut peer,32).is_err());
            assert_eq!(truncated.pos(),0);
        }

        // Independent package maps: a fresh map without the hint must not inherit
        // it — the pick then decodes stats-off (legacy behavior), proving the
        // hint is instance state, not a global.
        let mut bare_pm = PackageMapClient::new();
        let mut client_cache = NetGuidCache::new();
        let mut r = BitReader::new(&pick_bytes, pick_bits).unwrap();
        let decoded = read_prop_value(&mut r, &PropType::ItemNetInfo, &mut bare_pm, &mut client_cache).unwrap();
        let PropValue::ItemNetInfo(decoded_pick) = &decoded else { panic!("expected ItemNetInfo") };
        assert!(!decoded_pick.use_item_stats, "unhinted package map must default to stats-off");
        assert_eq!(decoded_pick.item_stat_values, [0; 8]);

        // Explicit read API preserved and wins over the hint: forcing `false`
        // on the hinted map still skips the stat block.
        let mut r = BitReader::new(&pick_bytes, pick_bits).unwrap();
        let explicit = ItemNetInfo::read_net_serialize(&mut r, &mut hinted_pm, false).unwrap();
        assert!(!explicit.use_item_stats);
        assert_eq!(explicit.item_stat_values, [0; 8]);

        // Property path: the same item travels a RepLayout delta
        // (`receive_properties` -> `read_prop_value`) with a following Int32
        // property; both must land intact on the hinted map.
        let mut b = RepLayout::builder("PrimalInventoryComponent");
        b.add("MyItemInfo", PropType::ItemNetInfo, LifetimeCondition::None, None);
        b.add("NextField", PropType::Int32, LifetimeCondition::None, None);
        let layout = b.build();
        let live = vec![
            PropValue::ItemNetInfo(Box::new(pick.clone())),
            PropValue::Int32(424242),
        ];
        let mut shadow = RepState::new(&layout);
        let mut spm = PackageMapClient::new();
        let mut w = BitWriter::new();
        layout
            .send_properties(&mut w, &live, &mut shadow, ReplicationFlags::default(), &mut spm, &cache)
            .unwrap();
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        let mut target = layout.default_values();
        let mut recv_cache = NetGuidCache::new();
        layout.receive_properties(&mut r, &mut target, &mut hinted_pm, &mut recv_cache).unwrap();
        assert!(r.at_end(), "property-path decode must consume exactly the written bits");
        assert_eq!(target[1], PropValue::Int32(424242), "property after the item must stay aligned");
        let PropValue::ItemNetInfo(recv_pick) = &target[0] else { panic!("expected ItemNetInfo property") };
        assert_eq!(recv_pick.item_stat_values, stat_values);
        assert_eq!(recv_pick.item_archetype, pick_cls);
    }

    #[test]
    fn non_owner_downgrades_autonomous_remote_role_to_simulated_proxy() {
        let mut b = RepLayout::builder("ShooterCharacter");
        b.add("Role", PropType::Byte, LifetimeCondition::None, None);
        b.add("RemoteRole", PropType::Byte, LifetimeCondition::None, None);
        let layout = b.build();
        let mut cache = NetGuidCache::new();
        let live = vec![PropValue::Byte(3), PropValue::Byte(2)]; // Authority + AutonomousProxy

        // Owning client receives AutonomousProxy (swapped into Role = 2).
        let mut owner_shadow = RepState::new(&layout);
        let mut spm = PackageMapClient::new();
        let mut w_owner = BitWriter::new();
        let owner_flags = ReplicationFlags {
            net_initial: true,
            net_owner: true,
            net_simulated: false,
            ..Default::default()
        };
        layout
            .send_properties(&mut w_owner, &live, &mut owner_shadow, owner_flags, &mut spm, &cache)
            .unwrap();
        let mut r_owner = BitReader::new(w_owner.as_bytes(), w_owner.num_bits()).unwrap();
        let mut owner_state = layout.default_values();
        let mut cpm = PackageMapClient::new();
        layout
            .receive_properties(&mut r_owner, &mut owner_state, &mut cpm, &mut cache)
            .unwrap();
        assert_eq!(owner_state[0], PropValue::Byte(2), "owner Role must be AutonomousProxy");
        assert_eq!(owner_state[1], PropValue::Byte(3), "owner RemoteRole must be Authority");
        assert_eq!(layout.received_wire_value(&owner_state, "Role"), Some(&PropValue::Byte(3)));
        assert_eq!(layout.received_wire_value(&owner_state, "RemoteRole"), Some(&PropValue::Byte(2)));

        // A lone RemoteRole delta must not report the old authority value.
        let mut delta = BitWriter::new();
        let mut changed = live.clone();
        changed[1] = PropValue::Byte(1);
        layout.send_properties(&mut delta, &changed, &mut owner_shadow, ReplicationFlags::default(), &mut spm, &cache).unwrap();
        let mut reader = BitReader::new(delta.as_bytes(), delta.num_bits()).unwrap();
        let update = layout.receive_properties(&mut reader, &mut owner_state, &mut cpm, &mut cache).unwrap();
        assert_eq!(update.changed_properties, ["RemoteRole"]);
        assert_eq!(layout.received_wire_value(&owner_state, &update.changed_properties[0]), Some(&PropValue::Byte(1)));
        assert_eq!(layout.get_by_name(&owner_state, "RemoteRole"), Some(&PropValue::Byte(3)));

        // Non-owning client receives downgraded SimulatedProxy (swapped into Role = 1).
        let mut sim_shadow = RepState::new(&layout);
        let mut spm2 = PackageMapClient::new();
        let mut w_sim = BitWriter::new();
        let sim_flags = ReplicationFlags {
            net_initial: true,
            net_owner: false,
            net_simulated: true,
            ..Default::default()
        };
        layout
            .send_properties(&mut w_sim, &live, &mut sim_shadow, sim_flags, &mut spm2, &cache)
            .unwrap();
        let mut r_sim = BitReader::new(w_sim.as_bytes(), w_sim.num_bits()).unwrap();
        let mut sim_state = layout.default_values();
        let mut cpm2 = PackageMapClient::new();
        layout
            .receive_properties(&mut r_sim, &mut sim_state, &mut cpm2, &mut cache)
            .unwrap();
        assert_eq!(sim_state[0], PropValue::Byte(1), "non-owner Role must be SimulatedProxy");
        assert_eq!(sim_state[1], PropValue::Byte(3), "non-owner RemoteRole must be Authority");
    }

    #[test]
    fn client_set_rotation_uses_16bit_serialize_compressed_short_matching_stock_cpp() {
        // Verified against `ShooterGame.pdb` (`FRotator::SerializeCompressedShort @ 0x02234b40`;
        // 8-bit `SerializeCompressed` does not exist in UE 4.5 ASE) and Stock C++ `cpp.trace.jsonl`:
        // `ClientSetRotation([0.0, 47.999268, 0.0], true)` serializes 21 payload bits after the RPC
        // header: 1 (has_rotator_data) + 0 (pitch=0) + 1 (yaw!=0) + 16 (u16=8738) + 0 (roll=0) +
        // 1 (bResetCamera=true) = 20 payload bits, or 21 with StructProperty presence bit.
        let net_cache = crate::stock_layouts::build_all_stock_net_caches()
            .into_iter()
            .find(|c| c.class_name == "ShooterPlayerController")
            .expect("ShooterPlayerController inherited net cache");
        let mut pm = PackageMapClient::new();
        let guid_cache = NetGuidCache::new();
        let args = vec![
            PropValue::Rotator(Rotator {
                pitch: 0.0,
                yaw: 47.999268,
                roll: 0.0,
            }),
            PropValue::Bool(true),
        ];
        let (reliable, bits) = net_cache
            .encode_rpc("ClientSetRotation", &args, &mut pm, &guid_cache)
            .expect("encode ClientSetRotation");
        assert!(reliable);
        // Header is field_index (`SerializeInt(30, max_index)`) + `payload_bits` packed int +
        // payload (16-bit yaw = 20-21 bits; 8-bit yaw was 8 bits shorter and caused
        // `FObjectReplicator::ReceivedBunch_WrappedNet FAILED` disconnect on stock UE 4.5).
        assert!(
            bits.num_bits() >= 37,
            "ClientSetRotation([0, 47.999268, 0], true) must use 16-bit yaw (got {} total bits)",
            bits.num_bits()
        );
        let mut r = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
        let mut cpm = PackageMapClient::new();
        let mut ccache = NetGuidCache::new();
        let decoded = net_cache.decode_rpc(&mut r, &mut cpm, &mut ccache).unwrap();
        assert!(r.at_end());
        assert_eq!(decoded.function_name, "ClientSetRotation");
        match (&decoded.args[0], &decoded.args[1]) {
            (PropValue::Rotator(rot), PropValue::Bool(reset)) => {
                assert!(rot.pitch.abs() < 0.01);
                assert!((rot.yaw - 47.999268).abs() < 0.01, "yaw={}", rot.yaw);
                assert!(rot.roll.abs() < 0.01);
                assert!(reset);
            }
            other => panic!("unexpected decoded ClientSetRotation: {other:?}"),
        }
    }
