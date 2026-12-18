//! Live Blueprint execution e2e (pure-Rust `ark-server` cutover Item #5):
//! `ReceiveBeginPlay` mutates actor state (`bp_boot_ok > 0`), `ReceiveTick` runs
//! across ticks under a per-actor throttle + gas budget (`bp_tick_ok > 0`),
//! `BPGetMultiUseEntries`/`BPTryMultiUse`/`CustomEvent` dispatch executes mod
//! Blueprint logic, and a runaway Blueprint loop hits the gas cap instead of
//! hanging the 30 Hz server loop. Hermetic synthetic bytecode only, plus an
//! env-guarded real-content probe (`OPENARK_BP_PROBE_DIR`) that skips cleanly.

use ark_bp_thunks::{ArkNativeHost, is_supported_thunk};
use ark_bpvm::{
    ClassDef, CompiledArg, CompiledExpr, CompiledFunction, CPF_PARM, CPF_REFERENCE_PARM,
    CPF_RETURN_PARM, Opcode, ParamDesc, SymbolRef, Value as VmValue, VmHost,
};
use ark_native_diag::thunk_census::CensusBuilder;
use ark_server::bp_rpc_bridge::{
    BpRpcBridge, BpTickConfig, MultiUseOutcome, tick_live_bp_actors,
};
use ark_world::World;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

fn expr(token: Opcode, args: Vec<CompiledArg>) -> CompiledExpr {
    CompiledExpr { token: token as u8, mem_offset: 0, args }
}
fn sym(name: &str) -> CompiledArg {
    CompiledArg::Sym(SymbolRef::named(name))
}
fn owned_sym(name: &str, owner: &str) -> CompiledArg {
    CompiledArg::Sym(SymbolRef::with_owner(name, owner))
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
fn func(
    name: &str,
    owner: &str,
    params: Vec<ParamDesc>,
    stmts: Vec<CompiledExpr>,
) -> Rc<CompiledFunction> {
    let offset_to_stmt: HashMap<u32, usize> =
        stmts.iter().enumerate().map(|(i, _)| (i as u32, i)).collect();
    Rc::new(CompiledFunction {
        name: name.into(),
        owner_class: owner.into(),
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
fn let_inst(field: &str, value: CompiledExpr) -> CompiledExpr {
    expr(
        Opcode::Let,
        vec![
            CompiledArg::Expr(Box::new(inst(field))),
            CompiledArg::Expr(Box::new(value)),
        ],
    )
}

/// `LiveActor_C`: BeginPlay stamps `BootValue=42`, Tick increments `TickCount`,
/// a custom event stamps `CustomValue`, MultiUse events mirror a mod station.
fn live_actor_class() -> ClassDef {
    let owner = "LiveActor_C";
    let mut functions: HashMap<String, Rc<CompiledFunction>> = HashMap::new();

    let begin_play = func(
        "ReceiveBeginPlay",
        owner,
        vec![],
        vec![
            let_inst("BootValue", int_const(42)),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );
    let tick = func(
        "ReceiveTick",
        owner,
        vec![parm("DeltaSeconds", "FloatProperty", CPF_PARM)],
        vec![
            let_inst(
                "TickCount",
                expr(
                    Opcode::FinalFunction,
                    vec![
                        owned_sym("Add_IntInt", "KismetMathLibrary"),
                        CompiledArg::Exprs(vec![
                            inst("TickCount"),
                            int_const(1),
                            expr(Opcode::EndFunctionParms, vec![]),
                        ]),
                    ],
                ),
            ),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );
    let custom = func(
        "ModCustomEvent",
        owner,
        vec![parm("Amount", "IntProperty", CPF_PARM)],
        vec![
            let_inst("CustomValue", local("Amount")),
            expr(
                Opcode::Return,
                vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))],
            ),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );
    let try_multi = func(
        "BPTryMultiUse",
        owner,
        vec![
            parm("ForPC", "ObjectProperty", CPF_PARM),
            parm("UseIndex", "IntProperty", CPF_PARM),
            parm("ReturnValue", "BoolProperty", CPF_PARM | CPF_RETURN_PARM),
        ],
        vec![
            let_inst("LastMultiUseIndex", local("UseIndex")),
            expr(
                Opcode::Return,
                vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))],
            ),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );

    // BPGetMultiUseEntries: one entry (UseIndex 7) written via EX_SetArray + EX_StructConst.
    let mut members: Vec<CompiledExpr> = vec![
        expr(Opcode::NoObject, vec![]),
        str_const("Live Pull"),
        int_const(7),
        int_const(42),
    ];
    members.extend((0..15).map(|_| expr(Opcode::False, vec![])));
    members.push(expr(Opcode::IntZero, vec![]));
    members.push(color_const(10, 20, 30, 255));
    members.push(color_const(255, 255, 255, 255));
    members.push(float_const(0.0));
    members.push(float_const(1.5));
    members.push(expr(Opcode::EndStructConst, vec![]));
    let entry = expr(
        Opcode::StructConst,
        vec![sym("FMultiUseEntry"), CompiledArg::U32(0), CompiledArg::Exprs(members)],
    );
    let get_entries = func(
        "BPGetMultiUseEntries",
        owner,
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
            expr(
                Opcode::Return,
                vec![CompiledArg::Expr(Box::new(local("MultiUseEntries")))],
            ),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );

    for f in [begin_play, tick, custom, try_multi, get_entries] {
        functions.insert(f.name.to_ascii_lowercase(), f);
    }
    ClassDef {
        name: owner.into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    }
}

/// `Runaway_C`: `ReceiveTick` is an unconditional self-jump (infinite loop).
fn runaway_class() -> ClassDef {
    let tick = func(
        "ReceiveTick",
        "Runaway_C",
        vec![parm("DeltaSeconds", "FloatProperty", CPF_PARM)],
        vec![
            expr(Opcode::Jump, vec![CompiledArg::U32(0)]),
            expr(Opcode::EndOfScript, vec![]),
        ],
    );
    let mut functions: HashMap<String, Rc<CompiledFunction>> = HashMap::new();
    functions.insert(tick.name.to_ascii_lowercase(), tick);
    ClassDef {
        name: "Runaway_C".into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    }
}

struct Fixture {
    world: World,
    host: ArkNativeHost,
    player: ark_world::ObjectId,
    live: ark_world::ObjectId,
}

fn setup() -> Fixture {
    let mut world = World::new();
    let player = world.spawn_actor("ShooterPlayerController", [0.0; 6]);
    let live = world.spawn_actor("LiveActor_C", [0.0; 6]);
    let _runaway = world.spawn_actor("Runaway_C", [0.0; 6]);
    let _plain = world.spawn_actor("Actor", [0.0; 6]);

    let mut host = ArkNativeHost::new();
    host.memory.register_class(live_actor_class());
    host.memory.register_class(runaway_class());
    Fixture { world, host, player, live }
}

fn prop(host: &ArkNativeHost, world_id: ark_world::ObjectId, field: &str) -> VmValue {
    let vm_id = host.world_to_vm[&world_id];
    host.memory.get_property(vm_id, field).unwrap_or(VmValue::None)
}

#[test]
fn begin_play_mutates_actor_and_reports_boot_ok() {
    let mut fx = setup();
    let bridge = BpRpcBridge::new();
    let stats = bridge.run_live_begin_play(&fx.world, &mut fx.host, &BpTickConfig::default());
    assert!(stats.bp_boot_ok > 0, "bp_boot_ok must be > 0: {stats:?}");
    assert_eq!(stats.bp_boot_err, 0, "{stats:?}");
    assert_eq!(prop(&fx.host, fx.live, "BootValue"), VmValue::Int(42));
}

#[test]
fn receive_tick_runs_across_ticks_with_throttle_and_counts_ok() {
    let mut fx = setup();
    let bridge = BpRpcBridge::new();
    let cfg = BpTickConfig::default();

    let s1 = bridge.tick_live_bp_actors(&fx.world, &mut fx.host, 100.0, 1.0 / 30.0, &cfg);
    assert!(s1.bp_tick_ok > 0, "bp_tick_ok must be > 0: {s1:?}");
    assert_eq!(prop(&fx.host, fx.live, "TickCount"), VmValue::Int(1));

    let s2 = tick_live_bp_actors(&fx.world, &mut fx.host, 100.0 + 1.0 / 30.0, 1.0 / 30.0, &cfg);
    assert!(s2.bp_tick_ok > 0, "{s2:?}");
    assert_eq!(prop(&fx.host, fx.live, "TickCount"), VmValue::Int(2));

    // Throttled: same actor inside min_interval is skipped, cadence resumes after.
    let throttled = BpTickConfig { min_interval_seconds: 1.0, ..BpTickConfig::default() };
    let s3 = bridge.tick_live_bp_actors(&fx.world, &mut fx.host, 100.5, 1.0 / 30.0, &throttled);
    assert!(s3.skipped_throttled > 0, "{s3:?}");
    assert_eq!(prop(&fx.host, fx.live, "TickCount"), VmValue::Int(2));

    let s4 = bridge.tick_live_bp_actors(&fx.world, &mut fx.host, 101.5, 1.0 / 30.0, &throttled);
    assert!(s4.bp_tick_ok > 0, "{s4:?}");
    assert_eq!(prop(&fx.host, fx.live, "TickCount"), VmValue::Int(3));
}

#[test]
fn infinite_loop_blueprint_hits_gas_cap_without_hanging() {
    let mut world = World::new();
    let runaway = world.spawn_actor("Runaway_C", [0.0; 6]);
    let mut host = ArkNativeHost::new();
    host.memory.register_class(runaway_class());
    let bridge = BpRpcBridge::new();
    let cfg = BpTickConfig { per_actor_step_limit: 1_000, total_step_budget: 10_000, ..Default::default() };
    let stats = bridge.tick_live_bp_actors(&world, &mut host, 0.0, 1.0 / 30.0, &cfg);
    assert_eq!(stats.bp_tick_ok, 0, "{stats:?}");
    assert_eq!(stats.bp_tick_err, 1, "{stats:?}");
    assert_eq!(stats.gas_exhausted, 1, "{stats:?}");
    assert!(stats.steps_used >= 1_000, "{stats:?}");
    let _ = runaway;
}

#[test]
fn multiuse_and_custom_event_dispatch_execute_blueprint_logic() {
    let mut fx = setup();
    let bridge = BpRpcBridge::new();

    let entries = bridge.request_multi_use_entries(&fx.world, &mut fx.host, fx.player, fx.live);
    let entry = entries.iter().find(|e| e.use_index == 7).expect("BPGetMultiUseEntries entry");
    assert_eq!(entry.use_string, "Live Pull");
    assert_eq!(entry.priority, 42);

    let result = bridge.execute_multi_use(&fx.world, &mut fx.host, fx.player, fx.live, 7);
    assert_eq!(result.outcome, MultiUseOutcome::BlueprintHandled { use_index: 7 });
    assert_eq!(prop(&fx.host, fx.live, "LastMultiUseIndex"), VmValue::Int(7));

    let handled = bridge
        .dispatch_custom_event(&fx.world, &mut fx.host, fx.live, "ModCustomEvent", &[VmValue::Int(99)])
        .expect("custom event dispatch");
    assert_eq!(handled.return_value, VmValue::Bool(true));
    assert_eq!(prop(&fx.host, fx.live, "CustomValue"), VmValue::Int(99));

    // Unknown custom event on a plain actor is a typed error, never a panic.
    let plain = fx.world.spawn_actor("Actor", [0.0; 6]);
    assert!(bridge
        .dispatch_custom_event(&fx.world, &mut fx.host, plain, "ModCustomEvent", &[])
        .is_err());
}

#[test]
fn census_uncovered_mod_thunks_are_now_live() {
    // Names below were measured missing by the real-mod census probe
    // (S+/AutoEngrams/Shiny Dinos/Lethal Reusables/Awesome SpyGlass packages).
    for (class, func_name) in [
        ("GameplayStatics", "CreateSaveGameObject"),
        ("KismetSystemLibrary", "SphereTraceMultiForObjects"),
        ("CanvasPanelSlot", "SetOffsets"),
        ("Actor", "BPGetMultiUseEntries"),
        ("Actor", "K2_AttachRootComponentTo"),
        ("Actor", "SetActorTransform"),
        ("Actor", "AddMovementInput"),
        ("Actor", "SetActorRelativeLocation"),
        ("PrimalBuff", "GetBuffPostprocessMaterial"),
        ("PrimalBuff", "ExtendBuffTime"),
        ("PrimalCharacterStatusComponent", "GetExtraCharacterLevel"),
        ("PrimalCharacterStatusComponent", "UpdatedCurrentStatusValue"),
        ("PrimalCharacterStatusComponent", "BPDirectSetMaxStatusValue"),
        ("PrimalCharacterStatusComponent", "CanLevelUp"),
        ("PrimalCharacterStatusComponent", "RescaleMaxStat"),
        ("PrimalCharacterStatusComponent", "ClearAllLevelUpPoints"),
        ("PrimalCharacterStatusComponent", "SetLevelUpPoints"),
        ("PrimalCharacter", "LevelUpPlayerAddedStat"),
        ("PrimalCharacter", "SetBoundsScale"),
        ("PrimalGameData", "GetLevelExperienceRamp"),
        ("PrimalItem", "GetItemStatValues"),
        ("PrimalItem", "SetItemStatValues"),
        ("ShooterPlayerState", "GetUniqueIdString"),
        ("GameState", "BPNetSpawnActorAtLocation"),
        ("ShooterWeapon_Climb", "GetViewLocation"),
        ("VictoryCore", "ClassToStringReference"),
        ("AIController", "MoveToActor"),
        ("PrimalDinoCharacter", "GetPassengersAndSeatIndexes"),
    ] {
        assert!(is_supported_thunk(Some(class), func_name), "{class}::{func_name} must be live");
    }

    // Functional spot-checks: typed, panic-free behaviour on the bridged host.
    let mut host = ArkNativeHost::new();
    let character = host.spawn_actor_at("PrimalCharacter", ark_bpvm::Vec3::ZERO, None);
    let mut args = [VmValue::Int(3)];
    let lvl = host
        .call_native(Some(character), Some("PrimalCharacterStatusComponent"), "GetExtraCharacterLevel", &mut args)
        .expect("GetExtraCharacterLevel")
        .expect("value");
    assert_eq!(lvl, VmValue::Int(0));

    let capsule = host.spawn_actor_at("CapsuleComponent", ark_bpvm::Vec3::ZERO, None);
    let mut args = [VmValue::Float(40.0), VmValue::Float(88.0), VmValue::Bool(true)];
    host.call_native(Some(capsule), Some("CapsuleComponent"), "SetCapsuleSize", &mut args)
        .expect("SetCapsuleSize");
    assert_eq!(host.memory.get_property(capsule, "CapsuleRadius"), Ok(VmValue::Float(40.0)));
    assert_eq!(host.memory.get_property(capsule, "CapsuleHalfHeight"), Ok(VmValue::Float(88.0)));

    let mut args = [VmValue::Class(Some("SaveGame".to_string()))];
    let made = host
        .call_native(None, Some("GameplayStatics"), "CreateSaveGameObject", &mut args)
        .expect("CreateSaveGameObject")
        .expect("value");
    assert!(made.as_object().is_some());
}

/// Optional real-content probe: census + load real streamed mod/base packages.
/// Skips cleanly unless `OPENARK_BP_PROBE_DIR` points at a content directory.
#[test]
fn probe_real_mod_packages_thunk_census() {
    let Some(dir) = std::env::var_os("OPENARK_BP_PROBE_DIR") else {
        eprintln!("probe skipped: OPENARK_BP_PROBE_DIR unset");
        return;
    };
    let root = Path::new(&dir);
    assert!(root.exists(), "probe dir missing: {}", root.display());
    let mut census = CensusBuilder::new();
    let t0 = Instant::now();
    census.scan_path(root).expect("scan probe dir");
    let report = census.finish(t0);
    eprintln!(
        "PROBE dir={} scanned={} parsed={} failed={} scripts={} native_calls={}",
        root.display(),
        report.packages_scanned,
        report.packages_parsed,
        report.packages_failed,
        report.scripts_decoded,
        report.total_native_calls
    );
    let mut missing: Vec<_> = report
        .thunks
        .iter()
        .filter(|t| !is_supported_thunk(Some(&t.class_name), &t.function_name))
        .collect();
    missing.sort_by(|a, b| b.call_sites.cmp(&a.call_sites));
    eprintln!(
        "MISSING_THUNKS distinct={} callsites={}",
        missing.len(),
        missing.iter().map(|t| t.call_sites).sum::<u64>()
    );
    for t in missing.iter().take(120) {
        eprintln!(
            "MISSING {} class={} fn={} calls={} pkgs={} arity={}..={}",
            t.full_path, t.class_name, t.function_name, t.call_sites, t.package_count,
            t.min_arity, t.max_arity
        );
    }

    // Load every package (bounded) and count classes exposing lifecycle events.
    let mut host = ArkNativeHost::new();
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    collect_uassets(root, &mut files);
    files.sort();
    let limit: usize = std::env::var("OPENARK_BP_PROBE_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let mut loaded_pkgs = 0usize;
    let mut classes = 0usize;
    let mut with_begin = 0usize;
    let mut with_tick = 0usize;
    for f in files.iter().take(limit) {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let Ok(loaded) = host.load_package_bytes(&bytes) else { continue };
        loaded_pkgs += 1;
        classes += loaded.classes.len();
        for cls in &loaded.classes {
            let lower = cls.to_ascii_lowercase();
            if let Some(def) = host.memory.classes.get(&lower) {
                if def.functions.contains_key("receivebeginplay") {
                    with_begin += 1;
                }
                if def.functions.contains_key("receivetick") {
                    with_tick += 1;
                }
            }
        }
    }
    eprintln!(
        "PROBE_LOAD pkgs={loaded_pkgs} classes={classes} with_beginplay={with_begin} with_tick={with_tick}"
    );
}

fn collect_uassets(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_uassets(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("uasset")) {
            out.push(p);
        }
    }
}
