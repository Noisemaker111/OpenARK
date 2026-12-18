//! Track 2: hermetic synthetic proofs for the offline whole-save wire auditor
//! plus the real `TheIsland.ark` audit (skips cleanly when the save is absent).

use std::path::{Path, PathBuf};
use std::time::Instant;

use ark_server::wire_audit::{audit_save_file, audit_world_wire_contracts};
use ark_world::World;
use ark_world::store::ObjectKind;

fn set_f32(w: &mut World, id: ark_world::store::ObjectId, name: &str, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size: 4,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: v.to_le_bytes().to_vec(),
        },
    );
}

fn set_obj_ref_index(w: &mut World, id: ark_world::store::ObjectId, name: &str, target_index: i32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("ObjectProperty");
    w.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size: 4,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: target_index.to_le_bytes().to_vec(),
        },
    );
}

const LOC: [f32; 6] = [100.0, 200.0, 300.0, 0.0, 0.0, 0.0];

fn any_sample_has(samples: &[String], needle: &str) -> bool {
    samples.iter().any(|s| s.split(needle).count() > 1)
}

/// Clean synthetic world covering every check's happy path.
fn clean_world() -> World {
    let mut w = World::new();
    // PC first (channel order), then a structure+container, crates, dino, items.
    let _pc = w.spawn_actor("ShooterPlayerController", LOC);
    let storage = w.spawn_actor("StorageBox_Small_C", LOC);
    let inv = w
        .spawn_component(storage, "PrimalInventoryBP_Container_C", "PrimalInventoryBP_Container_C_1")
        .expect("container inventory component");
    let salmon = w.spawn_actor("Salmon_Character_BP_C", LOC);
    let _status = w
        .spawn_component(salmon, "PrimalCharacterStatusComponent", "DinoCharacterStatus_BP_C1")
        .expect("salmon status component");
    let _sky = w.spawn_actor("SupplyCrate_Level03_C", LOC);
    let _cave = w.spawn_actor("SupplyCrate_Cave_C", LOC);
    let stone = w.spawn_actor("PrimalItemResource_Stone_C", LOC);
    w.objects_mut().set_outer(stone, inv);
    set_obj_ref_index(&mut w, stone, "OwnerInventory", inv.index as i32);
    set_f32(&mut w, stone, "ItemRating", 1.0);
    set_f32(&mut w, stone, "ItemDurability", 0.0); // broken-by-stock default: fine
    w
}

#[test]
fn clean_synthetic_world_passes() {
    let w = clean_world();
    let start = Instant::now();
    let report = audit_world_wire_contracts(&w, None);
    let elapsed = start.elapsed();
    eprintln!("{}", report.format_summary());
    assert!(report.hard_failures.is_empty(), "hard: {:?}", report.hard_failures);
    assert_eq!(report.species, 1, "Salmon species counted");
    assert!(report.structures >= 1, "storage structure counted: {}", report.format_summary());
    assert!(report.containers >= 1, "container inventory counted");
    assert_eq!(report.supply_crates, 2);
    assert_eq!(report.supply_crate_sky, 1);
    assert_eq!(report.supply_crate_local, 1);
    assert_eq!(report.items, 1);
    assert_eq!(report.broken_items, 1);
    assert_eq!(report.orphan_items, 0);
    assert!(report.layouts_checked >= 25);
    assert!(elapsed.as_secs() < 2, "synthetic audit must stay fast: {elapsed:?}");
    // JSON renders and carries the scorecard fields.
    let json = report.to_json();
    assert!(any_sample_has(&[json.clone()], "\"objects\""), "json objects field: {json}");
    assert!(any_sample_has(&[json.clone()], "\"hard_failure_count\":0"), "json hard count: {json}");
}

#[test]
fn wrong_dino_status_subobject_is_hard_failure() {
    let mut w = World::new();
    let salmon = w.spawn_actor("Salmon_Character_BP_C", LOC);
    let _wrong = w
        .spawn_component(salmon, "PrimalCharacterStatusComponent", "MyCharacterStatusComponent")
        .expect("status component");
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert_eq!(report.hard_failure_count, 1, "report: {}", report.format_summary());
    assert!(any_sample_has(&report.hard_failures, "dino-status"), "sample names check: {:?}", report.hard_failures);
    assert!(any_sample_has(&report.hard_failures, "Salmon_Character_BP_C"));
}

#[test]
fn inventory_component_forced_to_structure_kind_is_hard_failure() {
    let mut w = World::new();
    let storage = w.spawn_actor("StorageBox_Small_C", LOC);
    let inv = w
        .spawn_component(storage, "PrimalInventoryBP_Container_C", "PrimalInventoryBP_Container_C_1")
        .expect("inventory component");
    // Inject the bug shape: store kind says Structure for an inventory object.
    assert!(w.objects_mut().set_kind(inv, ObjectKind::Structure));
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert!(any_sample_has(&report.hard_failures, "structure-classification"), "hard: {:?}", report.hard_failures);
    assert!(report.containers >= 1);
}

#[test]
fn cave_crate_with_sky_prefix_is_hard_failure() {
    let mut w = World::new();
    let _bad = w.spawn_actor("SupplyCrate_Level03_Cave_C", LOC);
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert!(any_sample_has(&report.hard_failures, "crate-gating"), "hard: {:?}", report.hard_failures);
    assert!(any_sample_has(&report.hard_failures, "handle 79"));
}

#[test]
fn orphan_item_owner_inventory_is_reported() {
    let mut w = World::new();
    let stone = w.spawn_actor("PrimalItemResource_Stone_C", LOC);
    set_obj_ref_index(&mut w, stone, "OwnerInventory", 999_999);
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert_eq!(report.orphan_items, 1);
    assert!(any_sample_has(&report.advisories, "item-orphan"), "advisories: {:?}", report.advisories);
}

#[test]
fn negative_item_rating_is_hard_failure() {
    let mut w = World::new();
    let stone = w.spawn_actor("PrimalItemResource_Stone_C", LOC);
    set_f32(&mut w, stone, "ItemRating", -3.0);
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert!(any_sample_has(&report.hard_failures, "item-rating"), "hard: {:?}", report.hard_failures);
}

#[test]
fn controller_after_containers_is_hard_failure() {
    let mut w = World::new();
    let storage = w.spawn_actor("StorageBox_Small_C", LOC);
    let _inv = w
        .spawn_component(storage, "PrimalInventoryBP_Container_C", "PrimalInventoryBP_Container_C_1")
        .expect("inventory component");
    let _pc = w.spawn_actor("ShooterPlayerController", LOC);
    let report = audit_world_wire_contracts(&w, None);
    eprintln!("{}", report.format_summary());
    assert!(any_sample_has(&report.hard_failures, "channel-order"), "hard: {:?}", report.hard_failures);
}

#[test]
fn audit_real_save_wire_contracts() {
    let save_path: PathBuf = match std::env::var_os("OPENARK_AUDIT_SAVE") {
        Some(v) => PathBuf::from(v),
        None => {
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
            let relative = manifest.join("../../../ark-render/target/parity-1to1/TheIsland.ark");
            if relative.is_file() {
                relative
            } else {
                let main_repo =
                    Path::new(r"C:\Users\Jk101\Projects\OpenARK\ark-render\target\parity-1to1\TheIsland.ark");
                if main_repo.is_file() {
                    main_repo.to_path_buf()
                } else {
                    eprintln!(
                        "audit_real_save_wire_contracts: no TheIsland.ark at {} or {}; skipping",
                        relative.display(),
                        main_repo.display()
                    );
                    return;
                }
            }
        }
    };
    let start = Instant::now();
    let report = audit_save_file(&save_path, None).expect("audit real save");
    let wall = start.elapsed();
    eprintln!("save={}", save_path.display());
    eprintln!("{}", report.format_summary());
    eprintln!("audit_real_save_wire_contracts wall_elapsed_ms={}", wall.as_millis());
    eprintln!("audit_real_save_wire_contracts report_elapsed_ms={}", report.elapsed_ms);
    assert!(
        report.hard_failures.is_empty(),
        "real-save hard failures (must stay zero for fixed invariants): count={} samples={:?}",
        report.hard_failure_count,
        report.hard_failures
    );
    assert!(report.objects > 0, "real save must contain objects");
    assert!(report.species > 0, "real save must contain dino species with status subobjects");
    assert!(wall.as_secs() < 30, "real-save audit must stay offline-fast: {wall:?}");
}
