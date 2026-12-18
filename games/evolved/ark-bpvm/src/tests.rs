//! Comprehensive unit and integration tests for `ark-bpvm`:
//! - Every UE 4.5 / ASE Kismet opcode (control flow, variables/lvalues, assignments, literals,
//!   casts, contexts, calls, delegates, multicast delegates, struct/array mutation)
//! - Exact in-memory byte offset compilation round-tripped through `ark_package::script::read_script`
//! - Nested BP-to-BP calls, `ExecuteUbergraph` computed jumps, virtual override dispatch
//! - Core Kismet math/string/array/system library native thunks
//! - Real UE 4.5 cooked `.uasset` package loading & Blueprint execution

use crate::*;
use ark_package::script::{self, Arg, Expr, Script};
use std::collections::BTreeMap;
use ue_archive::{NameRef, Reader, Writer};

fn e(token: Opcode, args: Vec<Arg>) -> Expr {
    Expr { token: token as u8, args }
}

fn nr(index: i32) -> NameRef {
    NameRef { index, instance: 0 }
}

fn roundtrip_and_compile(
    name: &str,
    owner: &str,
    params: Vec<ParamDesc>,
    locals: Vec<ParamDesc>,
    exprs: Vec<Expr>,
    syms: &[(i32, SymbolRef)],
    names: &[&str],
) -> CompiledFunction {
    // Compute exact in-memory size by serializing & re-parsing through ark-package's own parser!
    let mut mem = 0usize;
    for ex in &exprs {
        mem += calc_mem_size(ex);
    }
    let raw_script = Script { memory_size: mem as i32, exprs };
    let mut w = Writer::default();
    script::write_script(&mut w, &raw_script);
    let mut r = Reader::new(w.as_slice());
    let decoded = script::read_script(&mut r).expect("ark-package script roundtrip");
    assert_eq!(decoded, raw_script);

    CompiledFunction::compile_with(
        name,
        owner,
        0,
        params,
        locals,
        &decoded,
        &|idx| syms.iter().find(|(k, _)| *k == idx).map(|(_, s)| s.clone()).unwrap_or_else(SymbolRef::null),
        &|n| names.get(n.index as usize).copied().unwrap_or("None").to_string(),
    )
}

fn calc_mem_size(ex: &Expr) -> usize {
    let mut n = 1;
    for a in &ex.args {
        n += match a {
            Arg::U8(_) => 1,
            Arg::U16(_) => 2,
            Arg::U32(_) => 4,
            Arg::U64(_) => 8,
            Arg::Obj(_) => 8,
            Arg::Name(_) => 12,
            Arg::CStr(s) => s.len(),
            Arg::WStr(s) => 2 * s.len(),
            Arg::Words(w) => 4 * w.len(),
            Arg::Expr(sub) => calc_mem_size(sub),
            Arg::Exprs(list) => list.iter().map(calc_mem_size).sum(),
        };
    }
    n
}

fn param(name: &str, prop_class: &str, flags: u64) -> ParamDesc {
    ParamDesc { name: name.into(), prop_class: prop_class.into(), flags, array_dim: 1 }
}

fn cstr(s: &str) -> Arg {
    Arg::CStr(s.bytes().chain([0]).collect())
}

fn wstr(s: &str) -> Arg {
    Arg::WStr(s.encode_utf16().chain([0]).collect())
}

#[test]
fn literals_and_constants_all_variants() {
    let mut host = MemoryHost::new();
    host.localized_strings.insert(("GraphLiteral".into(), "K_GREET".into()), "Localized Hello".into());
    host.register_struct(
        "FCustomPair",
        vec![
            StructFieldDef { name: "Count".into(), is_array: false },
            StructFieldDef { name: "SkippedArr".into(), is_array: true },
            StructFieldDef { name: "Label".into(), is_array: false },
        ],
    );
    let obj = host.spawn_object("Hero", "Actor");
    let target = host.spawn_object("TargetObj", "Actor");

    let syms = vec![
        (1, SymbolRef::named("TargetObj")),
        (2, SymbolRef::class_ref("Actor")),
        (3, SymbolRef::named("FCustomPair")),
    ];
    let names = ["MyName"];
    let vm = Vm::new();

    // Helper: compile single `Return(expr)` script and run it.
    let mut eval_one = |expr: Expr| -> Value {
        let f = roundtrip_and_compile("EvalOne", "Actor", vec![], vec![], vec![e(Opcode::Return, vec![Arg::Expr(expr)])], &syms, &names);
        vm.exec_function(&mut host, obj, &f, &mut []).unwrap().return_value
    };

    assert_eq!(eval_one(e(Opcode::Nothing, vec![])), Value::None);
    assert_eq!(eval_one(e(Opcode::IntZero, vec![])), Value::Int(0));
    assert_eq!(eval_one(e(Opcode::IntOne, vec![])), Value::Int(1));
    assert_eq!(eval_one(e(Opcode::True, vec![])), Value::Bool(true));
    assert_eq!(eval_one(e(Opcode::False, vec![])), Value::Bool(false));
    assert_eq!(eval_one(e(Opcode::NoObject, vec![])), Value::Object(None));
    assert_eq!(eval_one(e(Opcode::NoInterface, vec![])), Value::Interface { object: None, interface_class: None });
    assert_eq!(eval_one(e(Opcode::SelfObj, vec![])), Value::Object(Some(obj)));
    assert_eq!(eval_one(e(Opcode::ByteConst, vec![Arg::U8(42)])), Value::Byte(42));
    assert_eq!(eval_one(e(Opcode::IntConstByte, vec![Arg::U8(99)])), Value::Int(99));
    assert_eq!(eval_one(e(Opcode::IntConst, vec![Arg::U32((-12345i32) as u32)])), Value::Int(-12345));
    assert_eq!(eval_one(e(Opcode::FloatConst, vec![Arg::U32(3.5f32.to_bits())])), Value::Float(3.5));
    assert_eq!(eval_one(e(Opcode::DoubleConst, vec![Arg::U64(12345.6789f64.to_bits())])), Value::Double(12345.6789));
    assert_eq!(eval_one(e(Opcode::SkipOffsetConst, vec![Arg::U32(77)])), Value::Int(77));
    assert_eq!(eval_one(e(Opcode::StringConst, vec![cstr("hello ark")])), Value::Str("hello ark".into()));
    assert_eq!(eval_one(e(Opcode::UnicodeStringConst, vec![wstr("hello ü")])), Value::Str("hello ü".into()));
    assert_eq!(eval_one(e(Opcode::NameConst, vec![Arg::Name(nr(0))])), Value::Name("MyName".into()));
    assert_eq!(
        eval_one(e(Opcode::VectorConst, vec![Arg::Words(vec![1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits()])])),
        Value::Vector(Vec3::new(1.0, 2.0, 3.0))
    );
    assert_eq!(
        eval_one(e(Opcode::RotationConst, vec![Arg::Words(vec![10.0f32.to_bits(), 20.0f32.to_bits(), 30.0f32.to_bits()])])),
        Value::Rotator(Rotator::new(10.0, 20.0, 30.0))
    );
    assert_eq!(
        eval_one(e(
            Opcode::TransformConst,
            vec![Arg::Words(vec![
                0.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(), 1.0f32.to_bits(),
                100.0f32.to_bits(), 200.0f32.to_bits(), 300.0f32.to_bits(),
                2.0f32.to_bits(), 2.0f32.to_bits(), 2.0f32.to_bits(),
            ])]
        )),
        Value::Transform(Transform {
            rotation: Quat::IDENTITY,
            translation: Vec3::new(100.0, 200.0, 300.0),
            scale3d: Vec3::new(2.0, 2.0, 2.0),
        })
    );
    assert_eq!(eval_one(e(Opcode::ObjectConst, vec![Arg::Obj(1)])), Value::Object(Some(target)));
    assert_eq!(eval_one(e(Opcode::ObjectConst, vec![Arg::Obj(2)])), Value::Class(Some("Actor".into())));
    assert_eq!(
        eval_one(e(
            Opcode::StringLocConst,
            vec![Arg::Expr(e(Opcode::StringConst, vec![cstr("Fallback")])), Arg::Expr(e(Opcode::StringConst, vec![cstr("K_GREET")]))]
        )),
        Value::Str("Localized Hello".into())
    );
    assert_eq!(
        eval_one(e(
            Opcode::TextConst,
            vec![
                Arg::Expr(e(Opcode::StringConst, vec![cstr("Raw Text")])),
                Arg::Expr(e(Opcode::StringConst, vec![cstr("K_MISSING")])),
                Arg::Expr(e(Opcode::StringConst, vec![cstr("GraphLiteral")])),
            ]
        )),
        Value::Text(FText { source: "Raw Text".into(), key: "K_MISSING".into(), namespace: "GraphLiteral".into() })
    );
    // StructConst skips ArrayProperty field `SkippedArr` just like UE 4.5 `UObject::execStructConst`.
    let st_val = eval_one(e(
        Opcode::StructConst,
        vec![
            Arg::Obj(3),
            Arg::U32(16),
            Arg::Exprs(vec![
                e(Opcode::IntConst, vec![Arg::U32(7)]),
                e(Opcode::StringConst, vec![cstr("Rex")]),
                e(Opcode::EndStructConst, vec![]),
            ]),
        ],
    ));
    assert_eq!(st_val.get_struct_field("Count"), Value::Int(7));
    assert_eq!(st_val.get_struct_field("Label"), Value::Str("Rex".into()));
}

#[test]
fn control_flow_jumps_loops_execution_flow_stack_and_computed_jump() {
    // Compute sum(1..=N) in a loop using JumpIfNot + Jump + PushExecutionFlow/PopExecutionFlowIfNot + ComputedJump (Ubergraph).
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("Counter", "Actor");
    let syms = vec![
        (1, SymbolRef::named("N")),
        (2, SymbolRef::named("Acc")),
        (3, SymbolRef::named("I")),
        (4, SymbolRef::with_owner("LessEqual_IntInt", "KismetMathLibrary")),
        (5, SymbolRef::with_owner("Add_IntInt", "KismetMathLibrary")),
    ];

    // Build statements first to compute exact byte offsets for jump targets.
    let s0_init_acc = e(Opcode::Let, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(2)])), Arg::Expr(e(Opcode::IntZero, vec![]))]);
    let s1_init_i = e(Opcode::Let, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(3)])), Arg::Expr(e(Opcode::IntOne, vec![]))]);
    let loop_head_off = (calc_mem_size(&s0_init_acc) + calc_mem_size(&s1_init_i)) as u32;

    let cond = e(
        Opcode::FinalFunction,
        vec![
            Arg::Obj(4),
            Arg::Exprs(vec![
                e(Opcode::LocalVariable, vec![Arg::Obj(3)]),
                e(Opcode::LocalVariable, vec![Arg::Obj(1)]),
                e(Opcode::EndFunctionParms, vec![]),
            ]),
        ],
    );
    let s2_placeholder = e(Opcode::JumpIfNot, vec![Arg::U32(0), Arg::Expr(cond.clone())]);
    let s3_add_acc = e(
        Opcode::Let,
        vec![
            Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(2)])),
            Arg::Expr(e(
                Opcode::FinalFunction,
                vec![
                    Arg::Obj(5),
                    Arg::Exprs(vec![
                        e(Opcode::LocalVariable, vec![Arg::Obj(2)]),
                        e(Opcode::LocalVariable, vec![Arg::Obj(3)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            )),
        ],
    );
    let s4_inc_i = e(
        Opcode::Let,
        vec![
            Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(3)])),
            Arg::Expr(e(
                Opcode::FinalFunction,
                vec![
                    Arg::Obj(5),
                    Arg::Exprs(vec![
                        e(Opcode::LocalVariable, vec![Arg::Obj(3)]),
                        e(Opcode::IntOne, vec![]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            )),
        ],
    );
    let s5_jump_back = e(Opcode::Jump, vec![Arg::U32(loop_head_off)]);
    let done_off = loop_head_off
        + (calc_mem_size(&s2_placeholder) + calc_mem_size(&s3_add_acc) + calc_mem_size(&s4_inc_i) + calc_mem_size(&s5_jump_back)) as u32;
    let s2_branch = e(Opcode::JumpIfNot, vec![Arg::U32(done_off), Arg::Expr(cond)]);
    let s6_ret = e(Opcode::Return, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(2)]))]);

    let func = roundtrip_and_compile(
        "SumToN",
        "Actor",
        vec![param("N", "IntProperty", CPF_PARM)],
        vec![param("Acc", "IntProperty", 0), param("I", "IntProperty", 0)],
        vec![s0_init_acc, s1_init_i, s2_branch, s3_add_acc, s4_inc_i, s5_jump_back, s6_ret],
        &syms,
        &[],
    );

    let vm = Vm::new();
    let res = vm.exec_function(&mut host, obj, &func, &mut [Value::Int(10)]).unwrap();
    assert_eq!(res.return_value, Value::Int(55));

    // Test PushExecutionFlow + PopExecutionFlowIfNot + PopExecutionFlow + ComputedJump (Ubergraph pattern).
    let syms_ub = vec![(1, SymbolRef::named("EntryPoint")), (2, SymbolRef::named("OutVal"))];
    let u0_cjump = e(Opcode::ComputedJump, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)]))]);
    let entry_a_off = calc_mem_size(&u0_cjump) as u32;
    let u1_push_ph = e(Opcode::PushExecutionFlow, vec![Arg::U32(0)]);
    let u2_pop_if_not = e(Opcode::PopExecutionFlowIfNot, vec![Arg::Expr(e(Opcode::False, vec![]))]);
    let u3_unreachable = e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(999)]))]);
    let entry_b_off = entry_a_off + (calc_mem_size(&u1_push_ph) + calc_mem_size(&u2_pop_if_not) + calc_mem_size(&u3_unreachable)) as u32;
    let u1_push = e(Opcode::PushExecutionFlow, vec![Arg::U32(entry_b_off)]);
    let u4_ret = e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(42)]))]);

    let uber = roundtrip_and_compile(
        "ExecuteUbergraph_Test",
        "Actor",
        vec![param("EntryPoint", "IntProperty", CPF_PARM)],
        vec![],
        vec![u0_cjump, u1_push, u2_pop_if_not, u3_unreachable, u4_ret],
        &syms_ub,
        &[],
    );
    let r = vm.exec_function(&mut host, obj, &uber, &mut [Value::Int(entry_a_off as i32)]).unwrap();
    assert_eq!(r.return_value, Value::Int(42));
}

#[test]
fn struct_member_mutation_array_ops_and_context_fail_silent() {
    let mut host = MemoryHost::new();
    let actor = host.spawn_object("Dino", "Actor");
    let mut stats = BTreeMap::new();
    stats.insert("Health".into(), Value::Float(100.0));
    host.set_property(actor, "Stats", Value::Struct { type_name: "DinoStats".into(), fields: stats }).unwrap();
    host.set_property(actor, "Items", Value::Array(vec![Value::Int(1), Value::Int(2)])).unwrap();

    let syms = vec![
        (1, SymbolRef::named("Stats")),
        (2, SymbolRef::named("Health")),
        (3, SymbolRef::named("Items")),
        (4, SymbolRef::with_owner("Array_Add", "KismetArrayLibrary")),
        (5, SymbolRef::named("NullObj")),
        (6, SymbolRef::named("ShouldNotRead")),
    ];

    // 1. Mutate `self.Stats.Health = 250.5` via EX_Let + EX_StructMemberContext + EX_InstanceVariable
    // 2. Replace `self.Items = [10, 20]` via EX_SetArray
    // 3. Append `30` to `self.Items` via KismetArrayLibrary::Array_Add (out/ref array mutation!)
    // 4. Null EX_Context_FailSilent returns Value::None safely without crashing
    // 5. Return `self.Stats.Health`
    let exprs = vec![
        e(
            Opcode::Let,
            vec![
                Arg::Expr(e(Opcode::StructMemberContext, vec![Arg::Obj(2), Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(1)]))])),
                Arg::Expr(e(Opcode::FloatConst, vec![Arg::U32(250.5f32.to_bits())])),
            ],
        ),
        e(
            Opcode::SetArray,
            vec![
                Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(3)])),
                Arg::Exprs(vec![
                    e(Opcode::IntConst, vec![Arg::U32(10)]),
                    e(Opcode::IntConst, vec![Arg::U32(20)]),
                    e(Opcode::EndArray, vec![]),
                ]),
            ],
        ),
        e(
            Opcode::FinalFunction,
            vec![
                Arg::Obj(4),
                Arg::Exprs(vec![
                    e(Opcode::InstanceVariable, vec![Arg::Obj(3)]),
                    e(Opcode::IntConst, vec![Arg::U32(30)]),
                    e(Opcode::EndFunctionParms, vec![]),
                ]),
            ],
        ),
        e(
            Opcode::ContextFailSilent,
            vec![
                Arg::Expr(e(Opcode::NoObject, vec![])),
                Arg::U32(0),
                Arg::Obj(6),
                Arg::U8(0),
                Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(6)])),
            ],
        ),
        e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::StructMemberContext,
                vec![Arg::Obj(2), Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(1)]))],
            ))],
        ),
    ];

    let func = roundtrip_and_compile("MutateAndCheck", "Actor", vec![], vec![], exprs, &syms, &[]);
    let vm = Vm::new();
    let res = vm.exec_function(&mut host, actor, &func, &mut []).unwrap();
    assert_eq!(res.return_value, Value::Float(250.5));
    assert_eq!(
        host.get_property(actor, "Items").unwrap(),
        Value::Array(vec![Value::Int(10), Value::Int(20), Value::Int(30)])
    );
}

#[test]
fn delegates_multicast_casts_and_nested_bp_calls_with_out_params() {
    let mut host = MemoryHost::new();
    host.register_class(ClassDef {
        name: "BaseDino".into(),
        super_class: Some("Actor".into()),
        interfaces: vec!["IDamageable".into()],
        defaults: BTreeMap::from([("BaseDmg".into(), Value::Int(15))]),
        functions: Default::default(),
    });
    host.register_class(ClassDef {
        name: "RexDino".into(),
        super_class: Some("BaseDino".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions: Default::default(),
    });

    let rex = host.spawn_object("Rex_0", "RexDino");
    host.set_property(rex, "Hits", Value::Int(0)).unwrap();
    host.set_property(rex, "OnHit", Value::MulticastDelegate(Vec::new())).unwrap();

    // Listener BP function: OnHitHandler(Amount: int) -> self.Hits += Amount
    let listener_syms = vec![
        (1, SymbolRef::named("Hits")),
        (2, SymbolRef::named("Amount")),
        (3, SymbolRef::with_owner("Add_IntInt", "KismetMathLibrary")),
    ];
    let listener_fn = roundtrip_and_compile(
        "OnHitHandler",
        "BaseDino",
        vec![param("Amount", "IntProperty", CPF_PARM)],
        vec![],
        vec![
            e(
                Opcode::Let,
                vec![
                    Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(1)])),
                    Arg::Expr(e(
                        Opcode::FinalFunction,
                        vec![
                            Arg::Obj(3),
                            Arg::Exprs(vec![
                                e(Opcode::InstanceVariable, vec![Arg::Obj(1)]),
                                e(Opcode::LocalVariable, vec![Arg::Obj(2)]),
                                e(Opcode::EndFunctionParms, vec![]),
                            ]),
                        ],
                    )),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
        ],
        &listener_syms,
        &[],
    );
    host.add_blueprint_function("BaseDino", listener_fn);

    // Callee BP function with out param: DoubleIntoOut(In: int, Out: out int)
    let out_syms = vec![
        (1, SymbolRef::named("In")),
        (2, SymbolRef::named("Out")),
        (3, SymbolRef::with_owner("Multiply_IntInt", "KismetMathLibrary")),
    ];
    let double_fn = roundtrip_and_compile(
        "DoubleIntoOut",
        "BaseDino",
        vec![param("In", "IntProperty", CPF_PARM), param("Out", "IntProperty", CPF_PARM | CPF_OUT_PARM)],
        vec![],
        vec![
            e(
                Opcode::Let,
                vec![
                    Arg::Expr(e(Opcode::LocalOutVariable, vec![Arg::Obj(2)])),
                    Arg::Expr(e(
                        Opcode::FinalFunction,
                        vec![
                            Arg::Obj(3),
                            Arg::Exprs(vec![
                                e(Opcode::LocalVariable, vec![Arg::Obj(1)]),
                                Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(2)])).into_expr(),
                                e(Opcode::EndFunctionParms, vec![]),
                            ]),
                        ],
                    )),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
        ],
        &out_syms,
        &[],
    );
    host.add_blueprint_function("BaseDino", double_fn);

    // Caller BP function: binds delegate, adds to multicast, broadcasts (amount = 7), tests casts + nested out param call!
    let caller_syms = vec![
        (1, SymbolRef::named("TmpDel")),
        (2, SymbolRef::named("OnHit")),
        (3, SymbolRef::named("OnHitSig")),
        (4, SymbolRef::class_ref("BaseDino")),
        (5, SymbolRef::class_ref("IDamageable")),
        (6, SymbolRef::named("Doubled")),
        (7, SymbolRef::with_owner("DoubleIntoOut", "BaseDino")),
        (8, SymbolRef::named("BaseDmg")),
    ];
    let caller_names = ["OnHitHandler"];
    let caller_fn = roundtrip_and_compile(
        "RunScenario",
        "RexDino",
        vec![],
        vec![param("TmpDel", "DelegateProperty", 0), param("Doubled", "IntProperty", 0)],
        vec![
            // BindDelegate(OnHitHandler, TmpDel, Self)
            e(
                Opcode::BindDelegate,
                vec![Arg::Name(nr(0)), Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)])), Arg::Expr(e(Opcode::SelfObj, vec![]))],
            ),
            // AddMulticastDelegate(OnHit, TmpDel)
            e(
                Opcode::AddMulticastDelegate,
                vec![Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(2)])), Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)]))],
            ),
            // CallMulticastDelegate(OnHitSig, [OnHit, 7, EndFunctionParms])
            e(
                Opcode::CallMulticastDelegate,
                vec![
                    Arg::Obj(3),
                    Arg::Exprs(vec![
                        e(Opcode::InstanceVariable, vec![Arg::Obj(2)]),
                        e(Opcode::IntConst, vec![Arg::U32(7)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            ),
            // Assert DynamicCast<BaseDino>(Self) -> ObjectToBool == true
            e(
                Opcode::Assert,
                vec![
                    Arg::U16(10),
                    Arg::U8(0),
                    Arg::Expr(e(
                        Opcode::PrimitiveCast,
                        vec![
                            Arg::U8(CastToken::ObjectToBool as u8),
                            Arg::Expr(e(Opcode::DynamicCast, vec![Arg::Obj(4), Arg::Expr(e(Opcode::SelfObj, vec![]))])),
                        ],
                    )),
                ],
            ),
            // Assert ObjToInterfaceCast<IDamageable>(Self) -> InterfaceToBool == true
            e(
                Opcode::Assert,
                vec![
                    Arg::U16(11),
                    Arg::U8(0),
                    Arg::Expr(e(
                        Opcode::PrimitiveCast,
                        vec![
                            Arg::U8(CastToken::InterfaceToBool as u8),
                            Arg::Expr(e(Opcode::ObjToInterfaceCast, vec![Arg::Obj(5), Arg::Expr(e(Opcode::SelfObj, vec![]))])),
                        ],
                    )),
                ],
            ),
            // Call nested BP function DoubleIntoOut(21, out Doubled)
            e(
                Opcode::FinalFunction,
                vec![
                    Arg::Obj(7),
                    Arg::Exprs(vec![
                        e(Opcode::IntConst, vec![Arg::U32(21)]),
                        e(Opcode::LocalVariable, vec![Arg::Obj(6)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            ),
            // RemoveMulticastDelegate(OnHit, TmpDel) & ClearMulticastDelegate(OnHit)
            e(
                Opcode::RemoveMulticastDelegate,
                vec![Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(2)])), Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)]))],
            ),
            e(Opcode::ClearMulticastDelegate, vec![Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(2)]))]),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(6)]))]),
        ],
        &caller_syms,
        &caller_names,
    );

    let vm = Vm::new();
    let res = vm.exec_function(&mut host, rex, &caller_fn, &mut []).unwrap();
    assert_eq!(res.return_value, Value::Int(42));
    assert_eq!(host.get_property(rex, "Hits").unwrap(), Value::Int(7));
    assert_eq!(host.get_property(rex, "OnHit").unwrap(), Value::MulticastDelegate(vec![]));
}

trait IntoExpr {
    fn into_expr(self) -> Expr;
}

impl IntoExpr for Arg {
    fn into_expr(self) -> Expr {
        match self {
            Arg::Expr(ex) => ex,
            _ => unreachable!(),
        }
    }
}

#[test]
fn kismet_math_string_array_and_system_thunks() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("MathTester", "Actor");
    let vm = Vm::new();

    // Math
    assert_eq!(vm.call_by_name(&mut host, obj, "Add_IntInt", &mut [Value::Int(19), Value::Int(23)]).unwrap().return_value, Value::Int(42));
    assert_eq!(vm.call_by_name(&mut host, obj, "Lerp", &mut [Value::Float(10.0), Value::Float(20.0), Value::Float(0.25)]).unwrap().return_value, Value::Float(12.5));
    assert_eq!(vm.call_by_name(&mut host, obj, "Dot_VectorVector", &mut [Value::Vector(Vec3::new(1.0, 2.0, 3.0)), Value::Vector(Vec3::new(4.0, 5.0, 6.0))]).unwrap().return_value, Value::Float(32.0));

    // String
    assert_eq!(vm.call_by_name(&mut host, obj, "Concat_StrStr", &mut [Value::Str("Open".into()), Value::Str("ARK".into())]).unwrap().return_value, Value::Str("OpenARK".into()));
    assert_eq!(vm.call_by_name(&mut host, obj, "Len", &mut [Value::Str("OpenARK".into())]).unwrap().return_value, Value::Int(7));
    assert_eq!(vm.call_by_name(&mut host, obj, "ToUpper", &mut [Value::Str("dodo".into())]).unwrap().return_value, Value::Str("DODO".into()));

    // Array
    let mut arr_args = vec![Value::Array(vec![Value::Int(5), Value::Int(10)]), Value::Int(15)];
    let idx = vm.call_by_name(&mut host, obj, "Array_Add", &mut arr_args).unwrap().return_value;
    assert_eq!(idx, Value::Int(2));
    assert_eq!(arr_args[0], Value::Array(vec![Value::Int(5), Value::Int(10), Value::Int(15)]));

    // System
    assert_eq!(vm.call_by_name(&mut host, obj, "IsValid", &mut [Value::Object(Some(obj))]).unwrap().return_value, Value::Bool(true));
    assert_eq!(vm.call_by_name(&mut host, obj, "GetObjectName", &mut [Value::Object(Some(obj))]).unwrap().return_value, Value::Str("MathTester".into()));
    vm.call_by_name(&mut host, obj, "PrintString", &mut [Value::Object(Some(obj)), Value::Str("Boot OK".into())]).unwrap();
    assert_eq!(host.print_log, vec!["Boot OK".to_string()]);
}

#[test]
fn runaway_loop_guard_stops_infinite_loop() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("Looper", "Actor");
    let func = roundtrip_and_compile("InfiniteLoop", "Actor", vec![], vec![], vec![e(Opcode::Jump, vec![Arg::U32(0)])], &[], &[]);
    let mut vm = Vm::new();
    vm.step_limit = 500;
    let err = vm.exec_function(&mut host, obj, &func, &mut []).unwrap_err();
    assert!(matches!(err, VmError::StepLimitExceeded { limit: 500, .. }));
}

#[test]
fn all_ark_pdb_opcodes_are_supported_in_census() {
    // Every single EExprToken from ShooterGameServer.pdb (all 67 tokens) must be supported (100% coverage).
    let pdb_tokens: &[u8] = &[
        0x00, 0x01, 0x02, 0x04, 0x06, 0x07, 0x09, 0x0b, 0x0f, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18,
        0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
        0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x2f, 0x30, 0x31, 0x32, 0x34, 0x38, 0x42, 0x43, 0x44, 0x48,
        0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f, 0x50, 0x51, 0x52, 0x53, 0x54, 0x56, 0x57, 0x58, 0x5a, 0x5b,
        0x5c, 0x5d, 0x5e, 0x5f, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65,
    ];
    for &t in pdb_tokens {
        assert!(is_supported_token(t), "token 0x{t:02x} must be supported");
    }
    assert!(CastToken::from_byte(0x46).is_some());
    assert!(CastToken::from_byte(0x47).is_some());
    assert!(CastToken::from_byte(0x49).is_some());
}

#[test]
fn cooked_uasset_package_loads_cdo_and_executes_blueprint_function() {
    // Build a real UE 4.5 cooked .uasset package (identical wire format to ASE's DayCycleManagerBase.uasset)
    // containing:
    //   - Class `TestTempMgr_C` (super `Actor`)
    //   - CDO `Default__TestTempMgr_C` with tagged FloatProperty `BaseTemperature = 22.5`
    //   - Function `GetAdjustedTemp(Bonus: float, OutTemp: out float)` computing `OutTemp = BaseTemperature + Bonus`
    use ark_package::fields::{Class, Field, PropertyExtra, StructPart, write_field};
    use ark_package::props::RF_CLASS_DEFAULT_OBJECT;
    use ark_package::summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary};
    use ark_package::{Export, Import, Package, Region};
    use ue_archive::tagged::{self, Tag};
    use ue_archive::ArkStr;

    let names_raw = [
        "None",
        "/Script/CoreUObject",
        "/Script/Engine",
        "Package",
        "Class",
        "BlueprintGeneratedClass",
        "Function",
        "FloatProperty",
        "Actor",
        "KismetMathLibrary",
        "Default__KismetMathLibrary",
        "Add_FloatFloat",
        "TestTempMgr_C",
        "Default__TestTempMgr_C",
        "BaseTemperature",
        "GetAdjustedTemp",
        "Bonus",
        "OutTemp",
    ];
    let names: Vec<ArkStr> = names_raw.iter().map(|s| ArkStr::new(s)).collect();
    let n = |s: &str| NameRef { index: names_raw.iter().position(|&w| w == s).unwrap() as i32, instance: 0 };

    // Imports (negative 1-based):
    // -1: /Script/CoreUObject (Package)
    // -2: /Script/Engine (Package)
    // -3: BlueprintGeneratedClass (Class, outer -2)
    // -4: Function (Class, outer -1)
    // -5: FloatProperty (Class, outer -1)
    // -6: Actor (Class, outer -2)
    // -7: KismetMathLibrary (Class, outer -2)
    // -8: Default__KismetMathLibrary (KismetMathLibrary, outer -2)
    // -9: Add_FloatFloat (Function, outer -7)
    let imports = vec![
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Package"), outer: 0, object_name: n("/Script/CoreUObject") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Package"), outer: 0, object_name: n("/Script/Engine") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Class"), outer: -2, object_name: n("BlueprintGeneratedClass") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Class"), outer: -1, object_name: n("Function") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Class"), outer: -1, object_name: n("FloatProperty") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Class"), outer: -2, object_name: n("Actor") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Class"), outer: -2, object_name: n("KismetMathLibrary") },
        Import { class_package: n("/Script/Engine"), class_name: n("KismetMathLibrary"), outer: -2, object_name: n("Default__KismetMathLibrary") },
        Import { class_package: n("/Script/CoreUObject"), class_name: n("Function"), outer: -7, object_name: n("Add_FloatFloat") },
    ];

    // Exports (positive 1-based):
    // 1: BaseTemperature (FloatProperty, outer 5)
    // 2: Bonus (FloatProperty, outer 4, next 3)
    // 3: OutTemp (FloatProperty, outer 4, next 0)
    // 4: GetAdjustedTemp (Function, outer 5, children 2)
    // 5: TestTempMgr_C (BlueprintGeneratedClass, outer 0, super -6, cdo 6)
    // 6: Default__TestTempMgr_C (TestTempMgr_C, outer 0, RF_ClassDefaultObject)
    let empty_obj_prefix = |w: &mut Writer| {
        w.name(n("None")); // empty tagged properties
        w.u32(0); // GUID flag = 0
    };

    let mut b1 = Writer::default();
    empty_obj_prefix(&mut b1);
    write_field(&mut b1, &Field::Property { next: 0, array_dim: 1, flags: 0, rep_notify: n("None"), extra: PropertyExtra::None });

    let mut b2 = Writer::default();
    empty_obj_prefix(&mut b2);
    write_field(&mut b2, &Field::Property { next: 3, array_dim: 1, flags: CPF_PARM, rep_notify: n("None"), extra: PropertyExtra::None });

    let mut b3 = Writer::default();
    empty_obj_prefix(&mut b3);
    write_field(&mut b3, &Field::Property { next: 0, array_dim: 1, flags: CPF_PARM | CPF_OUT_PARM, rep_notify: n("None"), extra: PropertyExtra::None });

    // Script for GetAdjustedTemp:
    //   Let(LocalOutVariable(OutTemp=3),
    //       Context(ObjectConst(Default__KismetMathLibrary=-8), 0, 0, 0,
    //               FinalFunction(Add_FloatFloat=-9, [InstanceVariable(BaseTemperature=1), LocalVariable(Bonus=2), EndFunctionParms])))
    //   Return(Nothing)
    let exprs = vec![
        e(
            Opcode::Let,
            vec![
                Arg::Expr(e(Opcode::LocalOutVariable, vec![Arg::Obj(3)])),
                Arg::Expr(e(
                    Opcode::Context,
                    vec![
                        Arg::Expr(e(Opcode::ObjectConst, vec![Arg::Obj(-8)])),
                        Arg::U32(0),
                        Arg::Obj(0),
                        Arg::U8(0),
                        Arg::Expr(e(
                            Opcode::FinalFunction,
                            vec![
                                Arg::Obj(-9),
                                Arg::Exprs(vec![
                                    e(Opcode::InstanceVariable, vec![Arg::Obj(1)]),
                                    e(Opcode::LocalVariable, vec![Arg::Obj(2)]),
                                    e(Opcode::EndFunctionParms, vec![]),
                                ]),
                            ],
                        )),
                    ],
                )),
            ],
        ),
        e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
    ];
    let mem_size: usize = exprs.iter().map(calc_mem_size).sum();
    let mut b4 = Writer::default();
    empty_obj_prefix(&mut b4);
    write_field(
        &mut b4,
        &Field::Function {
            st: StructPart { next: 0, super_struct: 0, children: 2, script: Script { memory_size: mem_size as i32, exprs } },
            flags: 0x0402_0000,
            rep_offset: None,
        },
    );

    let mut b5 = Writer::default();
    empty_obj_prefix(&mut b5);
    write_field(
        &mut b5,
        &Field::Class(Box::new(Class {
            st: StructPart { next: 0, super_struct: -6, children: 1, script: Script::default() },
            func_map: vec![(n("GetAdjustedTemp"), 4)],
            flags: 0,
            within: 0,
            config_name: n("None"),
            generated_by: 0,
            interfaces: vec![],
            unused: 0,
            unused_name: n("None"),
            cooked: 1,
            default_object: 6,
        })),
    );

    let mut b6 = Writer::default();
    tagged::write_tag(&mut b6, n("BaseTemperature"), n("FloatProperty"), 4, 0, Tag::None);
    b6.f32(22.5);
    b6.name(n("None"));

    let bodies = [b1.into_vec(), b2.into_vec(), b3.into_vec(), b4.into_vec(), b5.into_vec(), b6.into_vec()];
    let make_exp = |class, super_index, outer, name, flags, size| Export {
        class,
        super_index,
        outer,
        object_name: n(name),
        object_flags: flags,
        serial_size: size as i64,
        serial_offset: 0,
        forced_export: 0,
        not_for_client: 0,
        not_for_server: 0,
        package_guid: [0; 16],
        package_flags: 0,
        not_for_editor_game: 0,
    };
    let mut exports = vec![
        make_exp(-5, 0, 5, "BaseTemperature", 1, bodies[0].len()),
        make_exp(-5, 0, 4, "Bonus", 1, bodies[1].len()),
        make_exp(-5, 0, 4, "OutTemp", 1, bodies[2].len()),
        make_exp(-4, 0, 5, "GetAdjustedTemp", 1, bodies[3].len()),
        make_exp(-3, -6, 0, "TestTempMgr_C", 9, bodies[4].len()),
        make_exp(5, 0, 0, "Default__TestTempMgr_C", RF_CLASS_DEFAULT_OBJECT | 9, bodies[5].len()),
    ];

    let mut summary = Summary {
        legacy_file_version: -3,
        legacy_ue3_version: Some(864),
        file_version_ue4: 405,
        file_version_licensee_ue4: 10,
        custom_versions: vec![],
        total_header_size: 0,
        folder_name: ArkStr::new("None"),
        package_flags: 0x8000_0000,
        name_count: names.len() as i32,
        name_offset: 0,
        export_count: exports.len() as i32,
        export_offset: 0,
        import_count: imports.len() as i32,
        import_offset: 0,
        depends_offset: 0,
        string_asset_refs: Some((0, 0)),
        thumbnail_table_offset: 0,
        guid: [1; 16],
        generations: vec![(exports.len() as i32, names.len() as i32)],
        engine_version: EngineVersion { major: 0, minor: 0, patch: 0, changelist: 0, branch: ArkStr::Empty },
        compression_flags: 0,
        compressed_chunks: vec![],
        package_source: 0x1234,
        package_id: Some(0x1234),
        additional_packages_to_cook: vec![],
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(0),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(vec![]),
    };
    let region_kinds = [Region::Summary, Region::Names, Region::Imports, Region::Exports];
    let mut pkg = Package {
        summary: summary.clone(),
        names,
        imports,
        exports: exports.clone(),
        depends: vec![],
        string_asset_refs: vec![],
        asset_registry: vec![],
        world_tile: None,
        regions: region_kinds.iter().map(|r| (0, 0, r.clone())).collect(),
    };
    let mut at = 0usize;
    let mut starts = Vec::new();
    for i in 0..region_kinds.len() {
        starts.push(at);
        let one = Package { regions: vec![(0, 0, pkg.regions[i].2.clone())], ..pkg.clone() };
        at += one.write_header().len();
    }
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.total_header_size = at as i32;
    let mut data_at = at as i64;
    for (exp, body) in exports.iter_mut().zip(&bodies) {
        exp.serial_offset = data_at;
        data_at += body.len() as i64;
    }
    summary.bulk_data_start_offset = Some(data_at);
    pkg.summary = summary;
    pkg.exports = exports;

    let mut raw = pkg.write_header();
    for body in &bodies {
        raw.extend_from_slice(body);
    }
    raw.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());

    // Now load the cooked .uasset bytes straight into ark-bpvm and execute GetAdjustedTemp(7.5)!
    let mut host = MemoryHost::new();
    let loaded = load_package_bytes(&raw, &mut host).expect("load cooked .uasset");
    assert_eq!(loaded.classes, vec!["TestTempMgr_C".to_string()]);
    let mgr = host.spawn_object("Mgr_0", "TestTempMgr_C");
    assert_eq!(host.get_property(mgr, "BaseTemperature").unwrap(), Value::Float(22.5));

    let vm = Vm::new();
    let mut args = vec![Value::Float(7.5), Value::Float(0.0)];
    let res = vm.call_by_name(&mut host, mgr, "GetAdjustedTemp", &mut args).unwrap();
    assert_eq!(args[1], Value::Float(30.0));
    assert_eq!(res.out_params.get("OutTemp"), Some(&Value::Float(30.0)));
}

#[test]
fn remaining_opcodes_virtual_dispatch_casts_let_variants_and_flow_ops() {
    let mut host = MemoryHost::new();
    host.register_class(ClassDef {
        name: "BaseUnit".into(),
        super_class: Some("Actor".into()),
        interfaces: vec!["IAlpha".into(), "IBeta".into()],
        defaults: BTreeMap::from([("Power".into(), Value::Int(100))]),
        functions: Default::default(),
    });
    host.register_class(ClassDef {
        name: "BossUnit".into(),
        super_class: Some("BaseUnit".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions: Default::default(),
    });

    // Virtual override on BossUnit: GetBonus() -> 77
    let base_bonus = roundtrip_and_compile("GetBonus", "BaseUnit", vec![], vec![], vec![e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(10)]))])], &[], &[]);
    let boss_bonus = roundtrip_and_compile("GetBonus", "BossUnit", vec![], vec![], vec![e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(77)]))])], &[], &[]);
    host.add_blueprint_function("BaseUnit", base_bonus);
    host.add_blueprint_function("BossUnit", boss_bonus);

    let boss = host.spawn_object("Boss_1", "BossUnit");
    host.set_property(boss, "Power", Value::Int(999)).unwrap(); // instance differs from CDO default 100

    let syms = vec![
        (1, SymbolRef::named("B")),
        (2, SymbolRef::named("Obj")),
        (3, SymbolRef::named("Weak")),
        (4, SymbolRef::named("Del")),
        (5, SymbolRef::named("Mc")),
        (6, SymbolRef::class_ref("BaseUnit")),
        (7, SymbolRef::class_ref("BossUnit")),
        (8, SymbolRef::class_ref("IAlpha")),
        (9, SymbolRef::class_ref("IBeta")),
        (10, SymbolRef::named("Power")),
    ];
    let names = ["GetBonus", "SomeFn"];

    let s_trace = e(Opcode::Tracepoint, vec![]);
    let s_wtrace = e(Opcode::WireTracepoint, vec![]);
    let s_brk = e(Opcode::Breakpoint, vec![]);
    let s_dep = e(Opcode::DeprecatedOp4A, vec![]);
    let s_let_bool = e(Opcode::LetBool, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)])), Arg::Expr(e(Opcode::IntOne, vec![]))]);
    let s_let_obj = e(Opcode::LetObj, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(2)])), Arg::Expr(e(Opcode::SelfObj, vec![]))]);
    let s_let_weak = e(Opcode::LetWeakObjPtr, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(3)])), Arg::Expr(e(Opcode::SelfObj, vec![]))]);
    let s_let_del = e(Opcode::LetDelegate, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(4)])), Arg::Expr(e(Opcode::InstanceDelegate, vec![Arg::Name(nr(1))]))]);
    let s_let_mc = e(Opcode::LetMulticastDelegate, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(5)])), Arg::Expr(e(Opcode::Nothing, vec![]))]);
    let s_skip = e(Opcode::Skip, vec![Arg::U32(0), Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(1)]))]);

    // PushExecutionFlow -> PopExecutionFlow jumps over unreachable statement to VirtualFunction return.
    let prefix_len = [
        &s_trace, &s_wtrace, &s_brk, &s_dep, &s_let_bool, &s_let_obj, &s_let_weak, &s_let_del, &s_let_mc, &s_skip,
    ]
    .iter()
    .map(|x| calc_mem_size(x))
    .sum::<usize>() as u32;
    let s_push_ph = e(Opcode::PushExecutionFlow, vec![Arg::U32(0)]);
    let s_pop = e(Opcode::PopExecutionFlow, vec![]);
    let s_bad = e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntZero, vec![]))]);
    let target_off = prefix_len + (calc_mem_size(&s_push_ph) + calc_mem_size(&s_pop) + calc_mem_size(&s_bad)) as u32;
    let s_push = e(Opcode::PushExecutionFlow, vec![Arg::U32(target_off)]);
    let s_vcall = e(
        Opcode::Return,
        vec![Arg::Expr(e(Opcode::VirtualFunction, vec![Arg::Name(nr(0)), Arg::Exprs(vec![e(Opcode::EndFunctionParms, vec![])])]))],
    );
    let s_eos = e(Opcode::EndOfScript, vec![]);

    let f = roundtrip_and_compile(
        "ExerciseAll",
        "BaseUnit",
        vec![],
        vec![
            param("B", "BoolProperty", 0),
            param("Obj", "ObjectProperty", 0),
            param("Weak", "WeakObjectProperty", 0),
            param("Del", "DelegateProperty", 0),
            param("Mc", "MulticastDelegateProperty", 0),
        ],
        vec![s_trace, s_wtrace, s_brk, s_dep, s_let_bool, s_let_obj, s_let_weak, s_let_del, s_let_mc, s_skip, s_push, s_pop, s_bad, s_vcall, s_eos],
        &syms,
        &names,
    );

    let vm = Vm::new();
    let res = vm.exec_function(&mut host, boss, &f, &mut []).unwrap();
    assert_eq!(res.return_value, Value::Int(77)); // BossUnit override dispatched!
    assert_eq!(host.trace_log.len(), 3);

    // MetaCast<BaseUnit>(BossUnit) -> Class(BossUnit), MetaCast<BossUnit>(BaseUnit) -> Class(None)
    let meta_ok = roundtrip_and_compile(
        "MetaOk",
        "BaseUnit",
        vec![],
        vec![],
        vec![e(Opcode::Return, vec![Arg::Expr(e(Opcode::MetaCast, vec![Arg::Obj(6), Arg::Expr(e(Opcode::ObjectConst, vec![Arg::Obj(7)]))]))])],
        &syms,
        &names,
    );
    assert_eq!(vm.exec_function(&mut host, boss, &meta_ok, &mut []).unwrap().return_value, Value::Class(Some("BossUnit".into())));

    // CrossInterfaceCast + InterfaceContext + PrimitiveCast(ObjectToInterface)
    let cross = roundtrip_and_compile(
        "CrossIface",
        "BaseUnit",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::InterfaceContext,
                vec![Arg::Expr(e(
                    Opcode::CrossInterfaceCast,
                    vec![
                        Arg::Obj(9),
                        Arg::Expr(e(
                            Opcode::PrimitiveCast,
                            vec![Arg::U8(CastToken::ObjectToInterface as u8), Arg::Expr(e(Opcode::SelfObj, vec![]))],
                        )),
                    ],
                ))],
            ))],
        )],
        &syms,
        &names,
    );
    assert_eq!(vm.exec_function(&mut host, boss, &cross, &mut []).unwrap().return_value, Value::Object(Some(boss)));

    // Direct IR tests for DefaultVariable, SwitchValue, ArrayConst, ArrayGetByRef (not in UE 4.5 SerializeExpr)
    let direct = CompiledFunction {
        name: "DirectIr".into(),
        owner_class: "BaseUnit".into(),
        function_flags: 0,
        params: vec![],
        locals: vec![param("Arr", "ArrayProperty", 0)],
        memory_size: 4,
        offset_to_stmt: [(0, 0), (1, 1), (2, 2), (3, 3)].into_iter().collect(),
        stmts: vec![
            // Arr = ArrayConst([10, 20, 30])
            CompiledExpr {
                token: Opcode::Let as u8,
                mem_offset: 0,
                args: vec![
                    CompiledArg::Expr(Box::new(CompiledExpr { token: Opcode::LocalVariable as u8, mem_offset: 0, args: vec![CompiledArg::Sym(SymbolRef::named("Arr"))] })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::ArrayConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::Exprs(vec![
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 0, args: vec![CompiledArg::U32(10)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 0, args: vec![CompiledArg::U32(20)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 0, args: vec![CompiledArg::U32(30)] },
                            CompiledExpr { token: Opcode::EndArray as u8, mem_offset: 0, args: vec![] },
                        ])],
                    })),
                ],
            },
            // Arr[1] = DefaultVariable(Power)  (100, NOT instance's 999!)
            CompiledExpr {
                token: Opcode::Let as u8,
                mem_offset: 1,
                args: vec![
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::ArrayGetByRef as u8,
                        mem_offset: 1,
                        args: vec![
                            CompiledArg::Expr(Box::new(CompiledExpr { token: Opcode::LocalVariable as u8, mem_offset: 1, args: vec![CompiledArg::Sym(SymbolRef::named("Arr"))] })),
                            CompiledArg::Expr(Box::new(CompiledExpr { token: Opcode::IntOne as u8, mem_offset: 1, args: vec![] })),
                        ],
                    })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::DefaultVariable as u8,
                        mem_offset: 1,
                        args: vec![CompiledArg::Sym(SymbolRef::named("Power"))],
                    })),
                ],
            },
            // Return SwitchValue(Arr[1], [50 -> 1, 100 -> 2, default -> 3])
            CompiledExpr {
                token: Opcode::Return as u8,
                mem_offset: 2,
                args: vec![CompiledArg::Expr(Box::new(CompiledExpr {
                    token: Opcode::SwitchValue as u8,
                    mem_offset: 2,
                    args: vec![
                        CompiledArg::Expr(Box::new(CompiledExpr {
                            token: Opcode::ArrayGetByRef as u8,
                            mem_offset: 2,
                            args: vec![
                                CompiledArg::Expr(Box::new(CompiledExpr { token: Opcode::LocalVariable as u8, mem_offset: 2, args: vec![CompiledArg::Sym(SymbolRef::named("Arr"))] })),
                                CompiledArg::Expr(Box::new(CompiledExpr { token: Opcode::IntOne as u8, mem_offset: 2, args: vec![] })),
                            ],
                        })),
                        CompiledArg::Exprs(vec![
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 2, args: vec![CompiledArg::U32(50)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 2, args: vec![CompiledArg::U32(1)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 2, args: vec![CompiledArg::U32(100)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 2, args: vec![CompiledArg::U32(2)] },
                            CompiledExpr { token: Opcode::IntConst as u8, mem_offset: 2, args: vec![CompiledArg::U32(3)] },
                        ]),
                    ],
                }))],
            },
        ],
    };
    assert_eq!(vm.exec_function(&mut host, boss, &direct, &mut []).unwrap().return_value, Value::Int(2));
}

#[test]
fn final_function_super_call_dispatches_non_virtually() {
    let mut host = MemoryHost::new();
    host.register_class(ClassDef {
        name: "ParentBuff".into(),
        super_class: None,
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions: Default::default(),
    });
    host.register_class(ClassDef {
        name: "ChildBuff".into(),
        super_class: Some("ParentBuff".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions: Default::default(),
    });

    // ParentBuff::Compute() -> 10
    let parent_fn = roundtrip_and_compile("Compute", "ParentBuff", vec![], vec![], vec![e(Opcode::Return, vec![Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(10)]))])], &[], &[]);
    // ChildBuff::Compute() -> FinalFunction(ParentBuff::Compute) + 5 == 15 (must NOT recurse infinitely!)
    let child_syms = vec![
        (1, SymbolRef::with_owner("Compute", "ParentBuff")),
        (2, SymbolRef::with_owner("Add_IntInt", "KismetMathLibrary")),
    ];
    let child_fn = roundtrip_and_compile(
        "Compute",
        "ChildBuff",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::FinalFunction,
                vec![
                    Arg::Obj(2),
                    Arg::Exprs(vec![
                        e(Opcode::FinalFunction, vec![Arg::Obj(1), Arg::Exprs(vec![e(Opcode::EndFunctionParms, vec![])])]),
                        e(Opcode::IntConst, vec![Arg::U32(5)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            ))],
        )],
        &child_syms,
        &[],
    );
    host.add_blueprint_function("ParentBuff", parent_fn);
    host.add_blueprint_function("ChildBuff", child_fn);

    let child = host.spawn_object("Child_0", "ChildBuff");
    let vm = Vm::new();
    let res = vm.call_by_name(&mut host, child, "Compute", &mut []).unwrap();
    assert_eq!(res.return_value, Value::Int(15));
}

#[test]
fn kismet_array_custom_thunk_metadata_arg_is_handled() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("Candy", "Actor");
    host.set_property(obj, "Weights", Value::Array(vec![Value::Float(2.0), Value::Float(4.0)])).unwrap();

    let arr_prop_sym = SymbolRef {
        package_index: 1,
        name: "Weights".into(),
        owner: Some("Actor".into()),
        class_name: "ArrayProperty".into(),
        full_path: "Actor.Weights".into(),
        is_class: false,
    };
    let syms = vec![
        (1, arr_prop_sym),
        (2, SymbolRef::named("OutItem")),
        (3, SymbolRef::with_owner("Array_Get", "KismetArrayLibrary")),
    ];
    // Cooked UE 4.5 bytecode emits `Array_Get(Weights, ObjectConst(Weights:ArrayProperty), 1, OutItem)`
    let func = roundtrip_and_compile(
        "ReadSecondWeight",
        "Actor",
        vec![],
        vec![param("OutItem", "FloatProperty", 0)],
        vec![
            e(
                Opcode::FinalFunction,
                vec![
                    Arg::Obj(3),
                    Arg::Exprs(vec![
                        e(Opcode::InstanceVariable, vec![Arg::Obj(1)]),
                        e(Opcode::ObjectConst, vec![Arg::Obj(1)]),
                        e(Opcode::IntOne, vec![]),
                        e(Opcode::LocalVariable, vec![Arg::Obj(2)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(2)]))]),
        ],
        &syms,
        &[],
    );

    let vm = Vm::new();
    let res = vm.exec_function(&mut host, obj, &func, &mut []).unwrap();
    assert_eq!(res.return_value, Value::Float(4.0));
}

#[test]
fn decompile_parity_null_context_dynamic_cast_instance_delegate_and_array_get_by_ref() {
    use crate::program::{CompiledArg, CompiledExpr, CompiledFunction};

    let mut host = MemoryHost::new();
    host.register_class(ClassDef {
        name: "BaseActor".into(),
        super_class: None,
        interfaces: vec!["IDamageable".into()],
        defaults: BTreeMap::new(),
        functions: std::collections::HashMap::new(),
    });
    let actor = host.spawn_object("Hero", "BaseActor");
    let vm = Vm::new();

    // 1. Null Context (`UObject::ProcessContextOpcode @ 0x141fc1fa0`): returns typed zero-default
    //    from `rval_prop` (`FloatProperty` -> `Float(0.0)`), not untyped `Value::None`.
    let rval_float_sym = SymbolRef {
        package_index: 1,
        name: "Health".into(),
        owner: Some("BaseActor".into()),
        class_name: "FloatProperty".into(),
        full_path: "BaseActor.Health".into(),
        is_class: false,
    };
    let null_ctx_fn = roundtrip_and_compile(
        "NullCtx",
        "BaseActor",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::Context,
                vec![
                    Arg::Expr(e(Opcode::NoObject, vec![])),
                    Arg::U32(0),
                    Arg::Obj(1),
                    Arg::U8(0),
                    Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(1)])),
                ],
            ))],
        )],
        &[(1, rval_float_sym)],
        &[],
    );
    assert_eq!(vm.exec_function(&mut host, actor, &null_ctx_fn, &mut []).unwrap().return_value, Value::Float(0.0));

    // 2. DynamicCast (`UObject::execDynamicCast @ 0x141fc3280`): casts to interface or returns null without error.
    let cast_iface_fn = roundtrip_and_compile(
        "CastIface",
        "BaseActor",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::DynamicCast,
                vec![Arg::Obj(1), Arg::Expr(e(Opcode::SelfObj, vec![]))],
            ))],
        )],
        &[(1, SymbolRef::class_ref("IDamageable"))],
        &[],
    );
    assert_eq!(
        vm.exec_function(&mut host, actor, &cast_iface_fn, &mut []).unwrap().return_value,
        Value::Interface { object: Some(actor), interface_class: Some("IDamageable".into()) }
    );

    let cast_fail_fn = roundtrip_and_compile(
        "CastFail",
        "BaseActor",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(
                Opcode::DynamicCast,
                vec![Arg::Obj(1), Arg::Expr(e(Opcode::SelfObj, vec![]))],
            ))],
        )],
        &[(1, SymbolRef::class_ref("UnrelatedClass"))],
        &[],
    );
    assert_eq!(vm.exec_function(&mut host, actor, &cast_fail_fn, &mut []).unwrap().return_value, Value::Object(None));

    // 3. InstanceDelegate("None") (`UObject::execInstanceDelegate @ 0x141fc2d50`): binds null object.
    let none_del_fn = roundtrip_and_compile(
        "NoneDel",
        "BaseActor",
        vec![],
        vec![],
        vec![e(
            Opcode::Return,
            vec![Arg::Expr(e(Opcode::InstanceDelegate, vec![Arg::Name(NameRef { index: 0, instance: 0 })]))],
        )],
        &[],
        &["None"],
    );
    assert_eq!(
        vm.exec_function(&mut host, actor, &none_del_fn, &mut []).unwrap().return_value,
        Value::Delegate(DelegateRef { object: None, function: "None".into() })
    );

    // 4. ArrayGetByRef out-of-bounds: returns typed zero default AND writing through it does NOT auto-resize.
    host.set_property(actor, "Nums", Value::Array(vec![Value::Int(10), Value::Int(20)])).unwrap();
    let oob_ref_fn = CompiledFunction {
        name: "OobRef".into(),
        owner_class: "BaseActor".into(),
        function_flags: 0,
        params: vec![],
        locals: vec![],
        memory_size: 2,
        stmts: vec![
            CompiledExpr {
                token: Opcode::Let as u8,
                mem_offset: 0,
                args: vec![
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::ArrayGetByRef as u8,
                        mem_offset: 0,
                        args: vec![
                            CompiledArg::Expr(Box::new(CompiledExpr {
                                token: Opcode::InstanceVariable as u8,
                                mem_offset: 0,
                                args: vec![CompiledArg::Sym(SymbolRef::named("Nums"))],
                            })),
                            CompiledArg::Expr(Box::new(CompiledExpr {
                                token: Opcode::IntConst as u8,
                                mem_offset: 0,
                                args: vec![CompiledArg::U32(99)],
                            })),
                        ],
                    })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::IntConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::U32(777)],
                    })),
                ],
            },
            CompiledExpr {
                token: Opcode::Return as u8,
                mem_offset: 1,
                args: vec![CompiledArg::Expr(Box::new(CompiledExpr {
                    token: Opcode::ArrayGetByRef as u8,
                    mem_offset: 1,
                    args: vec![
                        CompiledArg::Expr(Box::new(CompiledExpr {
                            token: Opcode::InstanceVariable as u8,
                            mem_offset: 1,
                            args: vec![CompiledArg::Sym(SymbolRef::named("Nums"))],
                        })),
                        CompiledArg::Expr(Box::new(CompiledExpr {
                            token: Opcode::IntConst as u8,
                            mem_offset: 1,
                            args: vec![CompiledArg::U32(5)],
                        })),
                    ],
                }))],
            },
        ],
        offset_to_stmt: [(0, 0), (1, 1), (2, 2)].into_iter().collect(),
    };
    let res = vm.exec_function(&mut host, actor, &oob_ref_fn, &mut []).unwrap();
    assert_eq!(res.return_value, Value::Int(0), "OOB ArrayGetByRef should return typed zero default");
    assert_eq!(
        host.get_property(actor, "Nums").unwrap(),
        Value::Array(vec![Value::Int(10), Value::Int(20)]),
        "OOB Let(ArrayGetByRef) must not auto-resize array"
    );

    // 5. SwitchValue cooked layout `[U16(num_cases), U32(end), Expr(index), ...]`.
    let make_switch = |idx_val: u32| CompiledFunction {
        name: "SwitchCooked".into(),
        owner_class: "BaseActor".into(),
        function_flags: 0,
        params: vec![],
        locals: vec![],
        memory_size: 1,
        stmts: vec![CompiledExpr {
            token: Opcode::Return as u8,
            mem_offset: 0,
            args: vec![CompiledArg::Expr(Box::new(CompiledExpr {
                token: Opcode::SwitchValue as u8,
                mem_offset: 0,
                args: vec![
                    CompiledArg::U16(2),
                    CompiledArg::U32(0),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::IntConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::U32(idx_val)],
                    })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::IntConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::U32(1)],
                    })),
                    CompiledArg::U32(0),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::StringConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::Str("one".into())],
                    })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::IntConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::U32(2)],
                    })),
                    CompiledArg::U32(0),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::StringConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::Str("two".into())],
                    })),
                    CompiledArg::Expr(Box::new(CompiledExpr {
                        token: Opcode::StringConst as u8,
                        mem_offset: 0,
                        args: vec![CompiledArg::Str("default".into())],
                    })),
                ],
            }))],
        }],
        offset_to_stmt: [(0, 0), (1, 1)].into_iter().collect(),
    };
    assert_eq!(vm.exec_function(&mut host, actor, &make_switch(2), &mut []).unwrap().return_value, Value::Str("two".into()));
    assert_eq!(vm.exec_function(&mut host, actor, &make_switch(9), &mut []).unwrap().return_value, Value::Str("default".into()));
}

#[test]
fn decompile_parity_multicast_delegate_isolates_args_and_preserves_input_lvalues() {
    let mut host = MemoryHost::new();
    let emitter = host.spawn_object("Emitter", "Actor");
    let l1 = host.spawn_object("Listener1", "Actor");
    let l2 = host.spawn_object("Listener2", "Actor");

    // Listener 1 is a native thunk that mutates its local copy of arg 0 (`in_val`) only internally;
    // Wait: test both a Blueprint listener mutating its by-value param (should not corrupt listener 2)
    // and a native listener that reads arg 0 without modifying it (should not overwrite emitter's lvalue).
    let l1_fn = roundtrip_and_compile(
        "OnEventA",
        "Actor",
        vec![param("Val", "IntProperty", CPF_PARM)],
        vec![],
        vec![
            e(
                Opcode::Let,
                vec![
                    Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(2)])),
                    Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)])),
                ],
            ),
            e(
                Opcode::Let,
                vec![
                    Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)])),
                    Arg::Expr(e(Opcode::IntConst, vec![Arg::U32(999)])),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
        ],
        &[(1, SymbolRef::named("Val")), (2, SymbolRef::named("Seen"))],
        &[],
    );
    let l2_fn = roundtrip_and_compile(
        "OnEventB",
        "Actor",
        vec![param("Val", "IntProperty", CPF_PARM)],
        vec![],
        vec![
            e(
                Opcode::Let,
                vec![
                    Arg::Expr(e(Opcode::InstanceVariable, vec![Arg::Obj(2)])),
                    Arg::Expr(e(Opcode::LocalVariable, vec![Arg::Obj(1)])),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
        ],
        &[(1, SymbolRef::named("Val")), (2, SymbolRef::named("Seen"))],
        &[],
    );
    host.add_blueprint_function("Actor", l1_fn);
    host.add_blueprint_function("Actor", l2_fn);

    host.set_property(emitter, "Payload", Value::Int(42)).unwrap();
    host.set_property(
        emitter,
        "OnPing",
        Value::MulticastDelegate(vec![
            DelegateRef { object: Some(l1), function: "None".into() }, // unbound -> skipped
            DelegateRef { object: Some(l1), function: "OnEventA".into() },
            DelegateRef { object: Some(l2), function: "OnEventB".into() },
        ]),
    )
    .unwrap();

    let fire_fn = roundtrip_and_compile(
        "Fire",
        "Actor",
        vec![],
        vec![],
        vec![
            e(
                Opcode::CallMulticastDelegate,
                vec![
                    Arg::Obj(1),
                    Arg::Exprs(vec![
                        e(Opcode::InstanceVariable, vec![Arg::Obj(2)]),
                        e(Opcode::InstanceVariable, vec![Arg::Obj(3)]),
                        e(Opcode::EndFunctionParms, vec![]),
                    ]),
                ],
            ),
            e(Opcode::Return, vec![Arg::Expr(e(Opcode::Nothing, vec![]))]),
        ],
        &[
            (1, SymbolRef::named("OnPing__DelegateSignature")),
            (2, SymbolRef::named("OnPing")),
            (3, SymbolRef::named("Payload")),
        ],
        &[],
    );

    let vm = Vm::new();
    vm.exec_function(&mut host, emitter, &fire_fn, &mut []).unwrap();
    assert_eq!(host.get_property(l1, "Seen").unwrap(), Value::Int(42));
    assert_eq!(host.get_property(l2, "Seen").unwrap(), Value::Int(42));
    assert_eq!(host.get_property(emitter, "Payload").unwrap(), Value::Int(42));
}

#[test]
fn decompile_parity_kismet_array_oob_insert_resize_and_size_to_fit() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("ArrTester", "Actor");
    let vm = Vm::new();

    // Array_Get OOB zero-initializes out Item with its element type (`GenericArray_Get @ 0x1425ab460`).
    let mut get_args = vec![Value::Array(vec![Value::Float(1.5)]), Value::Int(9), Value::Float(99.0)];
    let rv = vm.call_by_name(&mut host, obj, "Array_Get", &mut get_args).unwrap().return_value;
    assert_eq!(rv, Value::Float(0.0));
    assert_eq!(get_args[2], Value::Float(0.0));

    // Array_Insert OOB is a strict no-op (`GenericArray_Insert @ 0x1425aafd0`).
    let mut ins_neg = vec![Value::Array(vec![Value::Int(1), Value::Int(2)]), Value::Int(99), Value::Int(-1)];
    vm.call_by_name(&mut host, obj, "Array_Insert", &mut ins_neg).unwrap();
    assert_eq!(ins_neg[0], Value::Array(vec![Value::Int(1), Value::Int(2)]));

    let mut ins_hi = vec![Value::Array(vec![Value::Int(1), Value::Int(2)]), Value::Int(99), Value::Int(5)];
    vm.call_by_name(&mut host, obj, "Array_Insert", &mut ins_hi).unwrap();
    assert_eq!(ins_hi[0], Value::Array(vec![Value::Int(1), Value::Int(2)]));

    let mut ins_end = vec![Value::Array(vec![Value::Int(1), Value::Int(2)]), Value::Int(3), Value::Int(2)];
    vm.call_by_name(&mut host, obj, "Array_Insert", &mut ins_end).unwrap();
    assert_eq!(ins_end[0], Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]));

    // Array_Resize with negative size is a no-op; growing zero-initializes (`GenericArray_Resize @ 0x1425ab330`).
    let mut rsz_neg = vec![Value::Array(vec![Value::Int(7)]), Value::Int(-3)];
    vm.call_by_name(&mut host, obj, "Array_Resize", &mut rsz_neg).unwrap();
    assert_eq!(rsz_neg[0], Value::Array(vec![Value::Int(7)]));

    let mut rsz_grow = vec![Value::Array(vec![Value::Int(7)]), Value::Int(3)];
    vm.call_by_name(&mut host, obj, "Array_Resize", &mut rsz_grow).unwrap();
    assert_eq!(rsz_grow[0], Value::Array(vec![Value::Int(7), Value::Int(0), Value::Int(0)]));

    // Array_Set with bSizeToFit pads with typed zero-defaults (`GenericArray_Set @ 0x1425ab520`).
    let mut set_grow = vec![Value::Array(vec![]), Value::Int(2), Value::Float(5.5), Value::Bool(true)];
    vm.call_by_name(&mut host, obj, "Array_Set", &mut set_grow).unwrap();
    assert_eq!(set_grow[0], Value::Array(vec![Value::Float(0.0), Value::Float(0.0), Value::Float(5.5)]));
}

#[test]
fn decompile_parity_kismet_math_rotator_range_and_round() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("MathParity", "Actor");
    let vm = Vm::new();

    // MakeRot / BreakRot (`execMakeRot @ 0x1429bd470`, `execBreakRot @ 0x1429cb0e0`): `(Pitch, Yaw, Roll)`.
    let rot = vm
        .call_by_name(&mut host, obj, "MakeRot", &mut [Value::Float(10.0), Value::Float(20.0), Value::Float(30.0)])
        .unwrap()
        .return_value;
    let mut break_args = vec![rot, Value::Float(0.0), Value::Float(0.0), Value::Float(0.0)];
    vm.call_by_name(&mut host, obj, "BreakRot", &mut break_args).unwrap();
    assert_eq!((&break_args[1], &break_args[2], &break_args[3]), (&Value::Float(10.0), &Value::Float(20.0), &Value::Float(30.0)));

    // NormalizeToRange (`execNormalizeToRange @ 0x1429b9a20`): equal bounds -> lo; reversed bounds swap.
    assert_eq!(
        vm.call_by_name(&mut host, obj, "NormalizeToRange", &mut [Value::Float(5.0), Value::Float(3.0), Value::Float(3.0)])
            .unwrap()
            .return_value,
        Value::Float(3.0)
    );
    assert_eq!(
        vm.call_by_name(&mut host, obj, "NormalizeToRange", &mut [Value::Float(15.0), Value::Float(20.0), Value::Float(10.0)])
            .unwrap()
            .return_value,
        Value::Float(0.5)
    );

    // MapRange (`execMapRange @ 0x1429bd000`).
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "MapRange",
            &mut [Value::Float(5.0), Value::Float(0.0), Value::Float(10.0), Value::Float(100.0), Value::Float(200.0)]
        )
        .unwrap()
        .return_value,
        Value::Float(150.0)
    );
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "MapRange",
            &mut [Value::Float(5.0), Value::Float(4.0), Value::Float(4.0), Value::Float(100.0), Value::Float(200.0)]
        )
        .unwrap()
        .return_value,
        Value::Float(100.0)
    );

    // Round (`execRound @ 0x1429b4dd0` / `FMath::RoundToInt`): half toward +infinity.
    assert_eq!(vm.call_by_name(&mut host, obj, "Round", &mut [Value::Float(-0.5)]).unwrap().return_value, Value::Int(0));
    assert_eq!(vm.call_by_name(&mut host, obj, "Round", &mut [Value::Float(0.5)]).unwrap().return_value, Value::Int(1));
    assert_eq!(vm.call_by_name(&mut host, obj, "Round", &mut [Value::Float(-1.5)]).unwrap().return_value, Value::Int(-1));
    assert_eq!(vm.call_by_name(&mut host, obj, "Round", &mut [Value::Float(-0.6)]).unwrap().return_value, Value::Int(-1));
}

#[test]
fn decompile_parity_kismet_string_empty_bounds_utf8_split_replace_and_c_parse() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("StrParity", "Actor");
    let vm = Vm::new();

    // StartsWith / EndsWith empty needle -> false (`execStartsWith @ 0x1429d0e10`, `FString::EndsWith @ 0x141eabc20`).
    assert_eq!(
        vm.call_by_name(&mut host, obj, "StartsWith", &mut [Value::Str("OpenARK".into()), Value::Str(String::new())])
            .unwrap()
            .return_value,
        Value::Bool(false)
    );
    assert_eq!(
        vm.call_by_name(&mut host, obj, "EndsWith", &mut [Value::Str("OpenARK".into()), Value::Str(String::new())])
            .unwrap()
            .return_value,
        Value::Bool(false)
    );

    // FindSubstring (`execFindSubstring @ 0x1429d38b0`, `FString::Find @ 0x141eab4b0`): UTF-8 char indices + FromEnd StartPosition.
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "FindSubstring",
            &mut [Value::Str("αβγ_αβγ".into()), Value::Str("αβ".into()), Value::Bool(true), Value::Bool(false), Value::Int(2)]
        )
        .unwrap()
        .return_value,
        Value::Int(4)
    );
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "FindSubstring",
            &mut [Value::Str("ab_ab_ab".into()), Value::Str("ab".into()), Value::Bool(true), Value::Bool(true), Value::Int(5)]
        )
        .unwrap()
        .return_value,
        Value::Int(3)
    );
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "FindSubstring",
            &mut [Value::Str("ab_ab_ab".into()), Value::Str("ab".into()), Value::Bool(true), Value::Bool(true), Value::Int(3)]
        )
        .unwrap()
        .return_value,
        Value::Int(0)
    );

    // Split (`execSplit @ 0x1429d10b0`): IgnoreCase (1) + FromEnd (1).
    let mut split_args = vec![
        Value::Str("one::TWO::three".into()),
        Value::Str("two".into()),
        Value::Str(String::new()),
        Value::Str(String::new()),
        Value::Byte(1),
        Value::Byte(1),
    ];
    assert_eq!(vm.call_by_name(&mut host, obj, "Split", &mut split_args).unwrap().return_value, Value::Bool(true));
    assert_eq!(split_args[2], Value::Str("one::".into()));
    assert_eq!(split_args[3], Value::Str("::three".into()));

    // Replace & ReplaceInline (`execReplace @ 0x1429d1e10`, `execReplaceInline @ 0x1429d1b30`): IgnoreCase (1).
    assert_eq!(
        vm.call_by_name(
            &mut host,
            obj,
            "Replace",
            &mut [Value::Str("Ark ark ARK".into()), Value::Str("ark".into()), Value::Str("Dino".into()), Value::Byte(1)]
        )
        .unwrap()
        .return_value,
        Value::Str("Dino Dino Dino".into())
    );
    let mut ri_args = vec![Value::Str("Foo fOO".into()), Value::Str("foo".into()), Value::Str("Bar".into()), Value::Byte(1)];
    assert_eq!(vm.call_by_name(&mut host, obj, "ReplaceInline", &mut ri_args).unwrap().return_value, Value::Int(2));
    assert_eq!(ri_args[0], Value::Str("Bar Bar".into()));

    // Conv_StringToInt (`_wtoi @ 0x1429d48c0`) & Conv_StringToFloat (`_wtof @ 0x1429d49d0`): C prefix parsing.
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToInt", &mut [Value::Str("42abc".into())]).unwrap().return_value, Value::Int(42));
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToInt", &mut [Value::Str("  -17.9".into())]).unwrap().return_value, Value::Int(-17));
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToInt", &mut [Value::Str("nope".into())]).unwrap().return_value, Value::Int(0));
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToFloat", &mut [Value::Str("3.5xyz".into())]).unwrap().return_value, Value::Float(3.5));
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToFloat", &mut [Value::Str("  -1.25e2 tail".into())]).unwrap().return_value, Value::Float(-125.0));
    assert_eq!(vm.call_by_name(&mut host, obj, "Conv_StringToFloat", &mut [Value::Str("1e".into())]).unwrap().return_value, Value::Float(1.0));
}

#[test]
fn local_defaults_survive_case_aliases_return_fallback_and_parameter_shadowing() {
    let mut host = MemoryHost::new();
    let obj = host.spawn_object("Counter", "Actor");
    let vm = Vm::new();
    for op in [Opcode::LocalVariable, Opcode::LocalOutVariable, Opcode::Nothing] {
        let expr = if op == Opcode::Nothing { e(op, vec![]) } else { e(op, vec![Arg::Obj(1)]) };
        let mut f = roundtrip_and_compile(
            "Test", "Actor", vec![param("result", "IntProperty", CPF_PARM | CPF_RETURN_PARM)],
            vec![param("Result", "IntProperty", 0), param("RESULT", "BoolProperty", 0)],
            vec![e(Opcode::Return, vec![Arg::Expr(expr)])], &[(1, SymbolRef::named("rEsUlT"))], &[],
        );
        assert_eq!(vm.exec_function(&mut host, obj, &f, &mut []).unwrap().return_value, Value::Int(0));
        f.params.push(param("RESult", "IntProperty", CPF_PARM));
        assert_eq!(vm.exec_function(&mut host, obj, &f, &mut [Value::Int(7)]).unwrap().return_value, Value::Int(7));
    }
}
