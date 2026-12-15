use crate::bits::{packed_len, Bits, Reader, UeString, Writer};
use crate::packet::{self, Bunch, Datagram, Entry, Packet, INIT_LEN, INIT_MAGIC};

fn written(f: impl FnOnce(&mut Writer)) -> Bits {
    let mut w = Writer::default();
    f(&mut w);
    w.bits
}

#[test]
fn serialize_int_width_follows_the_value_below_a_non_power_of_two_max() {
    for (v, max, len) in [(5, 6, 3), (1, 6, 3), (2, 3, 2), (0x27ff, 0x2800, 14), (0x1fff, 0x2800, 13), (3, 8, 3), (4095, 4096, 12)] {
        let b = written(|w| w.int(v, max));
        assert_eq!(b.len, len, "{v} of {max}");
        assert_eq!(Reader::of(&b).int(max).unwrap(), v);
    }
}

#[test]
fn packed_ints_keep_their_length_even_when_not_the_shortest() {
    let b = written(|w| w.packed(300, packed_len(300)));
    assert_eq!(b.data, [89, 4]);
    assert_eq!(Reader::of(&b).packed().unwrap(), (300, 2));
    let long = written(|w| w.packed(5, 2));
    assert_eq!(long.data, [11, 0]);
    assert_eq!(Reader::of(&long).packed().unwrap(), (5, 2));
}

#[test]
fn strings_write_back_in_their_own_encoding() {
    let ansi = UeString { save_num: 3, units: vec![72, 105, 0] };
    let wide = UeString { save_num: -3, units: vec![0x48, 0x2603, 0] };
    let empty = UeString::default();
    let b = written(|w| {
        w.bit(true);
        w.string(&ansi);
        w.string(&wide);
        w.string(&empty);
    });
    let mut r = Reader::of(&b);
    assert!(r.bit().unwrap());
    assert_eq!((r.string().unwrap(), r.string().unwrap(), r.string().unwrap()), (ansi.clone(), wide.clone(), empty));
    assert!(r.at_end());
    assert_eq!((ansi.text(), wide.text()), ("Hi".to_string(), "H\u{2603}".to_string()));
}

#[test]
fn the_last_bytes_highest_set_bit_ends_a_packet() {
    assert_eq!(packet::packet_bits(&[0xff, 0b0000_0101]).unwrap().len, 10);
    assert!(packet::packet_bits(&[1, 0]).is_err());
    let bits = Bits::from_bytes(&[0b1011], 3);
    assert_eq!(packet::finish(&bits), [0b1011]);
    assert_eq!(packet::packet_bits(&packet::finish(&bits)).unwrap(), bits);
}

#[test]
fn packets_write_back_byte_for_byte() {
    let data = written(|w| w.bytes(&[1, 2, 3]));
    let bunch = Bunch { open: true, reliable: true, ch_index: 3, partial: true, ch_sequence: 0x1abc, partial_initial: true, ch_type: 2, data, ..Bunch::default() };
    let p = Packet {
        id: 0x3ffe,
        entries: vec![
            Entry::Ack { id: 32, hash: Some(Some(0xdead_beef)) },
            Entry::Ack { id: 48, hash: Some(None) },
            Entry::Ack { id: 49, hash: None },
            Entry::Bunch(bunch),
            Entry::Bunch(Bunch { close: true, dormant: true, ch_index: 0x27ff, ..Bunch::default() }),
        ],
    };
    let d = Datagram::Packet(p);
    let raw = packet::encode(&d, true);
    let (back, sizes) = packet::decode(&raw, true).unwrap();
    assert_eq!(back, d);
    assert_eq!(packet::encode(&back, true), raw);
    assert_eq!(sizes.payload, 24);
    // Server packets have no hash field: the same bits read as a different packet, never as this one.
    assert_ne!(packet::decode(&raw, false).map(|x| x.0).ok(), Some(d));
    let mut init = vec![0u8; INIT_LEN];
    init[0x40..0x50].copy_from_slice(&INIT_MAGIC);
    init[0x50] = 0x69;
    init[0x51] = 1;
    let (d, _) = packet::decode(&init, true).unwrap();
    assert_eq!(d, Datagram::Init { bytes: init.clone() });
    assert_eq!(packet::encode(&d, true), init);
}

#[test]
fn a_steam_sockets_session_is_named_not_decoded() {
    use ark_contracts::net_record::{Datagram, Recording, IN};
    let mut challenge = vec![0u8; 512];
    challenge[..8].copy_from_slice(&[0x20, 0x10, 0, 0x0d, 0xcf, 0xa5, 0x7e, 0xaa]);
    let frame = vec![0x80, 0x92, 0x0e, 0x9b, 0xcf, 0x01, 0x00, 0x80];
    let d = |data: Vec<u8>| Datagram { t_ns: 0, dir: IN, peer_ip: [1, 2, 3, 4], peer_port: 5, data };
    let rec = Recording { port: 7777, datagrams: vec![d(challenge), d(frame)] };
    let r = crate::session::roundtrip(&rec, None);
    assert_eq!((r.sns_peers, r.sns_datagrams, r.datagrams), (1, 2, [0, 0]));
    assert!(r.decode_errors.is_empty());
}

#[test]
fn player_controller_spawn_round_trips_its_net_player_index() {
    use crate::actor::{is_player_controller_path, ActorBunch, Block, ObjRef, PackedVector, PathRef, ShortRotator, Spawn, SpawnInfo, Target};
    let payload = Bits::from_bytes(&[0b1010_0110, 0b0000_0011], 13);
    let info = SpawnInfo {
        archetype: ObjRef { guid: 50, ..ObjRef::default() },
        location: PackedVector { bits: 2, d: [3, 4, 5] },
        rotation: ShortRotator([Some(1), None, Some(3)]),
        velocity: PackedVector::default(),
        net_player_index: Some(2),
    };
    assert!(is_player_controller_path("/Script/ShooterGame.Default__ShooterPlayerController"));
    let bunch = ActorBunch {
        spawn: Some(Spawn { actor: ObjRef { guid: 100, ..ObjRef::default() }, info: Some(info.clone()) }),
        blocks: vec![Block { has_rep_layout: true, target: Target::Actor, payload: Some((payload.clone(), crate::actor::packed_size_len(&payload))) }],
        ..ActorBunch::default()
    };
    let bits = crate::actor::write_actor_bunch(&bunch);
    let back = crate::actor::read_actor_bunch_dir(&bits, false, true, true, true);
    assert_eq!(back.error, None);
    assert_eq!(back.rest.len, 0);
    assert_eq!(back.spawn.as_ref().and_then(|s| s.info.as_ref()).and_then(|i| i.net_player_index), Some(2));
    assert_eq!(crate::actor::write_actor_bunch(&back), bits);

    // A non-PlayerController spawn carries no such byte.
    let plain = ActorBunch { spawn: Some(Spawn { info: Some(SpawnInfo { net_player_index: None, ..info }), ..bunch.spawn.clone().unwrap() }), ..ActorBunch::default() };
    let bits = crate::actor::write_actor_bunch(&plain);
    let back = crate::actor::read_actor_bunch_dir(&bits, false, true, true, false);
    assert_eq!(back.error, None);
    assert_eq!(back.spawn.as_ref().and_then(|s| s.info.as_ref()).and_then(|i| i.net_player_index), None);
    assert_eq!(crate::actor::write_actor_bunch(&back), bits);

    // A by-path PlayerController archetype is detected without the caller saying so.
    let name = "Default__ShooterPlayerController";
    let by_path = SpawnInfo {
        archetype: ObjRef {
            guid: 1,
            path: Some(Box::new(PathRef {
                outer: ObjRef::default(),
                name: UeString { save_num: name.len() as i32 + 1, units: name.bytes().map(u16::from).chain([0]).collect() },
                package_guid: Some([7; 16]),
            })),
            ..ObjRef::default()
        },
        net_player_index: Some(2),
        ..info
    };
    let bunch = ActorBunch { spawn: Some(Spawn { actor: ObjRef { guid: 100, ..ObjRef::default() }, info: Some(by_path) }), ..ActorBunch::default() };
    let bits = crate::actor::write_actor_bunch(&bunch);
    let back = crate::actor::read_actor_bunch(&bits, false, true);
    assert_eq!(back.error, None);
    assert_eq!(back.spawn.as_ref().and_then(|s| s.info.as_ref()).and_then(|i| i.net_player_index), Some(2));
    assert_eq!(crate::actor::write_actor_bunch(&back), bits);
}

#[test]
fn client_to_server_subobject_block_omits_stably_named_and_class() {
    use crate::actor::{ActorBunch, Block, ObjRef, Target};
    let payload = Bits::from_bytes(&[0b1010_0110, 0b0000_0011], 13);
    let block = Block { has_rep_layout: false, target: Target::ClientSubobject { obj: ObjRef { guid: 777, ..ObjRef::default() } }, payload: Some((payload.clone(), crate::actor::packed_size_len(&payload))) };
    let bunch = ActorBunch { from_server: false, blocks: vec![block], ..ActorBunch::default() };
    let bits = crate::actor::write_actor_bunch(&bunch);
    // 2 header bits + u32 guid + 1 packed byte + payload: nothing else on the wire.
    assert_eq!(bits.len, 2 + 32 + 8 + payload.len);
    let back = crate::actor::read_actor_bunch_dir(&bits, false, false, false, false);
    assert_eq!(back.error, None);
    assert!(!back.from_server);
    assert_eq!(back.blocks, bunch.blocks);
    assert_eq!(crate::actor::write_actor_bunch(&back), bits);

    // Server-to-client forms are unchanged and still round-trip.
    for target in [
        Target::Stable { obj: ObjRef { guid: 777, ..ObjRef::default() }, flag: true },
        Target::Dynamic { obj: ObjRef { guid: 777, ..ObjRef::default() }, class: ObjRef { guid: 51, ..ObjRef::default() } },
    ] {
        let bunch = ActorBunch { blocks: vec![Block { has_rep_layout: true, target, payload: Some((payload.clone(), crate::actor::packed_size_len(&payload))) }], ..ActorBunch::default() };
        let bits = crate::actor::write_actor_bunch(&bunch);
        let back = crate::actor::read_actor_bunch(&bits, false, false);
        assert_eq!(back.error, None);
        assert_eq!(back.blocks, bunch.blocks);
        assert_eq!(crate::actor::write_actor_bunch(&back), bits);
    }
}

#[test]
fn default_subobject_names_resolve_to_their_classes() {
    use crate::layout::class_of_default_subobject;
    let cases = [
        ("/Script/ShooterGame.Default__ShooterCharacter.CharMoveComp", "/Script/Engine.CharacterMovementComponent"),
        ("/Script/ShooterGame.Default__ShooterCharacter.PlayerCharacterStatus", "/Script/ShooterGame.PrimalCharacterStatusComponent"),
        ("/Script/ShooterGame.Default__ShooterCharacter.MyCharacterStatusComponent", "/Script/ShooterGame.PrimalCharacterStatusComponent"),
        ("/Script/ShooterGame.Default__ShooterCharacter.PrimalInventory1", "/Script/ShooterGame.PrimalInventoryComponent"),
        ("/Script/ShooterGame.Default__ShooterCharacter.MyInventoryComponent", "/Script/ShooterGame.PrimalInventoryComponent"),
    ];
    for (path, class) in cases {
        assert_eq!(class_of_default_subobject(path).as_deref(), Some(class), "{path}");
    }
    assert_eq!(class_of_default_subobject("/Script/ShooterGame.Default__ShooterCharacter.SomethingElse"), None);
}

#[test]
fn a_live_shaped_session_decodes_player_controller_spawn_and_client_server_move() {
    use crate::actor::{ActorBunch, Block, Exports, ObjRef, PackedVector, PathRef, ShortRotator, Spawn, SpawnInfo, Target};
    use crate::layout::Index;
    use ark_contracts::net_layout::{ClassCache, Cmd, Field, Layout, Parent};
    use ark_contracts::net_record::{Datagram as Recorded, Recording, IN, OUT};

    let mut ix = Index::default();
    ix.guids.insert(50, ("/Script/ShooterGame.Default__ShooterPlayerController".into(), "/Script/ShooterGame.ShooterPlayerController".into()));
    // The dump lost this subobject's class ("-"): only its path survives, which the table resolves.
    ix.guids.insert(777, ("/Script/ShooterGame.Default__ShooterCharacter.CharMoveComp".into(), "-".into()));
    ix.classes.insert(
        "/Script/Engine.CharacterMovementComponent".into(),
        ClassCache {
            class: "/Script/Engine.CharacterMovementComponent".into(),
            fields_base: 0,
            field_count: 9,
            super_class: "-".into(),
            fields: vec![Field { index: 8, rpc: true, name: "ServerMove".into() }],
        },
    );
    ix.layouts.insert(
        "/Script/Engine.CharacterMovementComponent.ServerMove".into(),
        Layout {
            owner: "/Script/Engine.CharacterMovementComponent.ServerMove".into(),
            function: true,
            parents: vec![Parent { property: "bHasClientLoc".into(), cmd_start: 0, cmd_end: 1, ..Parent::default() }],
            cmds: vec![Cmd { kind: 3, property_class: "BoolProperty".into(), ..Cmd::default() }],
        },
    );

    // Server -> client: exported archetype path, then the ShooterPlayerController spawn.
    let name = "Default__ShooterPlayerController";
    let exports = Exports {
        generation: 1,
        entries: vec![ObjRef {
            guid: 50,
            flags: Some(1),
            path: Some(Box::new(PathRef {
                outer: ObjRef::default(),
                name: UeString { save_num: name.len() as i32 + 1, units: name.bytes().map(u16::from).chain([0]).collect() },
                package_guid: None,
            })),
        }],
    };
    let spawn_body = crate::actor::write_actor_bunch(&ActorBunch {
        spawn: Some(Spawn {
            actor: ObjRef { guid: 100, ..ObjRef::default() },
            info: Some(SpawnInfo {
                archetype: ObjRef { guid: 50, ..ObjRef::default() },
                location: PackedVector { bits: 2, d: [3, 4, 5] },
                rotation: ShortRotator([Some(1), None, Some(3)]),
                velocity: PackedVector::default(),
                net_player_index: Some(1),
            }),
        }),
        ..ActorBunch::default()
    });
    let mut s2c = Writer::default();
    crate::actor::write_exports(&mut s2c, &exports);
    s2c.bits(&spawn_body);
    let s2c = packet::encode(&Datagram::Packet(Packet { id: 1, entries: vec![Entry::Bunch(Bunch { open: true, reliable: true, ch_index: 5, ch_type: 2, has_exports: true, data: s2c.bits, ..Bunch::default() })] }), false);

    // Client -> server: a CharMoveComp ServerMove RPC (field 8, one bool parameter).
    let mut rpc_body = Writer::default();
    rpc_body.bit(true);
    let mut payload_w = Writer::default();
    payload_w.int(8, 10);
    payload_w.packed(rpc_body.bits.len as u32, 1);
    payload_w.bits(&rpc_body.bits);
    let payload = payload_w.bits;
    let c2s_body = crate::actor::write_actor_bunch(&ActorBunch {
        from_server: false,
        blocks: vec![Block { has_rep_layout: false, target: Target::ClientSubobject { obj: ObjRef { guid: 777, ..ObjRef::default() } }, payload: Some((payload.clone(), crate::actor::packed_size_len(&payload))) }],
        ..ActorBunch::default()
    });
    let c2s = packet::encode(&Datagram::Packet(Packet { id: 1, entries: vec![Entry::Bunch(Bunch { reliable: true, ch_index: 5, ch_type: 2, data: c2s_body, ..Bunch::default() })] }), true);

    let at = |dir, data| Recorded { t_ns: 0, dir, peer_ip: [1, 2, 3, 4], peer_port: 7777, data };
    let rec = Recording { port: 7777, datagrams: vec![at(OUT, s2c), at(IN, c2s)] };
    let r = crate::session::roundtrip(&rec, Some(&ix));
    assert!(r.decode_errors.is_empty(), "{:?}", r.decode_errors);
    assert!(r.payload_stops.is_empty(), "{:?}", r.payload_stops);
    assert_eq!(r.identical, [1, 1]);
    assert_eq!((r.spawns, r.rpcs, r.payloads_whole), (1, 1, [1, 1]));
}
