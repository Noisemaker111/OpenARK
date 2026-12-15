//! Integration test exercising the compiled `arkhandover` CLI end-to-end:
//! - Multi-process 3-round port-swap + `.ark` v9 + `.arkprofile` + `.arktribe` soak on identical
//!   `(game, query, rcon)` ports with real UDP A2S `OWNINGID` cutover & RCON verification.
//! - Mid-soak injected-fault fail-closed rollback proof (standby aborts, outgoing keeps ports & OWNINGID).
//! - Stage-105 `parity-probe` JSONL generation with stand-in `UnstasisCaster` + `freeze-wild` control.

use ark_handover::atomic_write_bytes;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_save::{ArkStr, NameRef, Object, Property, Save, Tag, VERSION};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn tmp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let d = std::env::temp_dir().join(format!(
        "ark-handover-it-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn build_fixture_save() -> Vec<u8> {
    let names = [
        "None",
        "Dodo_Character_BP_C",
        "StructureBP_Wall_Stone_C",
        "PrimalItemResource_Stone_C",
        "PrimalInventoryBP_StorageBox_C",
        "ShooterGameState",
        "TargetingTeam",
        "IntProperty",
        "DinoID1",
        "DinoID2",
        "UInt32Property",
    ];
    let n = |i: usize| NameRef { index: i as i32 + 1, instance: 0 };
    let inst = |i: usize, id: i32| NameRef { index: i as i32 + 1, instance: id };
    let i32p = |k: usize, v: i32| Property {
        name: n(k),
        ty: n(7),
        size: 4,
        index: 0,
        tag: Tag::None,
        value: v.to_le_bytes().to_vec(),
    };
    let u32p = |k: usize, v: u32| Property {
        name: n(k),
        ty: n(10),
        size: 4,
        index: 0,
        tag: Tag::None,
        value: v.to_le_bytes().to_vec(),
    };

    let mut objects = Vec::new();
    for idx in 0..40i32 {
        objects.push(Object {
            guid: [idx as u8; 16],
            class: n(1),
            is_item: 0,
            names: vec![inst(1, idx + 1)],
            from_data_file: 0,
            data_file_index: 0,
            location: Some([
                (idx % 8) as f32 * 400.0,
                (idx / 8) as f32 * 400.0,
                100.0,
                0.0,
                0.0,
                0.0,
            ]),
            properties_offset: 0,
            trailing: 0,
            properties: vec![
                i32p(6, if idx == 0 { 50_001 } else { 2 }),
                u32p(8, 10_000 + idx as u32),
                u32p(9, 20_000 + idx as u32),
            ],
            extra: vec![0, 0, 0, 0],
        });
    }
    objects.push(Object {
        guid: [0xA1; 16],
        class: n(2),
        is_item: 0,
        names: vec![inst(2, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: Some([500.0, 500.0, 100.0, 0.0, 0.0, 0.0]),
        properties_offset: 0,
        trailing: 0,
        properties: vec![i32p(6, 50_001)],
        extra: vec![],
    });
    objects.push(Object {
        guid: [0xA2; 16],
        class: n(4),
        is_item: 0,
        names: vec![inst(4, 1), inst(2, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![],
        extra: vec![],
    });
    objects.push(Object {
        guid: [0xA3; 16],
        class: n(3),
        is_item: 1,
        names: vec![inst(3, 1), inst(4, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![],
        extra: vec![],
    });
    objects.push(Object {
        guid: [0xA4; 16],
        class: n(5),
        is_item: 0,
        names: vec![inst(5, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![],
        extra: vec![],
    });

    let save = Save {
        version: VERSION,
        header_zero: 0,
        game_time: 500.0,
        save_count: 1,
        data_files: vec![ArkStr::new("TheIsland")],
        embedded: vec![],
        object_map: vec![],
        objects,
        hibernation: vec![0; 16],
        names: names.iter().map(|s| ArkStr::new(s)).collect(),
    };
    ark_save::write(&save)
}

#[test]
fn cli_multi_process_soak_and_parity_probe_end_to_end() {
    let exe = env!("CARGO_BIN_EXE_arkhandover");
    let root = tmp_dir("e2e");
    let src_dir = root.join("src");
    let work_dir = root.join("work");
    std::fs::create_dir_all(&src_dir).unwrap();

    let ark_path = src_dir.join("TheIsland.ark");
    atomic_write_bytes(&ark_path, &build_fixture_save()).unwrap();
    let prof1 = ArkProfile::new_minimal("76561198090602628", 1001, "Jon", "Jon", Some(1103873111), "TheIsland");
    let prof2 = ArkProfile::new_minimal("76561198090749127", 1002, "Shane", "Shane", Some(1103873111), "TheIsland");
    let tribe = ArkTribe::new_minimal(1103873111, "Humans", 1001, "Jon", "TheIsland");
    atomic_write_bytes(&src_dir.join("76561198090602628.arkprofile"), &prof1.write()).unwrap();
    atomic_write_bytes(&src_dir.join("76561198090749127.arkprofile"), &prof2.write()).unwrap();
    atomic_write_bytes(&src_dir.join("1103873111.arktribe"), &tribe.write()).unwrap();

    // 1. Live 3-round multi-process soak + mid-soak fail-closed rollback proof!
    let report_path = root.join("soak-report.json");
    let out = Command::new(exe)
        .args([
            "soak",
            "--rounds",
            "3",
            "--save-file",
            ark_path.to_str().unwrap(),
            "--save-dir",
            src_dir.to_str().unwrap(),
            "--work-dir",
            work_dir.to_str().unwrap(),
            "--active-mods",
            "731604991,2016338122",
            "--inject-fault-after",
            "1",
            "--report-out",
            report_path.to_str().unwrap(),
        ])
        .output()
        .expect("run arkhandover soak");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "soak failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(stdout.contains("arkhandover soak [PASS] rounds=3/3"), "{stdout}");
    assert!(stdout.contains("rollback [PASS]"), "{stdout}");
    assert!(stdout.contains("lost_entities=0"), "{stdout}");

    let rep_json = ark_native_diag::json::parse(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(rep_json.get_bool("passed"), Some(true));
    assert_eq!(rep_json.get_u64("rounds_completed"), Some(3));
    assert_eq!(rep_json.get_u64("total_lost_entities"), Some(0));

    // 2. Stage-105 parity-probe CLI output check
    let probe_path = root.join("parity.jsonl");
    let pout = Command::new(exe)
        .args([
            "parity-probe",
            "--save-file",
            ark_path.to_str().unwrap(),
            "--out",
            probe_path.to_str().unwrap(),
            "--run",
            "e2e-probe",
            "--empty-secs",
            "8",
            "--route-secs",
            "15",
            "--tick-hz",
            "10",
        ])
        .output()
        .expect("run arkhandover parity-probe");
    assert!(
        pout.status.success(),
        "parity-probe failed: {}",
        String::from_utf8_lossy(&pout.stderr)
    );
    let jsonl = std::fs::read_to_string(&probe_path).unwrap();
    assert!(jsonl.contains("\"kind\":\"start\""));
    assert!(jsonl.contains("\"kind\":\"player\",\"run\":\"e2e-probe\",\"ok\":true"));
    assert!(jsonl.contains("\"kind\":\"s\""));
    assert!(jsonl.contains("\"kind\":\"end\",\"run\":\"e2e-probe\",\"t\":23,\"reason\":\"done\""));

    let _ = std::fs::remove_dir_all(&root);
}
