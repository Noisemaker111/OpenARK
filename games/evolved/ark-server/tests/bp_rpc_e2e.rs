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
