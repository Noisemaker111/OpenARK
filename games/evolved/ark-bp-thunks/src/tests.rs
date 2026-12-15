//! Comprehensive unit and integration tests for `ark-bp-thunks` verifying real bridges to
//! `ark-world`, `ark-physics`, `ark-movement`, `ark-ai`, `ark-gameplay`, `ark-mods-runtime`,
//! and `ark-native-diag`.

use crate::{ArkNativeHost, is_supported_thunk};
use ark_bpvm::{FText, Rotator, Transform, Value, Vec3, Vm, VmError, VmHost};
use ark_gameplay::status::Stat;
use ark_mods_runtime::ini::ServerConfig;
use ark_native_diag::boot_diag::{DiagEvent, DiagPayload, Severity, UnhandledKind};
use ark_physics::geometry::GeometryStore;
use ark_physics::{CollisionFilter, StaticSceneBuilder};
use std::collections::BTreeMap;

fn call(host: &mut ArkNativeHost, target: Option<ark_bpvm::ObjectId>, cls: Option<&str>, func: &str, mut args: Vec<Value>) -> (Option<Value>, Vec<Value>) {
    let res = host
        .call_native(target, cls, func, &mut args)
        .unwrap_or_else(|e| panic!("native call {cls:?}::{func} failed: {e}"));
    (res, args)
}

#[test]
fn actor_transform_timers_and_spatial_queries_backed_by_ark_world() {
    let mut host = ArkNativeHost::new();
    let dino = host.spawn_actor_at("PrimalDinoCharacter", Vec3::new(100.0, 200.0, 50.0), None);

    // K2_GetActorLocation & K2_SetActorLocation sync with ark-world::ObjectStore
    let (loc, _) = call(&mut host, Some(dino), Some("Actor"), "K2_GetActorLocation", vec![]);
    assert_eq!(loc, Some(Value::Vector(Vec3::new(100.0, 200.0, 50.0))));

    call(&mut host, Some(dino), Some("Actor"), "K2_SetActorLocation", vec![Value::Vector(Vec3::new(500.0, 0.0, 25.0))]);
    let (loc2, _) = call(&mut host, Some(dino), Some("Actor"), "K2_GetActorLocation", vec![]);
    assert_eq!(loc2, Some(Value::Vector(Vec3::new(500.0, 0.0, 25.0))));

    // Rotation & Forward vector
    call(&mut host, Some(dino), Some("Actor"), "SetActorRotation", vec![Value::Rotator(Rotator::new(0.0, 90.0, 0.0))]);
    let (fwd, _) = call(&mut host, Some(dino), Some("Actor"), "GetActorForwardVector", vec![]);
    let fv = fwd.unwrap().as_vector();
    assert!(fv.x.abs() < 1e-4 && (fv.y - 1.0).abs() < 1e-4 && fv.z.abs() < 1e-4);

    // K2_SetTimer / K2_IsTimerActive / K2_GetTimerRemainingTime / K2_ClearTimer via ark-world::TimerManager
    call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "K2_SetTimer",
        vec![Value::Object(Some(dino)), Value::Str("CheckFood".into()), Value::Float(2.0), Value::Bool(true)],
    );
    let (active, _) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "K2_IsTimerActive",
        vec![Value::Object(Some(dino)), Value::Str("CheckFood".into())],
    );
    assert_eq!(active, Some(Value::Bool(true)));

    host.tick_world(0.5);
    let (rem, _) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "K2_GetTimerRemainingTime",
        vec![Value::Object(Some(dino)), Value::Str("CheckFood".into())],
    );
    assert!(rem.unwrap().as_f32() > 1.0);

    call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "K2_ClearTimer",
        vec![Value::Object(Some(dino)), Value::Str("CheckFood".into())],
    );
    let (active_after, _) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "K2_IsTimerActive",
        vec![Value::Object(Some(dino)), Value::Str("CheckFood".into())],
    );
    assert_eq!(active_after, Some(Value::Bool(false)));

    // Spatial octree overlap
    let world_id = host.singleton_world;
    let (_, out_args) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "ServerOctreeOverlapActors",
        vec![
            Value::Array(Vec::new()),
            Value::Object(Some(world_id)),
            Value::Vector(Vec3::new(500.0, 0.0, 25.0)),
            Value::Float(100.0),
            Value::Int(0),
        ],
    );
    match &out_args[0] {
        Value::Array(found) => assert!(found.contains(&Value::Object(Some(dino)))),
        other => panic!("expected array, got {other:?}"),
    }
}

#[test]
fn physics_line_trace_and_break_hit_result_backed_by_ark_physics() {
    let mut host = ArkNativeHost::new();
    let mut geom = GeometryStore::new();
    let floor_shape = geom.add_box(ark_physics::Vec3::new(500.0, 500.0, 10.0));
    let mut builder = StaticSceneBuilder::new(geom);
    let ground_actor = host.spawn_actor_at("PrimalStructure", Vec3::new(0.0, 0.0, 0.0), None);
    builder.add_body(
        floor_shape,
        ark_physics::Transform::IDENTITY,
        CollisionFilter::block_all(),
        ground_actor.0 as u32,
    );
    host.set_physics_scene(builder.build());

    let world_id = host.singleton_world;
    let (hit_bool, out) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "LineTraceSingle_NEW",
        vec![
            Value::Object(Some(world_id)),
            Value::Vector(Vec3::new(0.0, 0.0, 200.0)),
            Value::Vector(Vec3::new(0.0, 0.0, -200.0)),
            Value::Byte(2), // Visibility
            Value::Bool(false),
            Value::Array(Vec::new()),
            Value::Byte(0),
            Value::None,
            Value::Bool(false),
        ],
    );
    assert_eq!(hit_bool, Some(Value::Bool(true)));

    // BreakHitResult extracts blocking_hit, impact_point (z == 10.0), and hit actor.
    let (_, broken) = call(
        &mut host,
        None,
        Some("GameplayStatics"),
        "BreakHitResult",
        vec![
            out[7].clone(),
            Value::Bool(false),
            Value::Bool(false),
            Value::Float(0.0),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Name("None".into()),
        ],
    );
    assert_eq!(broken[1], Value::Bool(true));
    assert!((broken[5].as_vector().z - 10.0).abs() < 1e-2);
    assert_eq!(broken[9], Value::Object(Some(ground_actor)));
}

#[test]
fn gameplay_status_damage_buffs_and_inventory_backed_by_ark_gameplay() {
    let mut host = ArkNativeHost::new();
    let player = host.spawn_actor_at("ShooterCharacter", Vec3::ZERO, None);

    // Status component: health defaults to 100.0 on human_player
    let (hp0, _) = call(&mut host, Some(player), Some("PrimalCharacterStatusComponent"), "BPGetCurrentStatusValue", vec![Value::Byte(Stat::Health.index() as u8)]);
    assert_eq!(hp0, Some(Value::Float(100.0)));

    // ApplyDamage via GameplayStatics -> ark-gameplay::combat::resolve_damage
    let (dealt, _) = call(
        &mut host,
        None,
        Some("GameplayStatics"),
        "ApplyDamage",
        vec![Value::Object(Some(player)), Value::Float(35.0), Value::Object(None), Value::Object(None), Value::Class(None)],
    );
    assert_eq!(dealt, Some(Value::Float(35.0)));

    let (hp1, _) = call(&mut host, Some(player), Some("PrimalCharacterStatusComponent"), "BPGetCurrentStatusValue", vec![Value::Byte(Stat::Health.index() as u8)]);
    assert_eq!(hp1, Some(Value::Float(65.0)));

    // Buffs: StaticAddBuff / HasBuff / GetBuff / BPDeactivate
    let (buff_val, _) = call(
        &mut host,
        None,
        Some("PrimalBuff"),
        "StaticAddBuff",
        vec![
            Value::Class(Some("Buff_MedBrew_C".into())),
            Value::Object(Some(player)),
            Value::Object(None),
            Value::Object(None),
            Value::Bool(false),
        ],
    );
    let buff_id = buff_val.unwrap().as_object().expect("buff spawned");
    let (has_b, _) = call(&mut host, Some(player), Some("PrimalCharacter"), "HasBuff", vec![Value::Class(Some("Buff_MedBrew_C".into()))]);
    assert_eq!(has_b, Some(Value::Bool(true)));

    call(&mut host, Some(buff_id), Some("PrimalBuff"), "BPDeactivate", vec![]);
    let (has_b2, _) = call(&mut host, Some(player), Some("PrimalCharacter"), "HasBuff", vec![Value::Class(Some("Buff_MedBrew_C".into()))]);
    assert_eq!(has_b2, Some(Value::Bool(false)));
    // UE 4.5 deferred pending-kill: IsValid is immediately false, yet in-frame property reads stay valid until end-of-tick flush.
    let (valid_after, _) = call(&mut host, None, Some("KismetSystemLibrary"), "IsValid", vec![Value::Object(Some(buff_id))]);
    assert_eq!(valid_after, Some(Value::Bool(false)));
    assert!(host.get_property(buff_id, "bHidden").is_ok());
    assert_eq!(host.flush_pending_kill(), 1);
    assert!(host.get_property(buff_id, "bHidden").is_err());

    // Inventory: BPIncrementItemTemplateQuantity + GetItemTemplateQuantity + CustomItemData
    call(
        &mut host,
        Some(player),
        Some("PrimalInventoryComponent"),
        "BPIncrementItemTemplateQuantity",
        vec![
            Value::Class(Some("PrimalItemResource_MetalIngot_C".into())),
            Value::Int(42),
            Value::Bool(true),
            Value::Bool(false),
        ],
    );
    let (qty, _) = call(
        &mut host,
        Some(player),
        Some("PrimalInventoryComponent"),
        "GetItemTemplateQuantity",
        vec![Value::Class(Some("PrimalItemResource_MetalIngot_C".into()))],
    );
    assert_eq!(qty, Some(Value::Int(42)));

    let (item_val, _) = call(
        &mut host,
        Some(player),
        Some("PrimalInventoryComponent"),
        "FindItemOfTemplate",
        vec![Value::Class(Some("PrimalItemResource_MetalIngot_C".into()))],
    );
    let item_id = item_val.unwrap().as_object().expect("item found");
    let mut custom_fields = BTreeMap::new();
    custom_fields.insert("CustomDataName".into(), Value::Name("SPlusPull".into()));
    custom_fields.insert("CustomDataFloats".into(), Value::Array(vec![Value::Float(99.5)]));
    let custom_struct = Value::Struct { type_name: "CustomItemData".into(), fields: custom_fields };
    call(&mut host, Some(item_id), Some("PrimalItem"), "SetCustomItemData", vec![custom_struct.clone()]);
    let (got_ok, got_args) = call(
        &mut host,
        Some(item_id),
        Some("PrimalItem"),
        "GetCustomItemData",
        vec![Value::Name("SPlusPull".into()), Value::None],
    );
    assert_eq!(got_ok, Some(Value::Bool(true)));
    assert_eq!(got_args[1], custom_struct);
}

#[test]
fn ai_blackboard_movement_and_mods_ini_bridges() {
    let mut host = ArkNativeHost::new();
    host.mods.config = ServerConfig::from_ini_texts(
        "[StructuresPlus]\nPullResourceRadius=12500.5\nAllowIntakeToPlaceWithoutWater=true\n",
        "",
        None,
    );

    let gm_id = host.singleton_game_mode;
    let (rad, _) = call(
        &mut host,
        Some(gm_id),
        Some("ShooterGameMode"),
        "GetFloatOptionIni",
        vec![Value::Str("StructuresPlus".into()), Value::Str("PullResourceRadius".into())],
    );
    assert_eq!(rad, Some(Value::Float(12500.5)));

    let (allow, _) = call(
        &mut host,
        Some(gm_id),
        Some("ShooterGameMode"),
        "GetBoolOptionIni",
        vec![Value::Str("StructuresPlus".into()), Value::Str("AllowIntakeToPlaceWithoutWater".into())],
    );
    assert_eq!(allow, Some(Value::Bool(true)));

    // AI Blackboard + DinoAIController
    let dino = host.spawn_actor_at("PrimalDinoCharacter", Vec3::ZERO, None);
    let ai = host.spawn_actor_at("PrimalDinoAIController", Vec3::ZERO, None);
    let prey = host.spawn_actor_at("ShooterCharacter", Vec3::new(300.0, 0.0, 0.0), None);
    host.possess(ai, dino);

    call(&mut host, Some(ai), Some("PrimalDinoAIController"), "SetTarget", vec![Value::Object(Some(prey))]);
    let (tgt, _) = call(&mut host, Some(ai), Some("PrimalDinoAIController"), "GetTarget", vec![]);
    assert_eq!(tgt, Some(Value::Object(Some(prey))));

    let (bb_tgt, _) = call(
        &mut host,
        None,
        Some("BTFunctionLibrary"),
        "GetBlackboardValueAsActor",
        vec![Value::Object(Some(ai)), Value::Name("Target".into())],
    );
    assert_eq!(bb_tgt, Some(Value::Object(Some(prey))));

    // Movement velocity + impulse via ark-movement
    call(&mut host, Some(dino), Some("PrimalCharacter"), "BPNetSetCharacterMovementVelocity", vec![Value::Vector(Vec3::new(100.0, 0.0, 0.0))]);
    call(&mut host, Some(dino), Some("PrimalCharacter"), "BPNetAddCharacterMovementImpulse", vec![Value::Vector(Vec3::new(0.0, 50.0, 20.0))]);
    let (vel, _) = call(&mut host, Some(dino), Some("PrimalDinoCharacter"), "GetDinoVelocity", vec![]);
    assert_eq!(vel, Some(Value::Vector(Vec3::new(100.0, 50.0, 20.0))));
}

#[test]
fn math_ext_text_format_and_deferred_spawn_roundtrip() {
    let mut host = ArkNativeHost::new();

    // Deferred actor spawn
    let spawn_tf = Transform {
        rotation: ark_bpvm::Quat::IDENTITY,
        translation: Vec3::new(10.0, 20.0, 30.0),
        scale3d: Vec3::new(2.0, 2.0, 2.0),
    };
    let world_id = host.singleton_world;
    let (spawned, _) = call(
        &mut host,
        None,
        Some("GameplayStatics"),
        "BeginSpawningActorFromClass",
        vec![
            Value::Object(Some(world_id)),
            Value::Class(Some("PrimalStructure".into())),
            Value::Transform(spawn_tf),
            Value::Bool(true),
        ],
    );
    let actor_id = spawned.unwrap().as_object().expect("spawned");
    call(&mut host, None, Some("GameplayStatics"), "FinishSpawningActor", vec![Value::Object(Some(actor_id)), Value::Transform(spawn_tf)]);
    assert_eq!(host.get_actor_location(actor_id), Vec3::new(10.0, 20.0, 30.0));
    assert!(host.is_a(actor_id, "Actor"));
    assert!(host.is_a(actor_id, "PrimalStructure"));

    // KismetTextLibrary::Format
    let mut fmt_arg = BTreeMap::new();
    fmt_arg.insert("ArgumentName".into(), Value::Str("Qty".into()));
    fmt_arg.insert("ArgumentValueType".into(), Value::Byte(0));
    fmt_arg.insert("ArgumentValueInt".into(), Value::Int(7));
    let (txt, _) = call(
        &mut host,
        None,
        Some("KismetTextLibrary"),
        "Format",
        vec![
            Value::Text(FText::from_string("Crafted {Qty} ingots")),
            Value::Array(vec![Value::Struct { type_name: "FormatArgumentData".into(), fields: fmt_arg }]),
        ],
    );
    assert_eq!(txt, Some(Value::Text(FText::from_string("Crafted 7 ingots"))));

    // Deterministic RNG & FMod
    let (r1, _) = call(&mut host, None, Some("KismetMathLibrary"), "RandomFloatInRange", vec![Value::Float(5.0), Value::Float(10.0)]);
    let rf = r1.unwrap().as_f32();
    assert!((5.0..=10.0).contains(&rf));

    let (q, fmod_args) = call(&mut host, None, Some("KismetMathLibrary"), "FMod", vec![Value::Float(7.5), Value::Float(2.0), Value::Float(0.0)]);
    assert_eq!(q, Some(Value::Int(3)));
    assert!((fmod_args[2].as_f32() - 1.5).abs() < 1e-5);
}

#[test]
fn missing_thunk_telemetry_matches_boot_diag_schema() {
    let mut host = ArkNativeHost::new();
    let actor = host.spawn_actor_at("PrimalDinoCharacter", Vec3::ZERO, None);
    let vm = Vm::new();

    host.set_active_caller(Some("Dodo_Character_BP_C::DoExoticMove"), Some("/Game/Dodo.uasset"));
    let err = vm.call_by_name(&mut host, actor, "TotallyUnimplementedWildcardNative", &mut []).unwrap_err();
    assert!(matches!(err, VmError::FunctionNotFound { .. }));
    let _ = vm.call_by_name(&mut host, actor, "TotallyUnimplementedWildcardNative", &mut []);
    host.set_active_caller(None, None);

    let tracker = host.missing_thunks();
    assert_eq!(tracker.total_calls(), 2);
    assert_eq!(tracker.unique_count(), 1);

    let jsonl = tracker.to_diag_jsonl(1234, Severity::Warn);
    let line = jsonl.lines().next().expect("one JSONL line");
    let parsed = DiagEvent::from_jsonl_line(line).expect("valid boot_diag JSONL");
    assert_eq!(parsed.ts_ms, 1234);
    match parsed.payload {
        DiagPayload::Unhandled(u) => {
            assert_eq!(u.kind, UnhandledKind::Thunk);
            assert_eq!(u.count, 2);
            assert_eq!(u.symbol, "PrimalDinoCharacter:TotallyUnimplementedWildcardNative");
            assert_eq!(u.package.as_deref(), Some("/Game/Dodo.uasset"));
            assert!(u.context.as_deref().unwrap_or("").contains("Dodo_Character_BP_C::DoExoticMove"));
        }
        other => panic!("expected Unhandled event, got {other:?}"),
    }
}

#[test]
fn top_census_thunks_are_registered() {
    for (cls, func) in [
        ("Actor", "K2_GetActorLocation"),
        ("Actor", "FlushNetDormancy"),
        ("Actor", "K2_GetWorld"),
        ("Actor", "MulticastProperty"),
        ("Actor", "HasAuthority"),
        ("KismetSystemLibrary", "IsServer"),
        ("KismetSystemLibrary", "IsDedicatedServer"),
        ("KismetSystemLibrary", "GetGameTimeInSeconds"),
        ("KismetSystemLibrary", "K2_SetTimer"),
        ("KismetSystemLibrary", "LineTraceSingle_NEW"),
        ("GameplayStatics", "BreakHitResult"),
        ("GameplayStatics", "GetGameMode"),
        ("GameplayStatics", "BeginSpawningActorFromClass"),
        ("GameplayStatics", "ApplyDamage"),
        ("PrimalDinoCharacter", "BPIsTamed"),
        ("PrimalBuff", "StaticAddBuff"),
        ("PrimalCharacterStatusComponent", "BPGetCurrentStatusValue"),
        ("PrimalInventoryComponent", "BPIncrementItemTemplateQuantity"),
        ("VictoryCore", "GetNetworkTimeInSeconds"),
        ("VictoryCore", "ServerOctreeOverlapActors"),
        ("ShooterGameMode", "GetFloatOptionIni"),
        ("StructuresPlus", "SP_MessageClient"),
    ] {
        assert!(is_supported_thunk(Some(cls), func), "expected {cls}:{func} to be supported");
    }
}
