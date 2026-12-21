//! End-to-end oracle proofs & latency assertions for `ark-native-diag` (Stage 88.11):
//! - `thunk-census` on cooked UE 4.5 `.uasset` bytecode fixtures + `rustc -D warnings` check of
//!   generated `ark-bpvm` thunk-registry stubs
//! - `net-diff` catching 1-bit, bunch-flag, and `FRepLayout` divergences across 1,500 packets in <10 ms
//! - `move-diff` catching single-tick drift with preceding input & RMSE across 10,000 ticks in <10 ms
//! - `boot-summary` aggregating canonical `ark-server-diag.jsonl` events, `ark-save` diff integration,
//!   and pass/fail CLI exit codes.

use ark_native_diag::boot_diag::{
    self, BootStartEvent, BootSummaryOptions, DiagEvent, DiagPayload, PhaseEvent, PhaseStatus,
    RssSampleEvent, SaveDiffEvent, Severity, TickSummaryEvent, UnhandledEvent, UnhandledKind,
    VerdictEvent, VerdictStatus,
};
use ark_native_diag::json;
use ark_native_diag::move_diff::{
    self, MoveField, MoveSample, MoveTolerances, MoveTrace, Rotator, Vec3, input_bits,
};
use ark_native_diag::net_diff::{
    self, BunchFlags, Direction, NetDiffOptions, NetDivergenceKind, PacketRecord, PacketTrace,
    RepPropertyDelta,
};
use ark_native_diag::thunk_census::{self, CensusBuilder};
use ark_package::fields::{Class, Field, PropertyExtra, StructPart, write_field};
use ark_package::script::{Arg, Expr, Script};
use ark_package::summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary};
use ark_package::{Export, Import, Package, Region};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use ue_archive::{ArkStr, NameRef, Writer};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("ark-native-diag-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Computes the exact UE 4.5 in-memory bytecode size of an `Expr` tree matching `ark-package::script`.
fn expr_mem_size(e: &Expr) -> usize {
    let mut mem = 1usize;
    for a in &e.args {
        mem += match a {
            Arg::U8(_) => 1,
            Arg::U16(_) => 2,
            Arg::U32(_) => 4,
            Arg::U64(_) => 8,
            Arg::Obj(_) => 8,
            Arg::Name(_) => 12,
            Arg::CStr(b) => b.len(),
            Arg::WStr(w) => w.len() * 2,
            Arg::Words(v) => v.len() * 4,
            Arg::Expr(sub) => expr_mem_size(sub),
            Arg::Exprs(list) => list.iter().map(expr_mem_size).sum(),
        };
    }
    mem
}

fn make_script(exprs: Vec<Expr>) -> Script {
    let memory_size: usize = exprs.iter().map(expr_mem_size).sum();
    Script { memory_size: memory_size as i32, exprs }
}

/// Builds a valid cooked UE 4.5 / ASE licensee-10 `.uasset` package containing Blueprint functions
/// whose bytecode exercises math/final/virtual/context/delegate `/Script/*` calls plus local BP calls.
fn build_cooked_bp_uasset(pkg_name: &str, include_extra_math: bool) -> Vec<u8> {
    let name_list = [
        "None",                      // 0
        "/Script/CoreUObject",       // 1
        "Package",                   // 2
        "Class",                     // 3
        "Function",                  // 4
        "ObjectProperty",            // 5
        "BlueprintGeneratedClass",   // 6
        "/Script/Engine",            // 7
        "KismetMathLibrary",         // 8
        "Add_FloatFloat",            // 9
        "Actor",                     // 10
        "K2_GetActorLocation",       // 11
        "/Script/ShooterGame",       // 12
        "PrimalCharacter",           // 13
        "ModifyHealth",              // 14
        "BP_GetCustomLabel",         // 15
        "OnDinoAttacked",            // 16
        "ReceiveTick",               // 17
        "TargetProp",                // 18
        "LocalHelper",               // 19
        "DynamicUnboundCall",        // 20
        "MulticastDelegateProperty", // 21
        pkg_name,                    // 22
    ];
    let names: Vec<ArkStr> = name_list.iter().map(|s| ArkStr::new(s)).collect();
    let n = |idx: i32| NameRef { index: idx, instance: 0 };

    // Imports (1-based negative indices):
    // -1:  Package /Script/CoreUObject
    // -2:  Class   Function (outer -1)
    // -3:  Class   BlueprintGeneratedClass (outer -7) -> wait: outer -1 or -7 (/Script/Engine)
    // -4:  Class   ObjectProperty (outer -1)
    // -5:  Package /Script/Engine
    // -6:  Class   KismetMathLibrary (outer -5)
    // -7:  Function Add_FloatFloat (outer -6)
    // -8:  Class   Actor (outer -5)
    // -9:  Function K2_GetActorLocation (outer -8)
    // -10: Package /Script/ShooterGame
    // -11: Class   PrimalCharacter (outer -10)
    // -12: Function ModifyHealth (outer -11)
    // -13: MulticastDelegateProperty OnDinoAttacked (outer -11)
    let imports = vec![
        Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(1) },   // -1 /Script/CoreUObject
        Import { class_package: n(1), class_name: n(3), outer: -1, object_name: n(4) },  // -2 Function
        Import { class_package: n(1), class_name: n(3), outer: -5, object_name: n(6) },  // -3 BlueprintGeneratedClass
        Import { class_package: n(1), class_name: n(3), outer: -1, object_name: n(5) },  // -4 ObjectProperty
        Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(7) },   // -5 /Script/Engine
        Import { class_package: n(1), class_name: n(3), outer: -5, object_name: n(8) },  // -6 KismetMathLibrary
        Import { class_package: n(1), class_name: n(4), outer: -6, object_name: n(9) },  // -7 Add_FloatFloat
        Import { class_package: n(1), class_name: n(3), outer: -5, object_name: n(10) }, // -8 Actor
        Import { class_package: n(1), class_name: n(4), outer: -8, object_name: n(11) }, // -9 K2_GetActorLocation
        Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(12) },  // -10 /Script/ShooterGame
        Import { class_package: n(1), class_name: n(3), outer: -10, object_name: n(13) }, // -11 PrimalCharacter
        Import { class_package: n(1), class_name: n(4), outer: -11, object_name: n(14) }, // -12 ModifyHealth
        Import { class_package: n(1), class_name: n(21), outer: -11, object_name: n(16) }, // -13 OnDinoAttacked
    ];

    let end_parms = || Expr { token: 0x16, args: vec![] };
    let float_const = |v: f32| Expr { token: 0x1e, args: vec![Arg::U32(v.to_bits())] };
    let math_add = || Expr {
        token: 0x1c, // EX_FinalFunction
        args: vec![
            Arg::Obj(-7), // /Script/Engine.KismetMathLibrary:Add_FloatFloat
            Arg::Exprs(vec![float_const(1.5), float_const(2.5), end_parms()]),
        ],
    };

    // Export 1: BlueprintGeneratedClass (super = -11 PrimalCharacter)
    // Export 2: ObjectProperty TargetProp (type = -8 Actor)
    // Export 3: Function LocalHelper (empty BP helper — non-native target!)
    // Export 4: Function ReceiveTick (bytecode calling native + local + virtual + context + delegate)
    let mut fn_exprs = vec![
        // 1) Math call: /Script/Engine.KismetMathLibrary:Add_FloatFloat (arity 2)
        math_add(),
        // 2) Second math call nested inside context call -> 2 calls in base package (+1 if include_extra_math)
        math_add(),
        // 3) Context call on TargetProp (Actor): EX_Context -> EX_FinalFunction K2_GetActorLocation (arity 0)
        Expr {
            token: 0x19, // EX_Context
            args: vec![
                Arg::Expr(Expr { token: 0x01, args: vec![Arg::Obj(2)] }), // EX_InstanceVariable TargetProp
                Arg::U32(12),
                Arg::Obj(0),
                Arg::U8(0),
                Arg::Expr(Expr {
                    token: 0x1c,
                    args: vec![Arg::Obj(-9), Arg::Exprs(vec![end_parms()])],
                }),
            ],
        },
        // 4) Context_FailSilent on EX_Self (PrimalCharacter) -> EX_VirtualFunction ModifyHealth (arity 1)
        Expr {
            token: 0x1a, // EX_Context_FailSilent
            args: vec![
                Arg::Expr(Expr { token: 0x17, args: vec![] }), // EX_Self
                Arg::U32(16),
                Arg::Obj(0),
                Arg::U8(0),
                Arg::Expr(Expr {
                    token: 0x1b, // EX_VirtualFunction
                    args: vec![Arg::Name(n(14)), Arg::Exprs(vec![float_const(-25.0), end_parms()])],
                }),
            ],
        },
        // 5) Multicast delegate call to /Script/ShooterGame.PrimalCharacter:OnDinoAttacked (arity 0)
        Expr {
            token: 0x63,
            args: vec![Arg::Obj(-13), Arg::Exprs(vec![end_parms()])],
        },
        // 6) Non-native BP-to-BP final call (export 3 LocalHelper) -> must NOT appear in /Script/* census!
        Expr {
            token: 0x1c,
            args: vec![Arg::Obj(3), Arg::Exprs(vec![end_parms()])],
        },
        // 7) Unresolved virtual call (not imported, no known receiver context) -> tracked in unresolved_virtuals
        Expr {
            token: 0x1b,
            args: vec![Arg::Name(n(20)), Arg::Exprs(vec![end_parms()])],
        },
        Expr { token: 0x53, args: vec![] }, // EX_EndOfScript
    ];
    if include_extra_math {
        fn_exprs.insert(0, math_add());
    }

    let make_uobject_body = |field: &Field| -> Vec<u8> {
        let mut w = Writer::default();
        w.name(n(0)); // empty tagged properties ("None")
        w.u32(0);     // no lazy object GUID
        write_field(&mut w, field);
        w.into_vec()
    };

    let body_class = make_uobject_body(&Field::Class(Box::new(Class {
        st: StructPart { next: 0, super_struct: -11, children: 2, script: Script::default() },
        func_map: vec![(n(17), 4)],
        flags: 0,
        within: 0,
        config_name: n(0),
        generated_by: 0,
        interfaces: vec![],
        unused: 0,
        unused_name: n(0),
        cooked: 1,
        default_object: 0,
    })));
    let body_prop = make_uobject_body(&Field::Property {
        next: 3,
        array_dim: 1,
        flags: 0,
        rep_notify: n(0),
        extra: PropertyExtra::Object(-8), // Actor
    });
    let body_helper = make_uobject_body(&Field::Function {
        st: StructPart { next: 4, super_struct: 0, children: 0, script: Script::default() },
        flags: 0,
        rep_offset: None,
    });
    let body_tick = make_uobject_body(&Field::Function {
        st: StructPart { next: 0, super_struct: 0, children: 0, script: make_script(fn_exprs) },
        flags: 0,
        rep_offset: None,
    });

    let bodies = [body_class, body_prop, body_helper, body_tick];
    let mut exports = vec![
        Export {
            class: -3,
            super_index: -11,
            outer: 0,
            object_name: n(22),
            object_flags: 0,
            serial_size: bodies[0].len() as i64,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
        Export {
            class: -4,
            super_index: 0,
            outer: 1,
            object_name: n(18),
            object_flags: 0,
            serial_size: bodies[1].len() as i64,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
        Export {
            class: -2,
            super_index: 0,
            outer: 1,
            object_name: n(19),
            object_flags: 0,
            serial_size: bodies[2].len() as i64,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
        Export {
            class: -2,
            super_index: 0,
            outer: 1,
            object_name: n(17),
            object_flags: 0,
            serial_size: bodies[3].len() as i64,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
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
        guid: [9; 16],
        generations: vec![(exports.len() as i32, names.len() as i32)],
        engine_version: EngineVersion { major: 0, minor: 0, patch: 0, changelist: 0, branch: ArkStr::Empty },
        compression_flags: 0,
        compressed_chunks: vec![],
        package_source: 0x4242,
        package_id: Some(0x1337),
        additional_packages_to_cook: vec![],
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(0),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(vec![]),
    };

    let regions = [
        Region::Summary,
        Region::Names,
        Region::Imports,
        Region::Exports,
        Region::Depends,
        Region::StringAssetRefs,
        Region::AssetRegistry,
    ];
    let mut pkg = Package {
        summary: summary.clone(),
        names,
        imports,
        exports: exports.clone(),
        depends: vec![vec![]; exports.len()],
        string_asset_refs: vec![],
        asset_registry: vec![],
        world_tile: None,
        regions: regions.iter().map(|r| (0, 0, r.clone())).collect(),
    };

    let mut at = 0usize;
    let mut starts = Vec::new();
    for i in 0..regions.len() {
        starts.push(at);
        let one = Package { regions: vec![(0, 0, pkg.regions[i].2.clone())], ..pkg.clone() };
        at += one.write_header().len();
    }
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.depends_offset = starts[4] as i32;
    summary.string_asset_refs = Some((0, starts[5] as i32));
    summary.asset_registry_data_offset = Some(starts[6] as i32);
    summary.total_header_size = at as i32;

    let mut data_at = at as i64;
    for (exp, body) in exports.iter_mut().zip(&bodies) {
        exp.serial_offset = data_at;
        data_at += body.len() as i64;
    }
    summary.bulk_data_start_offset = Some(data_at);
    pkg.summary = summary;
    pkg.exports = exports;

    let mut out = pkg.write_header();
    for body in &bodies {
        out.extend_from_slice(body);
    }
    out.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());
    out
}


/// The diff speed budget: 10 ms where the cores are this run's own. The door's after-land lane
/// (door.json sets OPENARK_SHARED_CORES) shares three low-weight cores with every landing's suite,
/// and a 10,000-tick move-diff took 18 ms there from preemption alone (issue #110).
fn diff_budget_ms() -> f64 {
    if std::env::var_os("OPENARK_SHARED_CORES").is_some() { 50.0 } else { 10.0 }
}
#[test]
fn thunk_census_ranks_native_calls_emits_reports_and_compiles_generated_stubs() {
    let dir = temp_dir("thunk-census");
    let pkg_a = build_cooked_bp_uasset("Rex_Character_BP_C", true);
    let pkg_b = build_cooked_bp_uasset("Raptor_Character_BP_C", false);
    assert!(Package::read(&pkg_a).expect("valid pkg_a").check(&pkg_a).ok());
    assert!(Package::read(&pkg_b).expect("valid pkg_b").check(&pkg_b).ok());

    let path_a = dir.join("Rex_Character_BP.uasset");
    let path_b = dir.join("Raptor_Character_BP.uasset");
    std::fs::write(&path_a, &pkg_a).unwrap();
    std::fs::write(&path_b, &pkg_b).unwrap();

    let started = Instant::now();
    let mut builder = CensusBuilder::new();
    builder.scan_path(&dir).expect("scan cooked uasset fixtures");
    let report = builder.finish(started);

    assert_eq!(report.packages_scanned, 2);
    assert_eq!(report.packages_parsed, 2);
    assert_eq!(report.packages_failed, 0);
    assert_eq!(report.scripts_decoded, 2);
    // 5 Add_FloatFloat (3 in A + 2 in B) + 2 K2_GetActorLocation + 2 ModifyHealth + 2 OnDinoAttacked = 11 native calls
    assert_eq!(report.total_native_calls, 11);
    assert_eq!(report.thunks.len(), 4);
    assert_eq!(report.unresolved_virtual_calls, 2);
    assert_eq!(report.unresolved_virtuals[0].function_name, "DynamicUnboundCall");

    // #1 ranked must be KismetMathLibrary:Add_FloatFloat (5 calls across 2 packages, math opcode breakdown)
    let top = &report.thunks[0];
    assert_eq!(top.full_path, "/Script/Engine.KismetMathLibrary:Add_FloatFloat");
    assert_eq!(top.call_sites, 5);
    assert_eq!(top.package_count, 2);
    assert_eq!(top.breakdown.math, 5);
    assert_eq!((top.min_arity, top.max_arity), (2, 2));

    // Verify context + final, context + virtual, and delegate breakdowns
    let loc = report
        .thunks
        .iter()
        .find(|t| t.function_name == "K2_GetActorLocation")
        .expect("K2_GetActorLocation found");
    assert_eq!((loc.breakdown.final_call, loc.breakdown.context), (2, 2));

    let health = report
        .thunks
        .iter()
        .find(|t| t.function_name == "ModifyHealth")
        .expect("ModifyHealth found");
    assert_eq!(health.full_path, "/Script/ShooterGame.PrimalCharacter:ModifyHealth");
    assert_eq!((health.breakdown.virtual_call, health.breakdown.context), (2, 2));
    assert_eq!((health.min_arity, health.max_arity), (1, 1));

    let deleg = report
        .thunks
        .iter()
        .find(|t| t.function_name == "OnDinoAttacked")
        .expect("OnDinoAttacked found");
    assert_eq!(deleg.breakdown.delegate, 2);

    // Non-native BP helper must NOT be reported in /Script/* thunks
    assert!(!report.thunks.iter().any(|t| t.function_name == "LocalHelper"));

    // Verify JSON output parses cleanly
    let parsed = json::parse(&report.to_json()).expect("valid census JSON");
    assert_eq!(parsed.get_u64("total_native_calls"), Some(11));
    assert_eq!(parsed.get_u64("unique_native_functions"), Some(4));

    // Verify generated Rust thunk-registry stub scaffolding compiles with zero warnings!
    let stubs_rs = dir.join("bpvm_thunk_stubs.rs");
    let stubs_rlib = dir.join("libbpvm_thunk_stubs.rlib");
    std::fs::write(&stubs_rs, report.generate_rust_stubs(0)).unwrap();
    let rustc_out = Command::new("rustc")
        .args([
            "--edition=2024",
            "--crate-type=lib",
            "-D",
            "warnings",
            "--out-dir",
        ])
        .arg(&dir)
        .arg("-o")
        .arg(&stubs_rlib)
        .arg(&stubs_rs)
        .output()
        .expect("invoke rustc to compile generated stubs");
    assert!(
        rustc_out.status.success(),
        "generated Rust thunk stubs failed to compile:\n{}",
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    // Verify CLI binary end-to-end
    let cli_stubs = dir.join("cli_stubs.rs");
    let cli_json = dir.join("cli_census.json");
    let cli_out = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .arg("thunk-census")
        .arg(&dir)
        .arg("--top")
        .arg("10")
        .arg("--json")
        .arg(&cli_json)
        .arg("--stubs")
        .arg(&cli_stubs)
        .output()
        .expect("run arkdiag thunk-census");
    assert!(cli_out.status.success(), "stderr: {}", String::from_utf8_lossy(&cli_out.stderr));
    let stdout = String::from_utf8_lossy(&cli_out.stdout);
    assert!(stdout.contains("/Script/Engine.KismetMathLibrary:Add_FloatFloat"));
    assert!(cli_stubs.exists() && cli_json.exists());

    println!(
        "PROOF thunk-census: {} pkgs, {} native calls ({} unique), rustc -D warnings PASS, elapsed {:.3} ms",
        report.packages_parsed,
        report.total_native_calls,
        report.thunks.len(),
        report.elapsed_ms
    );

    // Optional scan of real cooked `.uasset` directory when provided via env var.
    if let Ok(real_dir) = std::env::var("ARK_TEST_UASSET_DIR") {
        let real_report = thunk_census::run_census(&[PathBuf::from(real_dir)], None).expect("scan real dir");
        assert!(real_report.packages_parsed > 0);
        println!(
            "PROOF thunk-census (real): {} pkgs, {} scripts, {} native calls ({} unique) in {:.2} ms",
            real_report.packages_parsed,
            real_report.scripts_decoded,
            real_report.total_native_calls,
            real_report.thunks.len(),
            real_report.elapsed_ms
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn make_packet_trace(count: usize) -> PacketTrace {
    let mut packets = Vec::with_capacity(count);
    for i in 0..count {
        let mut payload = vec![0u8; 24];
        for (j, byte) in payload.iter_mut().enumerate() {
            *byte = ((i * 31 + j * 17 + 7) & 0xff) as u8;
        }
        // Non-byte-aligned bit length (189 bits = 23 bytes + 5 bits) to prove trailing padding bits are masked
        let payload_bit_len = 189u32;
        let rep_deltas = vec![
            RepPropertyDelta {
                handle: 3,
                property_name: "Actor.ReplicatedMovement".into(),
                bit_offset: 0,
                bit_len: 32,
                value_summary: format!("Loc({},{},0)", i, i * 2),
            },
            RepPropertyDelta {
                handle: 14,
                property_name: "PrimalCharacter.Health".into(),
                bit_offset: 32,
                bit_len: 32,
                value_summary: "f32(100.0)".into(),
            },
            RepPropertyDelta {
                handle: 27,
                property_name: "PrimalDinoCharacter.Stamina".into(),
                bit_offset: 64,
                bit_len: 32,
                value_summary: "f32(420.5)".into(),
            },
        ];
        packets.push(PacketRecord {
            direction: if i % 5 == 0 {
                Direction::ClientToServer
            } else {
                Direction::ServerToClient
            },
            tick: 1000 + (i as u64 / 3),
            sequence: 5000 + i as u32,
            channel: if i == 0 { 0 } else { ((i % 64) + 2) as u16 },
            channel_type: if i == 0 { "Control".into() } else { "Actor".into() },
            bunch_flags: BunchFlags(if i == 0 {
                BunchFlags::CONTROL | BunchFlags::OPEN | BunchFlags::RELIABLE
            } else {
                BunchFlags::RELIABLE
            }),
            payload_bit_len,
            payload,
            rep_deltas,
        });
    }
    PacketTrace { packets }
}

#[test]
fn net_diff_catches_1bit_bunch_flags_and_replayout_divergences_under_10ms() {
    let expected = make_packet_trace(1_500);

    // 1) Binary & JSONL round-trip fidelity + padding-bit masking
    let bin = net_diff::encode_binary(&expected);
    let mut actual_padded = net_diff::decode_binary(&bin).expect("decode binary ARKN");
    assert_eq!(actual_padded, expected);
    // Mutate unused bits 5..7 of last byte (bits 189..191 are outside payload_bit_len=189)
    actual_padded.packets[42].payload[23] ^= 0b1110_0000;
    let identical_rep = net_diff::diff_traces(&expected, &actual_padded, &NetDiffOptions::default());
    assert!(identical_rep.is_identical(), "unused trailing bits must be ignored");
    assert!(
        identical_rep.elapsed_ms < diff_budget_ms(),
        "identical 1,500-packet net-diff took {:.3} ms (>= {} ms)",
        identical_rep.elapsed_ms,
        diff_budget_ms()
    );

    let sample_jsonl = net_diff::encode_jsonl(&PacketTrace { packets: expected.packets[..8].to_vec() });
    assert_eq!(net_diff::decode_jsonl(&sample_jsonl).unwrap().packets, expected.packets[..8]);

    // 2) Single 1-bit flip at bit_offset=37 (byte 4, bit 5) inside PrimalCharacter.Health in packet #1,247
    let mut bit_flipped = expected.clone();
    bit_flipped.packets[1247].payload[4] ^= 1 << 5;
    bit_flipped.packets[1247].rep_deltas[1].value_summary = "f32(99.5)".into();
    let bit_rep = net_diff::diff_traces(&expected, &bit_flipped, &NetDiffOptions::default());
    assert!(!bit_rep.is_identical());
    assert!(
        bit_rep.elapsed_ms < diff_budget_ms(),
        "1-bit net-diff across 1,500 packets took {:.3} ms (>= {} ms)",
        bit_rep.elapsed_ms,
        diff_budget_ms()
    );
    let d = &bit_rep.divergences[0];
    assert_eq!(d.packet_index, 1247);
    assert_eq!(d.sequence, 5000 + 1247);
    match &d.kind {
        NetDivergenceKind::PayloadBit {
            bit_offset,
            byte_offset,
            bit_in_byte,
            property_name,
            property_handle,
            property_rel_bit,
            hex_context_expected,
            hex_context_actual,
            expected_prop_value,
            actual_prop_value,
            ..
        } => {
            assert_eq!(*bit_offset, 37);
            assert_eq!(*byte_offset, 4);
            assert_eq!(*bit_in_byte, 5);
            assert_eq!(property_name.as_deref(), Some("PrimalCharacter.Health"));
            assert_eq!(*property_handle, Some(14));
            assert_eq!(*property_rel_bit, Some(5));
            assert_eq!(expected_prop_value.as_deref(), Some("f32(100.0)"));
            assert_eq!(actual_prop_value.as_deref(), Some("f32(99.5)"));
            assert!(hex_context_expected.contains(">>") && hex_context_actual.contains(">>"));
        }
        other => panic!("expected PayloadBit, got {other:?}"),
    }

    // 3) Bunch flags mismatch
    let mut flag_mut = expected.clone();
    flag_mut.packets[900].bunch_flags = BunchFlags(BunchFlags::RELIABLE | BunchFlags::DORMANT);
    let flag_rep = net_diff::diff_traces(&expected, &flag_mut, &NetDiffOptions::default());
    assert!(flag_rep.elapsed_ms < diff_budget_ms());
    assert!(matches!(
        &flag_rep.divergences[0].kind,
        NetDivergenceKind::BunchFlags { delta, .. } if delta == "+DORMANT"
    ));

    // 4) Decoded FRepLayout property mismatch (even with identical raw payload bits)
    let mut rep_mut = expected.clone();
    rep_mut.packets[1100].rep_deltas[2].value_summary = "f32(419.0)".into();
    let rep_rep = net_diff::diff_traces(&expected, &rep_mut, &NetDiffOptions::default());
    assert!(rep_rep.elapsed_ms < diff_budget_ms());
    assert!(matches!(
        &rep_rep.divergences[0].kind,
        NetDivergenceKind::RepProperty { property_name, .. } if property_name == "PrimalDinoCharacter.Stamina"
    ));

    // 5) CLI binary proof (binary files on disk)
    let dir = temp_dir("net-diff");
    let exp_path = dir.join("expected.arknet");
    let act_path = dir.join("actual.arknet");
    std::fs::write(&exp_path, net_diff::encode_binary(&expected)).unwrap();
    std::fs::write(&act_path, net_diff::encode_binary(&bit_flipped)).unwrap();

    let out_pass = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["net-diff"])
        .arg(&exp_path)
        .arg(&exp_path)
        .output()
        .expect("run arkdiag net-diff pass");
    assert_eq!(out_pass.status.code(), Some(0));

    let out_fail = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["net-diff"])
        .arg(&exp_path)
        .arg(&act_path)
        .arg("--json")
        .output()
        .expect("run arkdiag net-diff fail");
    assert_eq!(out_fail.status.code(), Some(1));
    let parsed = json::parse(&String::from_utf8_lossy(&out_fail.stdout)).expect("valid net-diff JSON");
    assert_eq!(parsed.get_bool("pass"), Some(false));

    println!(
        "PROOF net-diff (1,500 pkts): identical={:.3} ms, 1-bit={:.3} ms, bunch-flag={:.3} ms, rep-delta={:.3} ms",
        identical_rep.elapsed_ms, bit_rep.elapsed_ms, flag_rep.elapsed_ms, rep_rep.elapsed_ms
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn make_move_trace(ticks: usize) -> MoveTrace {
    let dt = 1.0f32 / 30.0;
    let mut samples = Vec::with_capacity(ticks);
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    for t in 0..ticks {
        let bits = match t % 100 {
            0..=69 => input_bits::FWD | input_bits::SPRINT,
            70..=79 => input_bits::FWD | input_bits::SPRINT | input_bits::JUMP,
            80..=89 => input_bits::RIGHT,
            _ => 0,
        };
        x += 6.5;
        y += if bits & input_bits::RIGHT != 0 { 4.0 } else { 0.0 };
        let falling = (70..=79).contains(&(t % 100));
        let z = if falling { 160.0 } else { 120.0 };
        samples.push(MoveSample {
            tick: t as u64,
            dt,
            actor_id: 101,
            actor_name: "PlayerPawnTest_Male_C_0".into(),
            input_bits: bits,
            position: Vec3::new(x, y, z),
            velocity: Vec3::new(195.0, if bits & input_bits::RIGHT != 0 { 120.0 } else { 0.0 }, 0.0),
            rotation: Rotator::new(0.0, (t as f32 * 0.5) % 360.0, 0.0),
            movement_mode: if falling { 3 } else { 1 },
            base_actor: 0,
            ground_normal: Vec3::new(0.0, 0.0, 1.0),
            floor_distance: if falling { 40.0 } else { 2.15 },
        });
    }
    MoveTrace { samples }
}

#[test]
fn move_diff_catches_single_tick_drift_and_computes_rmse_over_10000_ticks_under_10ms() {
    let expected = make_move_trace(10_000);

    // 1) Binary & JSONL round-trip + wrap-around angle check (359.99 vs 0.01 = 0.02 deg < 0.05 tol)
    let bin = move_diff::encode_binary(&expected);
    let mut actual_ok = move_diff::decode_binary(&bin).expect("decode binary ARKM");
    assert_eq!(actual_ok, expected);
    actual_ok.samples[0].rotation.yaw = 359.99;
    let mut exp_wrap = expected.clone();
    exp_wrap.samples[0].rotation.yaw = 0.01;
    let ok_rep = move_diff::diff_moves(&exp_wrap, &actual_ok, &MoveTolerances::default());
    assert!(ok_rep.is_within_tolerance(), "wrap-around yaw within 0.02 deg must pass");
    assert_eq!(ok_rep.stats.ticks_compared, 10_000);
    assert!(
        ok_rep.elapsed_ms < diff_budget_ms(),
        "10,000-tick clean move-diff took {:.3} ms (>= {} ms)",
        ok_rep.elapsed_ms,
        diff_budget_ms()
    );

    let sample_jsonl = move_diff::encode_jsonl(&MoveTrace { samples: expected.samples[..5].to_vec() });
    assert_eq!(move_diff::decode_jsonl(&sample_jsonl).unwrap().samples, expected.samples[..5]);

    // 2) Inject single-tick position drift (+0.375 cm > 0.10 cm tol) at tick 8,772 (preceded by FWD|SPRINT|JUMP at 8,771)
    let mut drifted = expected.clone();
    drifted.samples[8772].position.x += 0.375;
    let drift_rep = move_diff::diff_moves(&expected, &drifted, &MoveTolerances::default());
    assert!(!drift_rep.is_within_tolerance());
    assert!(
        drift_rep.elapsed_ms < diff_budget_ms(),
        "10,000-tick drift move-diff took {:.3} ms (>= {} ms)",
        drift_rep.elapsed_ms,
        diff_budget_ms()
    );
    assert_eq!(drift_rep.divergences.len(), 1);
    let d = &drift_rep.divergences[0];
    assert_eq!(d.tick, 8772);
    assert_eq!(d.actor_id, 101);
    assert_eq!(d.field, MoveField::Position);
    assert!((d.delta - 0.375).abs() < 1e-4, "delta={}", d.delta);
    let prev = d.preceding_input.expect("preceding input captured");
    assert_eq!(prev.tick, 8771);
    assert_eq!(prev.bits, input_bits::FWD | input_bits::SPRINT | input_bits::JUMP);
    assert!((drift_rep.stats.pos_max_drift - 0.375).abs() < 1e-4);
    assert_eq!(drift_rep.stats.pos_max_drift_tick, 8772);
    let expected_rmse = (0.375_f64 * 0.375_f64 / 10_000.0).sqrt();
    assert!((drift_rep.stats.pos_rmse - expected_rmse).abs() < 1e-5);

    // 3) CLI binary proof
    let dir = temp_dir("move-diff");
    let exp_path = dir.join("expected.arkmove");
    let act_path = dir.join("drifted.arkmove");
    std::fs::write(&exp_path, move_diff::encode_binary(&expected)).unwrap();
    std::fs::write(&act_path, move_diff::encode_binary(&drifted)).unwrap();

    let out_pass = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["move-diff"])
        .arg(&exp_path)
        .arg(&exp_path)
        .output()
        .expect("run arkdiag move-diff pass");
    assert_eq!(out_pass.status.code(), Some(0));

    let out_fail = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["move-diff"])
        .arg(&exp_path)
        .arg(&act_path)
        .arg("--json")
        .output()
        .expect("run arkdiag move-diff fail");
    assert_eq!(out_fail.status.code(), Some(1));
    let parsed = json::parse(&String::from_utf8_lossy(&out_fail.stdout)).expect("valid move-diff JSON");
    assert_eq!(parsed.get_bool("pass"), Some(false));

    println!(
        "PROOF move-diff (10,000 ticks): clean={:.3} ms, single-tick-drift={:.3} ms (pos_max_drift={:.4} cm, pos_rmse={:.6} cm)",
        ok_rep.elapsed_ms, drift_rep.elapsed_ms, drift_rep.stats.pos_max_drift, drift_rep.stats.pos_rmse
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn minimal_ark_save_bytes(game_time: f32) -> Vec<u8> {
    let save = ark_save::Save {
        version: ark_save::VERSION,
        header_zero: 0,
        game_time,
        save_count: 1,
        data_files: vec![ArkStr::new("TheIsland")],
        embedded: vec![],
        object_map: vec![],
        objects: vec![],
        hibernation: vec![0, 0, 0, 0],
        names: vec![ArkStr::new("None")],
    };
    ark_save::write(&save)
}

#[test]
fn boot_summary_aggregates_schema_ranks_unhandled_and_returns_pass_fail_exit_codes() {
    let save_a = minimal_ark_save_bytes(1000.0);
    let save_b = minimal_ark_save_bytes(1001.5);
    let sd_ok = SaveDiffEvent::from_save_bytes("TheIsland.ark", &save_a, &save_a).expect("identical save diff");
    assert!(sd_ok.byte_identical && sd_ok.diff_count == 0);
    let sd_bad = SaveDiffEvent::from_save_bytes("TheIsland.ark", &save_a, &save_b).expect("mutated save diff");
    assert!(!sd_bad.byte_identical && sd_bad.diff_count > 0);

    let pass_events = vec![
        DiagEvent {
            ts_ms: 0,
            payload: DiagPayload::BootStart(BootStartEvent {
                map: "TheIsland".into(),
                server_version: "native-0.1.0".into(),
                build_sha: "abc1234".into(),
                tick_hz: 120.0,
                pid: 4242,
            }),
        },
        DiagEvent {
            ts_ms: 120,
            payload: DiagPayload::Phase(PhaseEvent {
                name: "load_packages".into(),
                status: PhaseStatus::Ok,
                duration_ms: 120.4,
                rss_mib: Some(48.2),
                detail: Some("200 packages".into()),
            }),
        },
        DiagEvent {
            ts_ms: 785,
            payload: DiagPayload::Phase(PhaseEvent {
                name: "load_save".into(),
                status: PhaseStatus::Ok,
                duration_ms: 665.0,
                rss_mib: Some(115.3),
                detail: None,
            }),
        },
        DiagEvent {
            ts_ms: 820,
            payload: DiagPayload::Rss(RssSampleEvent {
                phase: "first_tick".into(),
                rss_mib: 118.6,
                vss_mib: Some(412.0),
                heap_mib: Some(67.8),
                objects: Some(58_426),
            }),
        },
        DiagEvent { ts_ms: 900, payload: DiagPayload::SaveDiff(sd_ok) },
        DiagEvent {
            ts_ms: 1200,
            payload: DiagPayload::TickSummary(TickSummaryEvent {
                ticks: 3600,
                target_hz: 120.0,
                mean_ms: 1.36,
                p50_ms: 1.28,
                p95_ms: 1.92,
                p99_ms: 2.41,
                max_ms: 3.10,
                overruns: 0,
                actors: 58_426,
                timers: 10_000,
            }),
        },
        DiagEvent {
            ts_ms: 1201,
            payload: DiagPayload::Verdict(VerdictEvent {
                status: VerdictStatus::Pass,
                exit_code: 0,
                reason: None,
                checks_passed: 5,
                checks_failed: 0,
            }),
        },
    ];

    let mut fail_events = pass_events.clone();
    fail_events.push(DiagEvent {
        ts_ms: 500,
        payload: DiagPayload::Unhandled(UnhandledEvent {
            kind: UnhandledKind::Thunk,
            symbol: "/Script/ShooterGame.PrimalCharacter:ModifyHealth".into(),
            count: 42,
            package: Some("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP".into()),
            context: Some("ReceiveTick".into()),
            severity: Severity::Error,
        }),
    });
    fail_events.push(DiagEvent {
        ts_ms: 510,
        payload: DiagPayload::Unhandled(UnhandledEvent {
            kind: UnhandledKind::Thunk,
            symbol: "/Script/ShooterGame.PrimalCharacter:ModifyHealth".into(),
            count: 8,
            package: None,
            context: None,
            severity: Severity::Error,
        }),
    });
    fail_events.push(DiagEvent {
        ts_ms: 520,
        payload: DiagPayload::Unhandled(UnhandledEvent {
            kind: UnhandledKind::Property,
            symbol: "TrueSkySequenceActor.CloudOpacity".into(),
            count: 15,
            package: Some("/Game/Maps/TheIslandSubMaps/TheIsland".into()),
            context: None,
            severity: Severity::Warn,
        }),
    });
    fail_events.push(DiagEvent {
        ts_ms: 530,
        payload: DiagPayload::Unhandled(UnhandledEvent {
            kind: UnhandledKind::Class,
            symbol: "/Script/TrueSkyPlugin.TrueSkySequenceActor".into(),
            count: 3,
            package: None,
            context: None,
            severity: Severity::Warn,
        }),
    });
    fail_events.push(DiagEvent { ts_ms: 950, payload: DiagPayload::SaveDiff(sd_bad) });
    fail_events.push(DiagEvent {
        ts_ms: 1205,
        payload: DiagPayload::Verdict(VerdictEvent {
            status: VerdictStatus::Fail,
            exit_code: 1,
            reason: Some("unhandled native thunks + save diff".into()),
            checks_passed: 3,
            checks_failed: 2,
        }),
    });

    let dir = temp_dir("boot-diag");
    let pass_path = dir.join("pass.jsonl");
    let fail_path = dir.join("fail.jsonl");
    std::fs::write(&pass_path, boot_diag::encode_jsonl(&pass_events)).unwrap();
    std::fs::write(&fail_path, boot_diag::encode_jsonl(&fail_events)).unwrap();

    // Direct API checks
    let pass_sum = boot_diag::analyze_file(&pass_path, &BootSummaryOptions::default()).unwrap();
    assert_eq!(pass_sum.verdict, VerdictStatus::Pass);
    assert_eq!(pass_sum.exit_code(), 0);
    assert!((pass_sum.rss_peak_mib - 118.6).abs() < 1e-3);

    // RSS limit check fails cleanly
    let rss_fail = boot_diag::analyze_file(
        &pass_path,
        &BootSummaryOptions { top_unhandled: 8, max_rss_mib: Some(100.0), fail_on_warn: false },
    )
    .unwrap();
    assert_eq!(rss_fail.verdict, VerdictStatus::Fail);
    assert_eq!(rss_fail.exit_code(), 1);

    let fail_sum = boot_diag::analyze_file(&fail_path, &BootSummaryOptions::default()).unwrap();
    assert_eq!(fail_sum.verdict, VerdictStatus::Fail);
    assert_eq!(fail_sum.exit_code(), 1);
    assert_eq!(fail_sum.unhandled_ranked[0].symbol, "/Script/ShooterGame.PrimalCharacter:ModifyHealth");
    assert_eq!(fail_sum.unhandled_ranked[0].total_count, 50);
    assert_eq!(fail_sum.unhandled_error_hits, 50);
    assert_eq!(fail_sum.unhandled_warn_hits, 18);

    // CLI binary proof
    let cli_pass = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["boot-summary"])
        .arg(&pass_path)
        .output()
        .expect("run arkdiag boot-summary pass");
    assert_eq!(cli_pass.status.code(), Some(0));
    let pass_screen = String::from_utf8_lossy(&cli_pass.stdout);
    assert!(pass_screen.contains("boot-summary [PASS]"));
    assert!(pass_screen.lines().count() <= 20, "one-screen summary too long:\n{pass_screen}");

    let cli_fail = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["boot-summary"])
        .arg(&fail_path)
        .output()
        .expect("run arkdiag boot-summary fail");
    assert_eq!(cli_fail.status.code(), Some(1));
    let fail_screen = String::from_utf8_lossy(&cli_fail.stdout);
    assert!(fail_screen.contains("boot-summary [FAIL]"));
    assert!(fail_screen.contains("/Script/ShooterGame.PrimalCharacter:ModifyHealth"));
    assert!(fail_screen.contains("50x"));

    let cli_fail_json = Command::new(env!("CARGO_BIN_EXE_arkdiag"))
        .args(["boot-summary"])
        .arg(&fail_path)
        .arg("--json")
        .output()
        .expect("run arkdiag boot-summary --json");
    assert_eq!(cli_fail_json.status.code(), Some(1));
    let parsed = json::parse(&String::from_utf8_lossy(&cli_fail_json.stdout)).expect("valid boot-summary JSON");
    assert_eq!(parsed.get_str("verdict"), Some("fail"));
    assert_eq!(parsed.get_u64("unhandled_error_hits"), Some(50));

    println!(
        "PROOF boot-summary: pass_elapsed={:.3} ms, fail_elapsed={:.3} ms, top_unhandled={} ({}x)",
        pass_sum.elapsed_ms,
        fail_sum.elapsed_ms,
        fail_sum.unhandled_ranked[0].symbol,
        fail_sum.unhandled_ranked[0].total_count
    );

    let _ = std::fs::remove_dir_all(&dir);
}
