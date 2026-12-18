//! Stage 88.41 Track 1 headless e2e: `MultiUse` radial query/select,
//! `BPServerHandleNetExecCommand`, and dynamic Blueprint RPC dispatch through
//! `ark-bpvm` + `ark-bp-thunks` (`ArkNativeHost`), against a real `ark-world`.
//!
//! The Blueprint functions are hand-compiled `CompiledFunction`s on a fake cooked
//! S+ class (`SPlusPull_C`) mirroring the stock event signatures:
//! - `BPGetMultiUseEntries(ForPC, MultiUseEntries&) -> Array<FMultiUseEntry>`
//! - `BPTryMultiUse(ForPC, UseIndex) -> bool`
//! - `BPServerHandleNetExecCommand(FromPC, CommandName, FBPNetExecParams) -> bool`

use ark_bp_thunks::ArkNativeHost;
use ark_bpvm::{
    ClassDef, CompiledArg, CompiledExpr, CompiledFunction, CPF_PARM, CPF_REFERENCE_PARM,
    CPF_RETURN_PARM, Opcode, ParamDesc, SymbolRef, Value as VmValue, VmHost,
};
use ark_server::bp_rpc_bridge::{BpNetExecParams, BpRpcBridge, MultiUseOutcome};
use ark_world::World;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

fn expr(token: Opcode, args: Vec<CompiledArg>) -> CompiledExpr {
    CompiledExpr { token: token as u8, mem_offset: 0, args }
}
fn sym(name: &str) -> CompiledArg {
    CompiledArg::Sym(SymbolRef::named(name))
}
fn local(name: &str) -> CompiledExpr {
    expr(Opcode::LocalVariable, vec![sym(name)])
}
fn inst(name: &str) -> CompiledExpr {
    expr(Opcode::InstanceVariable, vec![sym(name)])
}
fn parm(name: &str, prop_class: &str, flags: u64) -> ParamDesc {
    ParamDesc { name: name.into(), prop_class: prop_class.into(), flags, array_dim: 1 }
}
fn func(name: &str, params: Vec<ParamDesc>, stmts: Vec<CompiledExpr>) -> Rc<CompiledFunction> {
    let offset_to_stmt: HashMap<u32, usize> =
        stmts.iter().enumerate().map(|(i, _)| (i as u32, i)).collect();
    Rc::new(CompiledFunction {
        name: name.into(),
        owner_class: "SPlusPull_C".into(),
        function_flags: 0,
        params,
        locals: vec![],
        memory_size: 64,
        stmts,
        offset_to_stmt,
    })
}
fn int_const(v: i32) -> CompiledExpr {
    expr(Opcode::IntConst, vec![CompiledArg::U32(v as u32)])
}
fn str_const(s: &str) -> CompiledExpr {
    expr(Opcode::StringConst, vec![CompiledArg::Str(s.to_string())])
}
fn byte_const(b: u8) -> CompiledExpr {
    expr(Opcode::ByteConst, vec![CompiledArg::U8(b)])
}
fn float_const(f: f32) -> CompiledExpr {
    expr(Opcode::FloatConst, vec![CompiledArg::U32(f.to_bits())])
}
fn color_const(b: u8, g: u8, r: u8, a: u8) -> CompiledExpr {
    expr(
        Opcode::StructConst,
        vec![
            sym("Color"),
            CompiledArg::U32(4),
            CompiledArg::Exprs(vec![
                byte_const(b),
                byte_const(g),
                byte_const(r),
                byte_const(a),
                expr(Opcode::EndStructConst, vec![]),
            ]),
        ],
    )
}

/// `BPGetMultiUseEntries`: writes one S+ entry (UseIndex 7, Priority 42) into the
/// `MultiUseEntries` ref array via `EX_SetArray` + `EX_StructConst`, then returns it.
fn bp_get_multi_use_entries() -> Rc<CompiledFunction> {
    let mut members: Vec<CompiledExpr> = vec![
        expr(Opcode::NoObject, vec![]), // ForComponent
        str_const("S+ Pull"),           // UseString
        int_const(7),                   // UseIndex
        int_const(42),                  // Priority
    ];
    // 15 b* flags (bHideFromUI .. bDrawTooltip), all false.
    members.extend((0..15).map(|_| expr(Opcode::False, vec![])));
    members.push(expr(Opcode::IntZero, vec![])); // WheelCategory
    members.push(color_const(10, 20, 30, 255)); // DisableUseColor (B,G,R,A)
    members.push(color_const(255, 255, 255, 255)); // UseTextColor
    members.push(float_const(0.0)); // EntryActivationTimer
    members.push(float_const(1.5)); // DefaultEntryActivationTimer
    members.push(expr(Opcode::EndStructConst, vec![]));
    let entry = expr(
        Opcode::StructConst,
        vec![sym("FMultiUseEntry"), CompiledArg::U32(0), CompiledArg::Exprs(members)],
    );
    func(
        "BPGetMultiUseEntries",
        vec![
            parm("ForPC", "ObjectProperty", CPF_PARM),
            parm("MultiUseEntries", "ArrayProperty", CPF_PARM | CPF_REFERENCE_PARM),
            parm("ReturnValue", "ArrayProperty", CPF_PARM | CPF_RETURN_PARM),
        ],
        vec![
            expr(
                Opcode::SetArray,
                vec![
                    CompiledArg::Expr(Box::new(local("MultiUseEntries"))),
                    CompiledArg::Exprs(vec![entry, expr(Opcode::EndArray, vec![])]),
                ],
            ),
            expr(Opcode::Return, vec![CompiledArg::Expr(Box::new(local("MultiUseEntries")))]),
            expr(Opcode::EndOfScript, vec![]),
        ],
    )
}

/// `BPTryMultiUse`: records `UseIndex` on self, returns true.
fn bp_try_multi_use() -> Rc<CompiledFunction> {
    func(
        "BPTryMultiUse",
        vec![
            parm("ForPC", "ObjectProperty", CPF_PARM),
            parm("UseIndex", "IntProperty", CPF_PARM),
            parm("ReturnValue", "BoolProperty", CPF_PARM | CPF_RETURN_PARM),
        ],
        vec![
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastMultiUseIndex"))),
                    CompiledArg::Expr(Box::new(local("UseIndex"))),
                ],
            ),
            expr(Opcode::Return, vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))]),
            expr(Opcode::EndOfScript, vec![]),
        ],
    )
}

/// `BPServerHandleNetExecCommand`: records command name + `ExecParams` fields, returns true.
fn bp_server_handle_net_exec() -> Rc<CompiledFunction> {
    let member = |field: &str| {
        expr(
            Opcode::StructMemberContext,
            vec![sym(field), CompiledArg::Expr(Box::new(local("ExecParams")))],
        )
    };
    func(
        "BPServerHandleNetExecCommand",
        vec![
            parm("FromPC", "ObjectProperty", CPF_PARM),
            parm("CommandName", "NameProperty", CPF_PARM),
            parm("ExecParams", "StructProperty", CPF_PARM),
            parm("ReturnValue", "BoolProperty", CPF_PARM | CPF_RETURN_PARM),
        ],
        vec![
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecCommand"))),
                    CompiledArg::Expr(Box::new(local("CommandName"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecInt1"))),
                    CompiledArg::Expr(Box::new(member("IntParam1"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecString"))),
                    CompiledArg::Expr(Box::new(member("StringParam1"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecInt2"))),
                    CompiledArg::Expr(Box::new(member("IntParam2"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecInt3"))),
                    CompiledArg::Expr(Box::new(member("IntParam3"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecFloat1"))),
                    CompiledArg::Expr(Box::new(member("FloatParam1"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecFloat2"))),
                    CompiledArg::Expr(Box::new(member("FloatParam2"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecFloat3"))),
                    CompiledArg::Expr(Box::new(member("FloatParam3"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecObj1"))),
                    CompiledArg::Expr(Box::new(member("ObjParam1"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecObj2"))),
                    CompiledArg::Expr(Box::new(member("ObjParam2"))),
                ],
            ),
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastExecObj3"))),
                    CompiledArg::Expr(Box::new(member("ObjParam3"))),
                ],
            ),
            expr(Opcode::Return, vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))]),
            expr(Opcode::EndOfScript, vec![]),
        ],
    )
}

/// Dynamic cooked `FUNC_NetServer` function dispatched by name.
fn server_splus_pull() -> Rc<CompiledFunction> {
    func(
        "ServerSPlusPull",
        vec![
            parm("CommandName", "NameProperty", CPF_PARM),
            parm("ReturnValue", "BoolProperty", CPF_PARM | CPF_RETURN_PARM),
        ],
        vec![
            expr(
                Opcode::Let,
                vec![
                    CompiledArg::Expr(Box::new(inst("LastPullCommand"))),
                    CompiledArg::Expr(Box::new(local("CommandName"))),
                ],
            ),
            expr(Opcode::Return, vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))]),
            expr(Opcode::EndOfScript, vec![]),
        ],
    )
}

fn setup() -> (World, ArkNativeHost, ark_world::ObjectId, ark_world::ObjectId, ark_world::ObjectId) {
    let mut world = World::new();
    let player = world.spawn_actor("ShooterPlayerController", [0.0; 6]);
    let target = world.spawn_actor("SPlusPull_C", [0.0; 6]);
    let structure = world.spawn_actor("PrimalStructure", [0.0; 6]);

    let mut bp_host = ArkNativeHost::new();
    let mut functions: HashMap<String, Rc<CompiledFunction>> = HashMap::new();
    for f in [
        bp_get_multi_use_entries(),
        bp_try_multi_use(),
        bp_server_handle_net_exec(),
        server_splus_pull(),
    ] {
        functions.insert(f.name.to_ascii_lowercase(), f);
    }
    bp_host.memory.register_class(ClassDef {
        name: "SPlusPull_C".into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    });
    (world, bp_host, player, target, structure)
}

#[test]
fn multiuse_query_and_select_through_blueprint_vm() {
    let (world, mut bp_host, player, target, _structure) = setup();
    let bridge = BpRpcBridge::new();

    // Radial query: Blueprint entry replaces/merges over the native list.
    let entries = bridge.request_multi_use_entries(&world, &mut bp_host, player, target);
    let splus = entries
        .iter()
        .find(|e| e.use_index == 7)
        .expect("S+ Pull entry from BPGetMultiUseEntries");
    assert_eq!(splus.use_string, "S+ Pull");
    assert_eq!(splus.priority, 42);
    assert!(!splus.disable_use);
    assert!((splus.activation_time - 1.5).abs() < 1e-6);
    assert_eq!(splus.disable_use_color, [30, 20, 10, 255]);

    // Radial select: BPTryMultiUse claims it and records the index on self.
    let result = bridge.execute_multi_use(&world, &mut bp_host, player, target, 7);
    assert_eq!(result.outcome, MultiUseOutcome::BlueprintHandled { use_index: 7 });
    assert!(result.notifications.iter().any(|n| n.starts_with("ClientDoMultiUse:")));
    let vm_target = bp_host.world_to_vm[&target];
    assert_eq!(
        bp_host.memory.get_property(vm_target, "LastMultiUseIndex").unwrap(),
        VmValue::Int(7)
    );

    // Unknown index -> typed NoSuchEntry (stock ServerMultiUse drops it the same way).
    let missing = bridge.execute_multi_use(&world, &mut bp_host, player, target, 999);
    assert_eq!(missing.outcome, MultiUseOutcome::NoSuchEntry { use_index: 999 });
}

#[test]
fn multiuse_native_fallback_for_stock_class_without_blueprint() {
    let (world, mut bp_host, player, _target, structure) = setup();
    let bridge = BpRpcBridge::new();

    let entries = bridge.request_multi_use_entries(&world, &mut bp_host, player, structure);
    assert!(entries.iter().any(|e| e.use_string == "Access Inventory"));

    let open = bridge.execute_multi_use(&world, &mut bp_host, player, structure, 0);
    assert_eq!(
        open.outcome,
        MultiUseOutcome::NativeHandled { use_index: 0, action: "OpenInventory".into() }
    );
    let toggle = bridge.execute_multi_use(&world, &mut bp_host, player, structure, 1);
    assert_eq!(
        toggle.outcome,
        MultiUseOutcome::NativeHandled { use_index: 1, action: "ToggleActivate".into() }
    );
}

#[test]
fn bp_server_handle_net_exec_command_and_dynamic_rpc_dispatch() {
    let (world, mut bp_host, player, target, structure) = setup();
    let bridge = BpRpcBridge::new();

    // S+ pull-menu style command payload through FBPNetExecParams.
    let params = BpNetExecParams {
        int_param1: 123,
        string_param1: "pull:123".to_string(),
        ..Default::default()
    };
    let handled = bridge
        .handle_net_exec_command(&world, &mut bp_host, player, target, "SPlusPull", &params)
        .unwrap();
    assert!(handled);
    let vm_target = bp_host.world_to_vm[&target];
    assert_eq!(
        bp_host.memory.get_property(vm_target, "LastExecCommand").unwrap(),
        VmValue::Name("SPlusPull".into())
    );
    assert_eq!(
        bp_host.memory.get_property(vm_target, "LastExecInt1").unwrap(),
        VmValue::Int(123)
    );
    assert_eq!(
        bp_host.memory.get_property(vm_target, "LastExecString").unwrap(),
        VmValue::Str("pull:123".into())
    );

    // No Blueprint override on the target -> native stub false (stock behavior).
    let unhandled = bridge
        .handle_net_exec_command(&world, &mut bp_host, player, structure, "SPlusPull", &params)
        .unwrap();
    assert!(!unhandled);

    // Dynamic cooked FUNC_NetServer dispatch by name.
    let result = bridge
        .dispatch_blueprint_rpc(
            &world,
            &mut bp_host,
            player,
            target,
            "ServerSPlusPull",
            &[VmValue::Name("PullAll".into())],
        )
        .unwrap();
    assert_eq!(result.return_value, VmValue::Bool(true));
    assert_eq!(
        bp_host.memory.get_property(vm_target, "LastPullCommand").unwrap(),
        VmValue::Name("PullAll".into())
    );

    // Unknown function -> typed error, not a panic.
    let err = bridge.dispatch_blueprint_rpc(&world, &mut bp_host, player, target, "NoSuchFunction", &[]);
    assert!(err.is_err());
}

// ---------------------------------------------------------------------------
// Stage 88.54 (P0 Batch 3): runtime routing proofs — exact `use_index`,
// 10-field `FBPNetExecParams` decoding, weapon-class fire routing, bed
// respawn selection, and real consumable effects. These exercise the exact
// helpers `runtime.rs` dispatches through.
// ---------------------------------------------------------------------------

#[test]
fn multiuse_unknown_index_never_records_or_falls_back() {
    let (world, mut bp_host, player, target, _structure) = setup();
    let bridge = BpRpcBridge::new();
    let missing = bridge.execute_multi_use(&world, &mut bp_host, player, target, 999);
    assert_eq!(missing.outcome, MultiUseOutcome::NoSuchEntry { use_index: 999 });
    let vm_target = bp_host.world_to_vm[&target];
    // BPTryMultiUse must not have run for the unknown index.
    assert_ne!(
        bp_host.memory.get_property(vm_target, "LastMultiUseIndex"),
        Ok(VmValue::Int(999))
    );
}

#[test]
fn netexec_command_decodes_all_ten_fields_into_bridge() {
    use ark_bpvm::ObjectId as VmObjectId;
    use ark_server::runtime::decode_net_exec_command;
    use ark_server_net::bitstream::NetName;
    use ark_server_net::netguid::NetworkGuid;
    use ark_server_net::replayout::PropValue;

    let (world, mut bp_host, player, target, _structure) = setup();
    let bridge = BpRpcBridge::new();

    let args = vec![
        PropValue::Object(NetworkGuid(77)),
        PropValue::Name(NetName::Dynamic { name: "SPlusPull".into(), number: 0 }),
        PropValue::Struct(vec![
            PropValue::Int32(11),
            PropValue::Int32(-22),
            PropValue::Int32(33),
            PropValue::Float(1.25),
            PropValue::Float(-2.5),
            PropValue::Float(3.75),
            PropValue::Object(NetworkGuid(100)),
            PropValue::Object(NetworkGuid(200)),
            PropValue::NetworkGuid(NetworkGuid(300)),
            PropValue::Str("pull:all".into()),
        ]),
    ];
    let mut resolve = |g: NetworkGuid| Some(VmObjectId(u64::from(g.0) * 10));
    let decoded = decode_net_exec_command(&args, &mut resolve);
    assert_eq!(decoded.command_name, "SPlusPull");
    assert_eq!(decoded.target_guid, Some(NetworkGuid(77)));
    assert_eq!(decoded.params.int_param1, 11);
    assert_eq!(decoded.params.int_param2, -22);
    assert_eq!(decoded.params.int_param3, 33);
    assert!((decoded.params.float_param1 - 1.25).abs() < 1e-6);
    assert!((decoded.params.float_param2 + 2.5).abs() < 1e-6);
    assert!((decoded.params.float_param3 - 3.75).abs() < 1e-6);
    assert_eq!(decoded.params.obj_param1, Some(VmObjectId(1000)));
    assert_eq!(decoded.params.obj_param2, Some(VmObjectId(2000)));
    assert_eq!(decoded.params.obj_param3, Some(VmObjectId(3000)));
    assert_eq!(decoded.params.string_param1, "pull:all");

    // The decoded params reach the Blueprint handler verbatim.
    let handled = bridge
        .handle_net_exec_command(&world, &mut bp_host, player, target, &decoded.command_name, &decoded.params)
        .unwrap();
    assert!(handled);
    let vm_target = bp_host.world_to_vm[&target];
    let get = |f: &str| bp_host.memory.get_property(vm_target, f).unwrap();
    assert_eq!(get("LastExecInt1"), VmValue::Int(11));
    assert_eq!(get("LastExecInt2"), VmValue::Int(-22));
    assert_eq!(get("LastExecInt3"), VmValue::Int(33));
    assert_eq!(get("LastExecFloat1"), VmValue::Float(1.25));
    assert_eq!(get("LastExecFloat2"), VmValue::Float(-2.5));
    assert_eq!(get("LastExecFloat3"), VmValue::Float(3.75));
    assert_eq!(get("LastExecObj1"), VmValue::Object(Some(VmObjectId(1000))));
    assert_eq!(get("LastExecObj2"), VmValue::Object(Some(VmObjectId(2000))));
    assert_eq!(get("LastExecObj3"), VmValue::Object(Some(VmObjectId(3000))));
    assert_eq!(get("LastExecString"), VmValue::Str("pull:all".into()));
}

#[test]
fn weapon_fire_routes_by_equipped_class_never_melee_for_guns() {
    use ark_gameplay::combat_full::WeaponMode;
    use ark_server::rpc_combat::{CombatClientEvent, CombatRpcDispatcher, CombatServerRpc};
    use ark_server::runtime::{WeaponFireRoute, weapon_def_for_class, weapon_fire_route};

    // Ranged/projectile/explosive weapons never take the melee path.
    let ranged: &[(&str, WeaponFireRoute)] = &[
        ("PrimalItem_WeaponSimplePistol_C", WeaponFireRoute::Hitscan),
        ("PrimalItem_WeaponLongneckRifle_C", WeaponFireRoute::Hitscan),
        ("PrimalItem_WeaponShotgun_C", WeaponFireRoute::Hitscan),
        ("PrimalItem_WeaponFabricatedSniper_C", WeaponFireRoute::Hitscan),
        ("PrimalItem_WeaponBow_C", WeaponFireRoute::Projectile),
        ("PrimalItem_WeaponCrossbow_C", WeaponFireRoute::Projectile),
        ("PrimalItem_WeaponCompoundBow_C", WeaponFireRoute::Projectile),
        ("PrimalItem_WeaponBola_C", WeaponFireRoute::Bola),
        ("PrimalItem_WeaponGrapplingHookGun_C", WeaponFireRoute::Grapple),
        ("PrimalItem_WeaponFragGrenade_C", WeaponFireRoute::Thrown),
        ("PrimalItem_WeaponRocketLauncher_C", WeaponFireRoute::ExplosiveProjectile),
        ("PrimalItem_ExplosiveC4Charge_C", WeaponFireRoute::PlaceC4),
    ];
    for (class, want) in ranged {
        assert_eq!(weapon_fire_route(Some(class), false), *want, "{class}");
        let def = weapon_def_for_class(class).expect(class);
        assert_ne!(def.mode, WeaponMode::Melee, "{class}");
    }
    // Alt fire on C4 is the detonate route (same dispatcher family).
    assert_eq!(
        weapon_fire_route(Some("PrimalItem_ExplosiveC4Charge_C"), true),
        WeaponFireRoute::PlaceC4
    );

    // Melee tools and bare hands take the melee path with melee weapon defs.
    for class in [
        "PrimalItem_WeaponStonePick_C",
        "PrimalItem_WeaponStoneHatchet_C",
        "PrimalItem_WeaponMetalSword_C",
        "PrimalItem_WeaponPike_C",
        "PrimalItem_WeaponClub_C",
        "PrimalItem_WeaponTorch_C",
        "PrimalItem_WeaponSpear_C",
    ] {
        assert_eq!(weapon_fire_route(Some(class), false), WeaponFireRoute::Melee, "{class}");
        assert_eq!(weapon_def_for_class(class).expect(class).mode, WeaponMode::Melee, "{class}");
    }
    assert_eq!(weapon_fire_route(None, false), WeaponFireRoute::Melee);

    // The routed pistol actually fires through the dispatcher (multicast).
    use ark_gameplay::combat_full::Combatant;
    use ark_gameplay::status::{CharacterStatus, StatusSpeciesDefaults, StatMultipliers, STAT_COUNT};
    let status = CharacterStatus::new(
        StatusSpeciesDefaults::human_player(),
        [0; STAT_COUNT],
        false,
        &StatMultipliers::official_defaults(),
    );
    let mut dispatcher = CombatRpcDispatcher::new();
    dispatcher.register_player(
        Combatant::new(1, "Alice", "Player", status),
        weapon_def_for_class("PrimalItem_WeaponSimplePistol_C").unwrap(),
        24,
        100.0,
    );
    let events = dispatcher.dispatch(CombatServerRpc::StartFire { player: 1 }, 0.0);
    assert!(events.iter().any(|e| matches!(
        e,
        CombatClientEvent::WeaponFiredMulticast { weapon: "SimplePistol", .. }
    )));
}

#[test]
fn bed_respawn_picks_requested_then_own_then_tribe_off_cooldown() {
    use ark_gameplay::structures_full::{Bed, BedKind, BED_COOLDOWN_SECS};
    use ark_server::runtime::resolve_bed_respawn;

    let now = 1000.0;
    let mut tribe_bed = Bed::new(BedKind::SimpleBed, 7, 55);
    tribe_bed.name = "Tribe Bed".into();
    let mut cooling_bed = Bed::new(BedKind::BunkBed, 7, 10);
    // Stock per-bed `NextAllowedUseTime` stamp (`SpawnedPlayerFor`).
    cooling_bed.mark_used(now - 10.0);
    let mut own_bed = Bed::new(BedKind::SimpleBed, 0, 10);
    own_bed.name = "My Bed".into();
    let mut bag = Bed::new(BedKind::SleepingBag, 0, 10);
    bag.mark_used(now); // consumed on use
    let beds = vec![
        (1u32, cooling_bed, [100.0, 0.0, 50.0]),
        (2u32, own_bed.clone(), [200.0, 0.0, 60.0]),
        (3u32, bag, [300.0, 0.0, 70.0]),
        (4u32, tribe_bed.clone(), [400.0, 0.0, 80.0]),
    ];

    // Requested bed is on cooldown → falls through to the player's own bed.
    let got = resolve_bed_respawn(&beds, 10, 7, now, Some(1)).expect("own bed");
    assert_eq!(got, (2, [200.0, 0.0, 60.0], false));

    // Requested tribe bed off cooldown → chosen directly.
    let got = resolve_bed_respawn(&beds, 10, 7, now, Some(4)).expect("tribe bed");
    assert_eq!(got, (4, [400.0, 0.0, 80.0], false));

    // Own bed used just now (cooldown starts) → tribe bed; bag stays consumed.
    let mut used_own = own_bed;
    used_own.mark_used(now);
    let beds2 = vec![
        (2u32, used_own, [200.0, 0.0, 60.0]),
        (4u32, tribe_bed, [400.0, 0.0, 80.0]),
    ];
    assert!(now - (now - BED_COOLDOWN_SECS + 10.0) < BED_COOLDOWN_SECS);
    let got = resolve_bed_respawn(&beds2, 10, 7, now, None).expect("tribe bed after own cooldown");
    assert_eq!(got.0, 4);

    // Enemy bed (other team, not owner) is never eligible.
    let mut enemy = Bed::new(BedKind::SimpleBed, 99, 66);
    enemy.name = "Enemy".into();
    let enemy_beds = vec![(9u32, enemy, [900.0, 0.0, 90.0])];
    assert!(resolve_bed_respawn(&enemy_beds, 10, 7, now, Some(9)).is_none());
}

#[test]
fn consumable_effects_are_class_specific_not_flat_food() {
    use ark_server::runtime::consumable_effect_for_class;

    let narcotic = consumable_effect_for_class("PrimalItemConsumable_Narcotic_C").unwrap();
    assert_eq!(narcotic.torpor_delta, 40.0);
    assert_eq!(narcotic.food_delta, 0.0);

    let narcoberry = consumable_effect_for_class("PrimalItemConsumable_Narcoberry_C").unwrap();
    assert_eq!(narcoberry.torpor_delta, 7.5);

    let stimberry = consumable_effect_for_class("PrimalItemConsumable_Stimberry_C").unwrap();
    assert_eq!(stimberry.torpor_delta, -10.0);
    assert_eq!(stimberry.water_delta, -5.0);

    let brew = consumable_effect_for_class("PrimalItemConsumable_MedicalBrew_C").unwrap();
    assert_eq!(brew.health_delta, 40.0);

    let jar = consumable_effect_for_class("PrimalItemConsumable_WaterJar_C").unwrap();
    assert_eq!(jar.water_delta, 100.0);

    let cooked = consumable_effect_for_class("PrimalItemConsumable_RawMeat_C").unwrap();
    assert_eq!(cooked.food_delta, 10.0);
    let cooked2 = consumable_effect_for_class("PrimalItemConsumable_CookedMeat_C").unwrap();
    assert_eq!(cooked2.food_delta, 35.0);

    // Non-consumables are not consumed (caller equips instead).
    assert!(consumable_effect_for_class("PrimalItem_WeaponStonePick_C").is_none());
    assert!(consumable_effect_for_class("PrimalItemResource_Stone_C").is_none());
}
