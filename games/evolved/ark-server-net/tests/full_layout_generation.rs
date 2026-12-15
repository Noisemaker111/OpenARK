//! Stage 88.41 Track 1: proves the auto-generated stock tables in
//! `ark_server_net::gen_layouts` cover every dumped class/RPC with exact indices,
//! no duplicate indices in any inheritance chain, and clean wire round-trips.

use ark_server_net::bitstream::{BitReader, NetName, Vec3};
use ark_server_net::gen_layouts::{
    ALL_GEN_CLASSES, BpRpcFunction, build_all_stock_net_caches, build_blueprint_net_cache,
    client_multicast_rpc_name_count, find_gen_class, gen_rpc_direction, server_rpc_name_count,
};
use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
use ark_server_net::replayout::{PropType, PropValue, RpcDirection};
use std::collections::HashSet;

#[test]
fn generated_tables_cover_all_dumped_classes_and_rpcs_exactly() {
    // 38 dumped classes, 591 own RPC entries (raw dump ground truth).
    assert_eq!(ALL_GEN_CLASSES.len(), 38);
    assert_eq!(nonempty_classes(), 24);
    let total: usize = ALL_GEN_CLASSES.iter().map(|c| c.rpcs.len()).sum();
    assert_eq!(total, 591);

    // Brief counts: 252 reachable server RPC names, 240 unique Client*/Multi* names.
    assert_eq!(server_rpc_name_count(), 252);
    assert_eq!(client_multicast_rpc_name_count(), 240);

    // Every class: FieldsBase + FieldCount == MaxIndex, own RPC indices in range & unique.
    for c in ALL_GEN_CLASSES {
        assert_eq!(c.fields_base + c.field_count, c.max_field_index, "{}", c.class_path);
        let mut seen = HashSet::new();
        for r in c.rpcs {
            assert!(
                r.field_net_index >= c.fields_base && r.field_net_index < c.max_field_index,
                "{}::{} idx {} outside [{}, {})",
                c.class_path, r.name, r.field_net_index, c.fields_base, c.max_field_index
            );
            assert!(seen.insert(r.field_net_index), "duplicate own idx {} in {}", r.field_net_index, c.class_path);
        }
    }
}

fn nonempty_classes() -> usize {
    ALL_GEN_CLASSES.iter().filter(|c| c.field_count > 0).count()
}

#[test]
fn inherited_caches_have_zero_duplicate_indices_and_exact_key_rpcs() {
    let caches = build_all_stock_net_caches();
    assert_eq!(caches.len(), ALL_GEN_CLASSES.len());
    for (spec, cache) in ALL_GEN_CLASSES.iter().zip(caches.iter()) {
        assert_eq!(cache.class_name, spec.short_name);
        assert_eq!(cache.max_field_index(), spec.max_field_index, "{}", spec.class_path);
        // Functions vec holds one def per unique index (aliases add names, not defs,
        // except the ServerExec alias which reuses idx 116).
        let mut idxs: Vec<u32> = cache
            .functions
            .iter()
            .filter_map(|f| cache.index_of(&f.name))
            .collect();
        idxs.sort_unstable();
        let before = idxs.len();
        idxs.dedup();
        assert_eq!(before, idxs.len(), "duplicate indices in chain for {}", spec.class_path);
        assert_ne!(cache.checksum(), 0);
    }

    let pc = caches
        .iter()
        .find(|c| c.class_name == "ShooterPlayerController")
        .expect("ShooterPlayerController cache");
    assert_eq!(pc.index_of("ServerMultiUse"), Some(283));
    assert_eq!(pc.index_of("ServerProcessNetExecCommand"), Some(96));
    assert_eq!(pc.index_of("ClientDoMultiUse"), Some(132));
    assert_eq!(pc.index_of("ServerCheat"), Some(116));
    assert_eq!(pc.index_of("ServerExec"), Some(116));
    assert_eq!(pc.get_by_index(283).map(|d| d.name.as_str()), Some("ServerMultiUse"));

    let movement = find_gen_class("/Script/Engine.CharacterMovementComponent").unwrap();
    let mc = movement.build_inherited_class_net_cache();
    assert_eq!(mc.index_of("ServerMove"), Some(8));
    assert_eq!(mc.index_of("ClientAckGoodMove"), Some(2));
    assert_eq!(mc.index_of("ServerMoveWithRotation"), Some(15));

    // Direction classification sanity.
    let srv = find_gen_class("ShooterPlayerController").unwrap();
    let multi = srv.rpcs.iter().find(|r| r.name == "ServerMultiUse").unwrap();
    assert_eq!(gen_rpc_direction(multi), RpcDirection::Server);
    let client = srv.rpcs.iter().find(|r| r.name == "ClientDoMultiUse").unwrap();
    assert_eq!(gen_rpc_direction(client), RpcDirection::Client);
}

#[test]
fn every_generated_rpc_round_trips_wire_encode_decode() {
    let mut checked = 0usize;
    for spec in ALL_GEN_CLASSES {
        let cache = spec.build_inherited_class_net_cache();
        // Round-trip this class's OWN rpcs through its inherited cache.
        for rpc in spec.rpcs {
            let def = cache
                .get_by_index(rpc.field_net_index)
                .unwrap_or_else(|| panic!("{}::{} missing from inherited cache", spec.class_path, rpc.name));
            assert_eq!(def.name, rpc.name);
            let args: Vec<PropValue> = def.params.iter().map(|(_, ty)| sample_value(ty)).collect();
            let mut pm = PackageMapClient::new();
            let guid_cache = NetGuidCache::new();
            let (_reliable, bits) = cache
                .encode_rpc(&def.name, &args, &mut pm, &guid_cache)
                .unwrap_or_else(|e| panic!("encode {}::{}: {e}", spec.class_path, rpc.name));
            let mut reader = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
            let mut pm2 = PackageMapClient::new();
            let mut guid_cache2 = NetGuidCache::new();
            let dec = cache
                .decode_rpc(&mut reader, &mut pm2, &mut guid_cache2)
                .unwrap_or_else(|e| panic!("decode {}::{}: {e}", spec.class_path, rpc.name));
            assert_eq!(dec.function_name, rpc.name);
            assert_eq!(dec.field_net_index, rpc.field_net_index);
            assert_eq!(dec.args.len(), args.len(), "{}::{}", spec.class_path, rpc.name);
            for (got, want) in dec.args.iter().zip(args.iter()) {
                assert!(
                    got.net_eq(want),
                    "{}::{} round-trip mismatch: got {got:?} want {want:?}",
                    spec.class_path, rpc.name
                );
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 591);
}

/// Non-default sample per wire type (lossy quantized types keep the zero default so
/// bit-exact `net_eq` holds; GUID-typed object refs keep INVALID whose write is a
/// cache-free static path).
fn sample_value(ty: &PropType) -> PropValue {
    match ty {
        PropType::Bool => PropValue::Bool(true),
        PropType::Byte => PropValue::Byte(3),
        PropType::Enum { .. } => PropValue::Byte(2),
        PropType::Int8 => PropValue::Int8(7),
        PropType::Int16 => PropValue::Int16(7),
        PropType::Int32 => PropValue::Int32(7),
        PropType::Int64 => PropValue::Int64(7),
        PropType::UInt16 => PropValue::UInt16(7),
        PropType::UInt32 => PropValue::UInt32(7),
        PropType::UInt64 => PropValue::UInt64(7),
        PropType::Float => PropValue::Float(1.25),
        PropType::Double => PropValue::Double(1.25),
        PropType::Name => PropValue::Name(NetName::Hardcoded(1)),
        PropType::Str => PropValue::Str("ark".to_string()),
        PropType::Vector => PropValue::Vector(Vec3 { x: 1.0, y: 2.0, z: 3.0 }),
        PropType::Vector2D => PropValue::Vector2D(1.0, 2.0),
        PropType::Struct { fields, .. } => {
            PropValue::Struct(fields.iter().map(|(_, fty)| sample_value(fty)).collect())
        }
        PropType::DynamicArray(inner) => PropValue::Array(vec![sample_value(inner)]),
        other => other.default_value(),
    }
}

#[test]
fn blueprint_net_cache_inherits_parent_indices_and_appends_cooked_rpcs() {
    let parent = find_gen_class("/Script/ShooterGame.PrimalStructure")
        .unwrap()
        .build_inherited_class_net_cache();
    let parent_max = parent.max_field_index();
    let bp_fns = vec![
        BpRpcFunction {
            name: "ServerSPlusPull".to_string(),
            flags: 0x0022_0cc0,
            params: vec![("CommandName".to_string(), PropType::Name)],
        },
        BpRpcFunction {
            name: "MultiSPlusRefresh".to_string(),
            flags: 0x0002_4cc0,
            params: Vec::new(),
        },
    ];
    let cache = build_blueprint_net_cache("SPlusStructure_C", &parent, &bp_fns);
    // Parent indices preserved exactly.
    for def in &parent.functions {
        let idx = parent.index_of(&def.name).unwrap();
        assert_eq!(cache.index_of(&def.name), Some(idx), "parent rpc {}", def.name);
    }
    assert_eq!(cache.class_name, "SPlusStructure_C");
    // Cooked RPCs appended sequentially from the parent MaxIndex.
    assert_eq!(cache.index_of("ServerSPlusPull"), Some(parent_max));
    assert_eq!(cache.index_of("MultiSPlusRefresh"), Some(parent_max + 1));
    assert_eq!(cache.max_field_index(), parent_max + 2);
    // Appended RPC encodes/decodes through the new cache.
    let mut pm = PackageMapClient::new();
    let guid_cache = NetGuidCache::new();
    let (_r, bits) = cache
        .encode_rpc("ServerSPlusPull", &[PropValue::Name(NetName::Hardcoded(3))], &mut pm, &guid_cache)
        .unwrap();
    let mut reader = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
    let mut pm2 = PackageMapClient::new();
    let mut guid_cache2 = NetGuidCache::new();
    let dec = cache.decode_rpc(&mut reader, &mut pm2, &mut guid_cache2).unwrap();
    assert_eq!(dec.field_net_index, parent_max);
    assert!(dec.args[0].net_eq(&PropValue::Name(NetName::Hardcoded(3))));
}
