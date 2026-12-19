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

    // Spatial octree overlap: UVictoryCore::ServerOctreeOverlapActors @ 0x1412871e0
    // (UWorld*, Origin, Radius, Group, bIncludeHibernated) -> TArray<AActor*>
    let world_id = host.singleton_world;
    let (overlap_res, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "ServerOctreeOverlapActors",
        vec![
            Value::Object(Some(world_id)),
            Value::Vector(Vec3::new(500.0, 0.0, 25.0)),
            Value::Float(100.0),
            Value::Byte(0),
            Value::Bool(false),
        ],
    );
    match overlap_res {
        Some(Value::Array(found)) => assert!(found.contains(&Value::Object(Some(dino)))),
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

    // UE 4.5 UGameplayStatics::BreakHitResult @ 0x142546800 (11 params):
    // [0]=Hit, [1]=Location, [2]=Normal, [3]=ImpactPoint, [4]=ImpactNormal,
    // [5]=PhysMat, [6]=HitActor, [7]=HitComponent, [8]=HitBoneName, [9]=HitItem, [10]=bBlockingHit
    let (_, broken) = call(
        &mut host,
        None,
        Some("GameplayStatics"),
        "BreakHitResult",
        vec![
            out[7].clone(),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::ZERO),
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Name("None".into()),
            Value::Int(-1),
            Value::Bool(false),
        ],
    );
    assert!((broken[3].as_vector().z - 10.0).abs() < 1e-2);
    assert_eq!(broken[6], Value::Object(Some(ground_actor)));
    assert_eq!(broken[10], Value::Bool(true));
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
        // Stage 88.25 mod singleton & top missing mod thunks
        ("VictoryCore", "StringReferenceToClass"),
        ("VictoryCore", "ClassRefToObjectRef"),
        ("VictoryCore", "GetObjectPathName"),
        ("VictoryCore", "GetClassPathName"),
        ("VictoryCore", "BPLoadClass"),
        ("VictoryCore", "GetSpecialActorList"),
        ("VictoryCore", "GetPrimaryWorld"),
        ("VictoryCore", "GetGroundLocation"),
        ("ShooterPlayerState", "HasEngram"),
        ("ShooterPlayerState", "ServerUnlockEngram"),
        ("ShooterGameState", "GetNetworkTimeDelta"),
        ("ShooterGameState", "IsEngramClassHidden"),
        ("ShooterGameMode", "TryGetIntOptionIni"),
        ("ShooterGameMode", "InitOptionBool"),
        ("ShooterGameMode", "AreTribesAllied"),
        ("PrimalItem", "BPGetItemID"),
        ("PrimalItem", "BPMatchesItemID"),
        ("PrimalInventoryComponent", "AddItemObjectEx"),
        ("PrimalInventoryComponent", "FindAllItemsOfType"),
        ("PrimalStructureDoor", "GetDoorState"),
        ("PrimalStructureDoor", "BPSetDoorState"),
        ("KismetMathLibrary", "MaxOfIntArray"),
        ("KismetArrayLibrary", "Array_Shuffle"),
        ("KismetStringLibrary", "GetCharacterAsNumber"),
    ] {
        assert!(is_supported_thunk(Some(cls), func), "expected {cls}:{func} to be supported");
    }
}

#[test]
fn decompile_audit_victorycore_time_traces_and_curves() {
    let mut host = ArkNativeHost::new();
    let w = host.singleton_world;
    host.tick_world(10.0);

    // UVictoryCore::IsTimeSince @ 0x1412927c0: 4th param is bAllowZero; strict > check.
    let (ok_zero_allowed, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsTimeSince",
        vec![Value::Object(Some(w)), Value::Double(0.0), Value::Float(999.0), Value::Bool(true)],
    );
    assert_eq!(ok_zero_allowed, Some(Value::Bool(true)));
    let (ok_zero_disallowed, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsTimeSince",
        vec![Value::Object(Some(w)), Value::Double(0.0), Value::Float(999.0), Value::Bool(false)],
    );
    assert_eq!(ok_zero_disallowed, Some(Value::Bool(false)));
    // Strict >: elapsed == 10.0, duration == 10.0 -> false; duration == 9.9 -> true.
    let (eq_dur, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsTimeSince",
        vec![Value::Object(Some(w)), Value::Double(0.0), Value::Float(10.0), Value::Bool(false)],
    );
    assert_eq!(eq_dur, Some(Value::Bool(false)));
    let (lt_dur, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsTimeSince",
        vec![Value::Object(Some(w)), Value::Double(0.0), Value::Float(9.5), Value::Bool(false)],
    );
    assert_eq!(lt_dur, Some(Value::Bool(true)));
    // Null world returns false.
    let (null_w, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsTimeSince",
        vec![Value::Object(None), Value::Double(0.0), Value::Float(1.0), Value::Bool(true)],
    );
    assert_eq!(null_w, Some(Value::Bool(false)));

    // TimeSince_Network @ 0x141292750 returns f32 (Float).
    let (tsn, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "TimeSince_Network",
        vec![Value::Object(Some(w)), Value::Double(4.0)],
    );
    assert!(matches!(tsn, Some(Value::Float(v)) if (v - 6.0).abs() < 1e-4));

    // AShooterGameState::GetNetworkTimeDelta @ 0x140d8e610
    let gs = host.singleton_game_state;
    let (d_past, _) = call(
        &mut host,
        None,
        Some("ShooterGameState"),
        "GetNetworkTimeDelta",
        vec![Value::Object(Some(gs)), Value::Double(3.5), Value::Bool(false)],
    );
    assert!(matches!(d_past, Some(Value::Double(v)) if (v - 6.5).abs() < 1e-6));
    let (d_future, _) = call(
        &mut host,
        None,
        Some("ShooterGameState"),
        "GetNetworkTimeDelta",
        vec![Value::Object(Some(gs)), Value::Double(15.0), Value::Bool(true)],
    );
    assert!(matches!(d_future, Some(Value::Double(v)) if (v - 5.0).abs() < 1e-6));

    // UKismetSystemLibrary::execIsRunningOnServer @ 0x1429e2890 & execCanRunCosmeticEvents @ 0x1429ed4c0
    let (_, srv_out) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "IsRunningOnServer",
        vec![Value::Object(Some(w)), Value::Byte(99)],
    );
    assert_eq!(srv_out[1], Value::Byte(0)); // 0 = True (server)
    let (_, cos_out) = call(
        &mut host,
        None,
        Some("KismetSystemLibrary"),
        "CanRunCosmeticEvents",
        vec![Value::Object(Some(w)), Value::Byte(99)],
    );
    assert_eq!(cos_out[1], Value::Byte(1)); // 1 = False (dedicated server skips cosmetics)

    // UVictoryCore::IsChildOfClasses @ 0x141292140 returns int index or -1
    let (idx_hit, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsChildOfClasses",
        vec![
            Value::Class(Some("PrimalDinoCharacter".into())),
            Value::Array(vec![
                Value::Class(Some("PrimalStructure".into())),
                Value::Class(Some("PrimalCharacter".into())),
            ]),
        ],
    );
    assert_eq!(idx_hit, Some(Value::Int(1)));
    let (idx_miss, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "IsChildOfClasses",
        vec![
            Value::Class(Some("PrimalDinoCharacter".into())),
            Value::Array(vec![Value::Class(Some("PrimalStructure".into()))]),
        ],
    );
    assert_eq!(idx_miss, Some(Value::Int(-1)));

    // UVictoryCore::SortActorsByDistance @ 0x14129eb80: (Origin, Actors) -> sorted array without nulls
    let a_far = host.spawn_actor_at("Actor", Vec3::new(500.0, 0.0, 0.0), None);
    let a_near = host.spawn_actor_at("Actor", Vec3::new(50.0, 0.0, 0.0), None);
    let (sorted, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "SortActorsByDistance",
        vec![
            Value::Vector(Vec3::ZERO),
            Value::Array(vec![Value::Object(Some(a_far)), Value::Object(None), Value::Object(Some(a_near))]),
        ],
    );
    assert_eq!(
        sorted,
        Some(Value::Array(vec![Value::Object(Some(a_near)), Value::Object(Some(a_far))]))
    );

    // UVictoryCore::MapRangeToCurveClamped @ 0x14127f520 & UKismetMathLibrary::MapRange @ 0x1429bd000
    let (unclamped, _) = call(
        &mut host,
        None,
        Some("KismetMathLibrary"),
        "MapRange",
        vec![Value::Float(15.0), Value::Float(0.0), Value::Float(10.0), Value::Float(0.0), Value::Float(100.0)],
    );
    assert!((unclamped.unwrap().as_f32() - 150.0).abs() < 1e-3);
    let (curved_lin, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "MapRangeToCurveClamped",
        vec![
            Value::Float(5.0),
            Value::Float(0.0),
            Value::Float(10.0),
            Value::Float(100.0),
            Value::Float(200.0),
            Value::Byte(0), // Linear
        ],
    );
    assert!((curved_lin.unwrap().as_f32() - 150.0).abs() < 1e-3);

    // FQuat::Rotator @ 0x141ef41e0 round-trip with nonzero pitch, yaw, roll
    let orig = Rotator::new(25.0, -45.0, 15.0);
    let q = crate::math_ext::rotator_to_quat(orig);
    let back = crate::math_ext::quat_to_rotator(q);
    assert!((back.pitch - orig.pitch).abs() < 1e-2, "pitch mismatch: {back:?}");
    assert!((back.yaw - orig.yaw).abs() < 1e-2, "yaw mismatch: {back:?}");
    assert!((back.roll - orig.roll).abs() < 1e-2, "roll mismatch: {back:?}");

    // UVictoryCore::BPFastTrace @ 0x1412812f0 (true = clear, false = blocked) + VTraceSingleBP @ 0x14128cdd0 + GetGroundLocation @ 0x141286130
    let mut geom = GeometryStore::new();
    let wall = geom.add_box(ark_physics::Vec3::new(500.0, 500.0, 10.0));
    let mut builder = StaticSceneBuilder::new(geom);
    let floor_id = host.spawn_actor_at("PrimalStructure", Vec3::ZERO, None);
    builder.add_body(wall, ark_physics::Transform::IDENTITY, CollisionFilter::block_all(), floor_id.0 as u32);
    host.set_physics_scene(builder.build());

    let (blocked, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "BPFastTrace",
        vec![
            Value::Object(Some(w)),
            Value::Vector(Vec3::new(0.0, 0.0, -100.0)),
            Value::Vector(Vec3::new(0.0, 0.0, 100.0)),
            Value::Object(None),
            Value::Float(0.0),
        ],
    );
    assert_eq!(blocked, Some(Value::Bool(false))); // blocked -> false
    let (clear, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "BPFastTrace",
        vec![
            Value::Object(Some(w)),
            Value::Vector(Vec3::new(0.0, 0.0, 200.0)),
            Value::Vector(Vec3::new(0.0, 0.0, 100.0)),
            Value::Object(None),
            Value::Float(0.0),
        ],
    );
    assert_eq!(clear, Some(Value::Bool(true))); // clear -> true

    let (vt_ok, vt_out) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "VTraceSingleBP",
        vec![
            Value::Object(Some(w)),
            Value::None,
            Value::Vector(Vec3::new(0.0, 0.0, 100.0)),
            Value::Vector(Vec3::new(0.0, 0.0, -100.0)),
            Value::Byte(2),
            Value::Int(0),
            Value::Name("None".into()),
            Value::Bool(false),
            Value::Object(None),
            Value::Float(0.0),
        ],
    );
    assert_eq!(vt_ok, Some(Value::Bool(true)));
    assert_eq!(vt_out[1].get_struct_field("Actor"), Value::Object(Some(floor_id)));

    let (gl_ok, gl_out) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "GetGroundLocation",
        vec![
            Value::Object(Some(w)),
            Value::Vector(Vec3::ZERO),
            Value::Vector(Vec3::new(0.0, 0.0, 0.0)),
            Value::Vector(Vec3::new(0.0, 0.0, 100.0)),
            Value::Vector(Vec3::new(0.0, 0.0, -100.0)),
        ],
    );
    assert_eq!(gl_ok, Some(Value::Bool(true)));
    assert!((gl_out[1].as_vector().z - 10.0).abs() < 1e-2);
}

#[test]
fn decompile_audit_ini_primal_inventory_and_mod_singletons() {
    let mut host = ArkNativeHost::new();
    host.mods.config = ServerConfig::from_ini_texts(
        "[ServerSettings]\nServerPVE=true\nSharedKey=from_server\n[StructuresPlus]\nPullRange=5000\nEnableFlag=Yes\n",
        "[/script/shootergame.shootergamemode]\nOverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_TekTurret_C\",EngramHidden=true)\n",
        None,
    );
    let gm = host.singleton_game_mode;
    let gs = host.singleton_game_state;
    let w = host.singleton_world;

    // AShooterGameMode::GetStringOption @ 0x140cdc050 (2-arg Section, Option) — no ServerSettings leak!
    let (s_miss, _) = call(
        &mut host,
        Some(gm),
        Some("ShooterGameMode"),
        "GetStringOption",
        vec![Value::Str("StructuresPlus".into()), Value::Str("SharedKey".into())],
    );
    assert_eq!(s_miss, Some(Value::Str(String::new())));
    let (s_hit, _) = call(
        &mut host,
        Some(gm),
        Some("ShooterGameMode"),
        "GetStringOption",
        vec![Value::Str("StructuresPlus".into()), Value::Str("PullRange".into())],
    );
    assert_eq!(s_hit, Some(Value::Str("5000".into())));

    // TryGetIntOptionIni @ 0x140cdbcb0 & FCString::ToBool ("Yes" -> true)
    let (try_ok, try_out) = call(
        &mut host,
        Some(gm),
        Some("ShooterGameMode"),
        "TryGetIntOptionIni",
        vec![Value::Str("StructuresPlus".into()), Value::Str("PullRange".into()), Value::Int(-1)],
    );
    assert_eq!(try_ok, Some(Value::Bool(true)));
    assert_eq!(try_out[2], Value::Int(5000));
    let (b_yes, _) = call(
        &mut host,
        Some(gm),
        Some("ShooterGameMode"),
        "GetBoolOptionIni",
        vec![Value::Str("StructuresPlus".into()), Value::Str("EnableFlag".into()), Value::Bool(false)],
    );
    assert_eq!(b_yes, Some(Value::Bool(true)));

    // IsPVEServer @ 0x141292480 & IsEngramClassHidden @ 0x140d96090 & PlayerState engrams
    let (pve, _) = call(&mut host, None, Some("VictoryCore"), "IsPVEServer", vec![Value::Object(Some(w))]);
    assert_eq!(pve, Some(Value::Bool(true)));
    let (hidden, _) = call(
        &mut host,
        Some(gs),
        Some("ShooterGameState"),
        "IsEngramClassHidden",
        vec![Value::Class(Some("EngramEntry_TekTurret_C".into()))],
    );
    assert_eq!(hidden, Some(Value::Bool(true)));

    let ps = host.spawn_actor_at("ShooterPlayerState", Vec3::ZERO, None);
    call(&mut host, Some(ps), Some("ShooterPlayerState"), "ServerUnlockEngram", vec![Value::Class(Some("PrimalItem_TekRifle_C".into())), Value::Bool(false), Value::Bool(false)]);
    let (has_en, _) = call(&mut host, Some(ps), Some("ShooterPlayerState"), "HasEngram", vec![Value::Class(Some("PrimalItem_TekRifle_C".into()))]);
    assert_eq!(has_en, Some(Value::Bool(true)));
    call(&mut host, Some(ps), Some("ShooterPlayerState"), "DoRespec", vec![Value::Object(None), Value::Object(None), Value::Bool(false)]);
    let (has_en2, _) = call(&mut host, Some(ps), Some("ShooterPlayerState"), "HasEngram", vec![Value::Class(Some("PrimalItem_TekRifle_C".into()))]);
    assert_eq!(has_en2, Some(Value::Bool(false)));

    // APrimalCharacter::IsWildSlow @ 0x1404fa6f0 & GetBuffs @ 0x14052e890 (out param) & ModifyCurrentStatusValue bSetValue @ 0x14056be90
    let wild_dino = host.spawn_actor_at("PrimalDinoCharacter", Vec3::ZERO, None);
    let (is_wild, _) = call(&mut host, Some(wild_dino), Some("PrimalCharacter"), "IsWildSlow", vec![]);
    assert_eq!(is_wild, Some(Value::Bool(true)));
    call(&mut host, Some(wild_dino), Some("PrimalDinoCharacter"), "TameDino", vec![Value::Object(None), Value::Bool(true), Value::Int(50_005), Value::Bool(false), Value::Bool(false), Value::Bool(false)]);
    let (is_wild2, _) = call(&mut host, Some(wild_dino), Some("PrimalCharacter"), "IsWildSlow", vec![]);
    assert_eq!(is_wild2, Some(Value::Bool(false)));

    let (buff_v, _) = call(
        &mut host,
        None,
        Some("PrimalBuff"),
        "StaticAddBuff",
        vec![Value::Class(Some("Buff_Shiny_C".into())), Value::Object(Some(wild_dino)), Value::Object(None), Value::Object(None), Value::Bool(false)],
    );
    let buff_id = buff_v.unwrap().as_object().expect("buff added");
    let (_, buffs_out) = call(&mut host, Some(wild_dino), Some("PrimalCharacter"), "GetBuffs", vec![Value::Array(Vec::new())]);
    assert_eq!(buffs_out[0], Value::Array(vec![Value::Object(Some(buff_id))]));

    let (set_hp, _) = call(
        &mut host,
        Some(wild_dino),
        Some("PrimalCharacterStatusComponent"),
        "ModifyCurrentStatusValue",
        vec![
            Value::Byte(Stat::Health.index() as u8),
            Value::Float(123.0),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true), // bSetValue = true
        ],
    );
    assert_eq!(set_hp, Some(Value::Float(123.0)));

    // UPrimalItem::BPGetItemID @ 0x14082a2b0 & BPMatchesItemID @ 0x14082a2f0 & GetItemWeight @ 0x1407cd430
    let (added_item, _) = call(
        &mut host,
        Some(wild_dino),
        Some("PrimalInventoryComponent"),
        "AddItem",
        vec![Value::Class(Some("PrimalItemResource_Stone_C".into())), Value::Int(10)],
    );
    let item_obj = added_item.unwrap().as_object().expect("item");
    let (_, id_out) = call(&mut host, Some(item_obj), Some("PrimalItem"), "BPGetItemID", vec![Value::Int(0), Value::Int(0)]);
    let (id_match, _) = call(&mut host, Some(item_obj), Some("PrimalItem"), "BPMatchesItemID", vec![id_out[0].clone(), id_out[1].clone()]);
    assert_eq!(id_match, Some(Value::Bool(true)));
    let (w_all, _) = call(&mut host, Some(item_obj), Some("PrimalItem"), "GetItemWeight", vec![Value::Bool(false), Value::Bool(false)]);
    let (w_one, _) = call(&mut host, Some(item_obj), Some("PrimalItem"), "GetItemWeight", vec![Value::Bool(true), Value::Bool(false)]);
    assert!((w_all.unwrap().as_f32() - 1.0).abs() < 1e-4);
    assert!((w_one.unwrap().as_f32() - 0.1).abs() < 1e-4);

    // VictoryCore mod singleton helpers: StringReferenceToClass, MaxOfIntArray, GetCharacterAsNumber, SP_GetSpecialMenuColor
    let (cls_ref, _) = call(
        &mut host,
        None,
        Some("VictoryCore"),
        "StringReferenceToClass",
        vec![Value::Str("Blueprint'/Game/Mods/StructuresPlus/SPlusGlobalActor.SPlusGlobalActor_C'".into())],
    );
    assert_eq!(cls_ref, Some(Value::Class(Some("SPlusGlobalActor_C".into()))));

    let (_, max_out) = call(
        &mut host,
        None,
        Some("KismetMathLibrary"),
        "MaxOfIntArray",
        vec![Value::Array(vec![Value::Int(4), Value::Int(19), Value::Int(7)]), Value::Int(-1), Value::Int(0)],
    );
    assert_eq!(max_out[1], Value::Int(1));
    assert_eq!(max_out[2], Value::Int(19));

    let (ch_num, _) = call(
        &mut host,
        None,
        Some("KismetStringLibrary"),
        "GetCharacterAsNumber",
        vec![Value::Str("ARK".into()), Value::Int(1)],
    );
    assert_eq!(ch_num, Some(Value::Int(i32::from(b'R'))));

    let (sp_col, _) = call(&mut host, None, Some("StructuresPlus"), "SP_GetSpecialMenuColor", vec![]);
    let (r, g, b, a_ch) = crate::math_ext::as_linear_color(&sp_col.unwrap());
    assert!((r - 0.5).abs() < 1e-5 && (g - 1.0).abs() < 1e-5 && (b - 0.5).abs() < 1e-5 && (a_ch - 1.0).abs() < 1e-5);

    // BeginSpawningActorFromClass @ 0x1425459a0: null class returns None
    let (null_spawn, _) = call(
        &mut host,
        None,
        Some("GameplayStatics"),
        "BeginSpawningActorFromClass",
        vec![Value::Object(Some(w)), Value::Class(None), Value::Transform(Transform::IDENTITY), Value::Bool(false)],
    );
    assert_eq!(null_spawn, Some(Value::Object(None)));
}

#[test]
fn blueprint_item_calls_target_the_same_stack_as_the_wire_id() {
    use ark_gameplay::inventory::PrimalItem;
    let mut host = ArkNativeHost::new();
    let inv = host.spawn_actor_at("PrimalInventoryComponent", Vec3::ZERO, None);
    // Two real-width keys whose words are reversed. A roundtrip through
    // two backwards helpers used to pass while choosing the wrong stack.
    let id = 0x12345678_89abcdef;
    let other = 0x89abcdef_12345678;
    for key in [id, other] {
        host.ensure_inventory(inv)
            .items
            .push(PrimalItem::resource(key, "Stone", 1, 1, 0.1));
    }
    let obj = host.ensure_item_object(inv, id, "Stone");
    let lo = Value::Int(0x89abcdef_u32 as i32);
    let hi = Value::Int(0x12345678);
    let pair = vec![lo.clone(), hi.clone()];
    let (_, values) = call(
        &mut host,
        Some(obj),
        Some("PrimalItem"),
        "BPGetItemID",
        vec![Value::Int(0); 2],
    );
    assert_eq!(values, pair);
    let (found, _) = call(
        &mut host,
        Some(inv),
        Some("PrimalInventoryComponent"),
        "BPFindItemWithID",
        pair,
    );
    assert_eq!(found, Some(Value::Object(Some(obj))));
    let (wrong, _) = call(
        &mut host,
        Some(obj),
        Some("PrimalItem"),
        "BPMatchesItemID",
        vec![hi.clone(), lo.clone()],
    );
    assert_eq!(wrong, Some(Value::Bool(false)));
    let key = Value::Struct {
        type_name: "ItemNetID".into(),
        fields: BTreeMap::from([("ItemID1".into(), lo), ("ItemID2".into(), hi)]),
    };
    for (equipped, both, expected) in [(false, false, Some(obj)), (true, false, None), (true, true, Some(obj))] {
        let (found, _) = call(
            &mut host,
            Some(inv),
            Some("PrimalInventoryComponent"),
            "FindItem",
            vec![key.clone(), Value::Bool(equipped), Value::Bool(both)],
        );
        assert_eq!(found, Some(Value::Object(expected)));
    }
    let (removed, _) = call(
        &mut host,
        Some(inv),
        Some("PrimalInventoryComponent"),
        "RemoveItem",
        vec![key],
    );
    assert_eq!(removed, Some(Value::Bool(true)));
    assert_eq!(host.inventories[&inv].items.len(), 1);
    assert_eq!(host.inventories[&inv].items[0].id, other);
}
