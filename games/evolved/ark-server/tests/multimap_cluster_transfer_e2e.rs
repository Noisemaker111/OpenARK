//! Item #7 E2E proof: disk-backed obelisk/transmitter cluster transfers
//! between two independent `ark-server` dispatcher instances sharing one
//! `cluster_dir` (the `ClusterDirOverride` analogue), plus the all-6-maps
//! profile matrix (`TheIsland`, `Ragnarok`, `Aberration_P`, `Extinction`,
//! `Genesis`, `Gen2`).
//!
//! Instance A uploads on `TheIsland`; instance B (fresh memory, same shared
//! directory) lists, downloads, and fidelity-checks survivor/item/dino with
//! 100% field equality. Downloads consume the shared entry atomically, so a
//! second download on either instance fails cleanly (anti-dupe). Stock
//! limits (50 items / 20 dinos / 24 h expiry) and corrupt-file fail-closed
//! behavior are exercised against the shared store.

use ark_gameplay::dinos_breeding_cluster::{DinoRecord, ItemUpload, Sex};
use ark_server::rpc_dinos_cluster::{
    DinoClusterClientEvent, DinoClusterRequest, DinoClusterRpcDispatcher, ExtendedItemUpload,
    MapClusterProfile, CLUSTER_FILE_SUFFIX, CLUSTER_MAX_UPLOADED_DINOS,
};
use std::path::PathBuf;

const STEAM: u64 = 7_656_119_800_000_0001;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("openark-cluster-e2e-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp cluster dir");
    dir
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

fn make_rex() -> DinoRecord {
    let mut d = DinoRecord::new(4242, "Rex_Character_BP_C", Sex::Female);
    d.name = "Rexy Prime".into();
    d.owner_player_id = STEAM;
    d.tribe_id = 77;
    d.tamed = true;
    d.level = 224;
    d.xp = 12_345.5;
    d.wild_points = [12, 30, 41, 7, 19, 23, 2, 9, 14, 55, 3, 28];
    d.tamed_points = [4, 18, 22, 11, 6, 31, 1, 8, 17, 40, 5, 13];
    d.colors = [10, 20, 30, 40, 50, 60];
    d.imprint_quality = 1.0;
    d.imprint_player_id = STEAM;
    d.saddle_item = Some("Saddle_Rex_C".into());
    d.drag_weight = 500.0;
    d.location = [100.0, 200.0, 300.0];
    d.rotation = [0.0, 90.0, 0.0];
    d
}

fn make_dino(id: u64, species: &str, sex: Sex, owner: u64) -> DinoRecord {
    let mut d = DinoRecord::new(id, species, sex);
    d.name = format!("{species}-{id}");
    d.owner_player_id = owner;
    d.tamed = true;
    d.level = 100;
    d
}

fn crossbow(uploaded_at: f64) -> ExtendedItemUpload {
    ExtendedItemUpload {
        item_class: "PrimalItem_WeaponCrossbow_C".into(),
        quantity: 1,
        is_element_or_tek: false,
        uploaded_at,
        item_rating: 1.554,
        item_quality_index: 2,
        item_stat_values: vec![1.554, 0.85, 12.5],
        item_durability: 37.5,
        is_blueprint: true,
        custom_item_name: "Widowmaker".into(),
    }
}

fn dispatcher(dir: &PathBuf, map: &str) -> DinoClusterRpcDispatcher {
    DinoClusterRpcDispatcher::default().with_cluster_dir(dir.clone(), map)
}

#[test]
fn cross_map_transfer_e2e_two_instances_survivor_item_dino_anti_dupe() {
    let dir = temp_dir("xfer");
    let file = dir.join(format!("{STEAM}{CLUSTER_FILE_SUFFIX}"));

    // --- Instance A (TheIsland): upload survivor + item + Rex. ---
    let mut a = dispatcher(&dir, "TheIsland");
    a.add_dino(make_rex());
    let profile: Vec<u8> = (0u8..=255).collect();
    let ev = a.handle(DinoClusterRequest::UploadSurvivor { player_id: STEAM, profile: profile.clone(), now: 1000.0 });
    assert_eq!(ev, vec![DinoClusterClientEvent::UploadedSurvivor { player_id: STEAM }]);
    let ev = a.handle(DinoClusterRequest::UploadItemExtended { player_id: STEAM, item: crossbow(1000.0) });
    assert!(matches!(ev[0], DinoClusterClientEvent::UploadedItem { .. }), "item upload: {ev:?}");
    let ev = a.handle(DinoClusterRequest::UploadDino { key: "rex-prime".into(), dino_id: 4242, now: 1000.0 });
    assert_eq!(ev, vec![DinoClusterClientEvent::UploadedDino { key: "rex-prime".to_string() }]);
    assert!(file.exists(), "shared cluster file written: {}", file.display());

    // --- Instance B (Gen2): fresh memory, same shared dir. ---
    let mut b = dispatcher(&dir, "Gen2");
    assert!(b.cluster.store.survivors.is_empty() && b.cluster.store.dinos.is_empty(), "B starts with empty memory");

    let ev = b.handle(DinoClusterRequest::LoadUploadedDinos);
    assert_eq!(ev, vec![DinoClusterClientEvent::UploadedDinosListing { keys: vec!["rex-prime".to_string()] }]);
    let ev = b.handle(DinoClusterRequest::LoadUploadedCharacters);
    assert_eq!(ev, vec![DinoClusterClientEvent::UploadedCharactersListing { player_ids: vec![STEAM] }]);

    // Survivor: byte-identical profile.
    let up = b.download_survivor_record(STEAM, 1001.0).expect("survivor downloads on B");
    assert_eq!(up.player_id, STEAM);
    assert_eq!(up.profile_bytes, profile, "survivor profile byte fidelity");
    assert_eq!(up.uploaded_at, 1000.0);

    // Item: every extended field survives the disk round-trip.
    let items = b.download_items_extended_record(STEAM, 1001.0).expect("items download on B");
    assert_eq!(items.len(), 1);
    let got = &items[0];
    assert_eq!(got.item_class, "PrimalItem_WeaponCrossbow_C");
    assert_eq!(got.quantity, 1);
    assert!(!got.is_element_or_tek);
    assert!(approx(got.item_rating, 1.554), "155.4% rating: {}", got.item_rating);
    assert_eq!(got.item_quality_index, 2);
    assert_eq!(got.item_stat_values.len(), 3);
    assert!(approx(got.item_stat_values[0], 1.554) && approx(got.item_stat_values[1], 0.85) && approx(got.item_stat_values[2], 12.5));
    assert!(approx(got.item_durability, 37.5), "durability: {}", got.item_durability);
    assert!(got.is_blueprint, "blueprint flag preserved");
    assert_eq!(got.custom_item_name, "Widowmaker");

    // Dino via the RPC surface on B.
    let ev = b.handle(DinoClusterRequest::DownloadDino { key: "rex-prime".into(), now: 1002.0 });
    assert_eq!(ev, vec![DinoClusterClientEvent::DownloadedDino { key: "rex-prime".to_string(), dino_id: 4242 }]);
    let rex = b.dinos.iter().rev().find(|d| d.id == 4242).expect("rex live on B").clone();
    let want = make_rex();
    assert_eq!(rex.species, want.species);
    assert_eq!(rex.sex, Sex::Female);
    assert_eq!(rex.name, "Rexy Prime");
    assert_eq!(rex.level, 224);
    assert!(approx(rex.xp, 12_345.5));
    assert_eq!(rex.wild_points, want.wild_points);
    assert_eq!(rex.tamed_points, want.tamed_points);
    assert_eq!(rex.colors, want.colors);
    assert!(approx(rex.imprint_quality, 1.0), "imprint 100%: {}", rex.imprint_quality);
    assert_eq!(rex.imprint_player_id, STEAM);
    assert_eq!(rex.owner_player_id, STEAM);
    assert_eq!(rex.tribe_id, 77);
    assert_eq!(rex.saddle_item.as_deref(), Some("Saddle_Rex_C"));
    assert_eq!(rex.location, want.location);
    assert_eq!(rex.rotation, want.rotation);

    // --- Anti-dupe: every entry was consumed exactly once. ---
    let err = b.download_dino_record("rex-prime", 1003.0).expect_err("second dino download must fail");
    assert!(err.contains("UploadExpired"), "clean anti-dupe error: {err}");
    let err = b.download_survivor_record(STEAM, 1003.0).expect_err("second survivor download must fail");
    assert!(err.contains("UploadExpired"), "clean anti-dupe error: {err}");
    let again = b.download_items_extended_record(STEAM, 1003.0).expect("empty item re-download is a clean empty");
    assert!(again.is_empty(), "no duplicated items: {again:?}");
    assert!(!file.exists(), "fully-consumed cluster file removed");

    // Instance A must not resurrect anything from its stale memory either.
    let ev = a.handle(DinoClusterRequest::DownloadDino { key: "rex-prime".into(), now: 1004.0 });
    assert!(matches!(ev[0], DinoClusterClientEvent::Rejected { .. }), "A cannot re-download: {ev:?}");
    let err = a.download_survivor_record(STEAM, 1004.0).expect_err("A survivor already consumed");
    assert!(err.contains("UploadExpired"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cluster_limits_expiry_and_corrupt_file_fail_closed() {
    let dir = temp_dir("limits");
    let mut a = dispatcher(&dir, "TheIsland");

    // 50 items OK, 51st rejected (stock cap) — on A and on a fresh instance.
    for i in 0..50u32 {
        let mut it = ExtendedItemUpload::new("PrimalItem_ArmorMetal_C", 1, 1000.0);
        it.custom_item_name = format!("plate-{i}");
        a.upload_item_extended_record(STEAM, it).expect("items 1..=50 upload");
    }
    let extra = ExtendedItemUpload::new("PrimalItem_ArmorMetal_C", 1, 1000.0);
    let err = a.upload_item_extended_record(STEAM, extra.clone()).expect_err("51st item rejected on A");
    assert!(err.contains("ItemSlotsFull"), "{err}");
    let mut b = dispatcher(&dir, "Ragnarok");
    let err = b.upload_item_extended_record(STEAM, extra).expect_err("51st item rejected on B via shared dir");
    assert!(err.contains("ItemSlotsFull"), "{err}");
    let items = b.download_items_extended_record(STEAM, 1001.0).expect("B drains the 50 items");
    assert_eq!(items.len(), 50);
    assert_eq!(items[49].custom_item_name, "plate-49");

    // 20 dinos OK, 21st rejected (stock cap).
    for i in 0..CLUSTER_MAX_UPLOADED_DINOS as u64 {
        let d = make_dino(1000 + i, "Dodo_Character_BP_C", Sex::Female, STEAM);
        a.upload_dino_record(&format!("dodo-{i}"), d, 1000.0).expect("dinos 1..=20 upload");
    }
    let err = a.upload_dino_record("dodo-20", make_dino(2000, "Dodo_Character_BP_C", Sex::Male, STEAM), 1000.0).expect_err("21st dino rejected");
    assert!(err.contains("ClusterMaxDinosExceeded"), "{err}");

    // 24 h expiry: download after expiry fails and consumes the entry.
    let steam2 = STEAM + 2;
    a.upload_survivor_record(steam2, vec![9, 9, 9], 1000.0).expect("survivor2 uploads");
    let err = b.download_survivor_record(steam2, 1000.0 + 24.0 * 3600.0 + 1.0).expect_err("expired survivor rejected");
    assert!(err.contains("UploadExpired"), "{err}");
    let err = b.download_survivor_record(steam2, 1001.0).expect_err("expired entry stays gone");
    assert!(err.contains("UploadExpired"), "{err}");

    // Corrupt cluster file: fail closed, no panic, no state leakage.
    let steam3 = STEAM + 3;
    let corrupt = dir.join(format!("{steam3}{CLUSTER_FILE_SUFFIX}"));
    std::fs::write(&corrupt, b"this is not an openark cluster file").expect("plant corrupt file");
    let err = b.download_survivor_record(steam3, 1001.0).expect_err("corrupt file fails closed");
    assert!(err.contains("ClusterFileCorrupt"), "{err}");
    let ev = b.handle(DinoClusterRequest::LoadUploadedDinos);
    assert!(matches!(&ev[0], DinoClusterClientEvent::Rejected { reason } if reason.contains("ClusterFileCorrupt")), "listing fails closed: {ev:?}");
    let err = b.download_dino_record("dodo-0", 1001.0).expect_err("dino download fails closed on corrupt dir");
    assert!(err.contains("ClusterFileCorrupt"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_six_maps_matrix_and_aberration_transfer_rules() {
    // Canonical names + normalization (aliases, umap names, full paths).
    let all = MapClusterProfile::all();
    let canonical: Vec<&str> = all.iter().map(|p| p.canonical_name).collect();
    assert_eq!(canonical, vec!["TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2"]);
    for (input, want) in [
        ("TheIsland", "TheIsland"),
        ("theisland", "TheIsland"),
        ("/Game/Maps/TheIslandSubMaps/TheIsland.umap", "TheIsland"),
        ("Ragnarok", "Ragnarok"),
        ("ragnarok.umap", "Ragnarok"),
        ("Aberration_P", "Aberration_P"),
        ("Aberration", "Aberration_P"),
        ("/Game/Maps/Aberration/Aberration_P.umap", "Aberration_P"),
        ("Extinction", "Extinction"),
        ("Genesis", "Genesis"),
        ("genesis.umap", "Genesis"),
        ("Gen2", "Gen2"),
        ("Genesis2", "Gen2"),
        ("/Game/Maps/Genesis2/Gen2.umap", "Gen2"),
        ("  Ragnarok  ", "Ragnarok"),
    ] {
        assert_eq!(ark_server::rpc_dinos_cluster::normalize_cluster_map_name(input), Some(want), "normalize {input:?}");
        assert_eq!(MapClusterProfile::for_map(input).map(|p| p.canonical_name), Some(want), "profile {input:?}");
    }
    assert_eq!(MapClusterProfile::for_map("TheCenter"), None, "non-cluster map has no profile");
    assert_eq!(MapClusterProfile::for_map("NotAMap"), None);

    // VFS directory-boundary isolation: Genesis never collides with Gen2.
    let genesis = MapClusterProfile::for_map("Genesis").unwrap();
    let gen2 = MapClusterProfile::for_map("Gen2").unwrap();
    assert_eq!(genesis.content_prefix, "/Game/Maps/Genesis/");
    assert_eq!(gen2.content_prefix, "/Game/Maps/Genesis2/");
    assert_eq!(genesis.content_prefixes()[0], "/Game/Maps/Genesis/");
    assert_eq!(gen2.content_prefixes()[0], "/Game/Maps/Genesis2/");
    assert!(genesis.path_belongs_to_map("/Game/Maps/Genesis/Genesis.umap"));
    assert!(!genesis.path_belongs_to_map("/Game/Maps/Genesis2/Gen2.umap"), "Genesis prefix must not claim Gen2 content");
    assert!(gen2.path_belongs_to_map("/Game/Maps/Genesis2/Gen2.umap"));
    assert!(!gen2.path_belongs_to_map("/Game/Maps/Genesis/Genesis.umap"), "Gen2 prefix must not claim Genesis content");
    assert!(!genesis.path_belongs_to_map("/Game/Maps/TheIslandSubMaps/TheIsland.umap"));

    // Feature flags + boss catalogs per map.
    let island = MapClusterProfile::for_map("TheIsland").unwrap();
    assert!(island.supports_boss_arena("BroodmotherLysrix") && island.supports_boss_arena("Megapithecus") && island.supports_boss_arena("Dragon"));
    assert!(!island.supports_boss_arena("RockwellPrime"));
    assert!(!island.supports_missions && !island.supports_hexagons && !island.supports_osd);

    let rag = MapClusterProfile::for_map("Ragnarok").unwrap();
    assert!(rag.supports_boss_arena("Ragnarok_Dragon") && rag.flyer_downloads_allowed);

    let aber = MapClusterProfile::for_map("Aberration_P").unwrap();
    assert!(aber.is_aberration() && aber.supports_boss_arena("RockwellPrime"));
    assert!(!aber.flyer_downloads_allowed && !aber.foreign_dino_downloads_allowed);

    let ext = MapClusterProfile::for_map("Extinction").unwrap();
    assert!(ext.supports_osd && ext.supports_boss_arena("KingTitan") && ext.supports_boss_arena("IceTitan"));

    assert!(genesis.supports_missions && genesis.supports_hexagons && genesis.supports_boss_arena("VR_Gaia"));
    assert!(gen2.supports_missions && gen2.supports_hexagons && gen2.supports_boss_arena("Gen2_Overseer"));
    for p in &all {
        assert!(!p.boss_arenas.is_empty(), "{} has a boss catalog", p.canonical_name);
        assert!(p.path_belongs_to_map(&format!("{}SomeMap.umap", p.content_prefix)), "{} claims its own prefix", p.canonical_name);
    }

    // Aberration transfer rules at the profile level.
    let ptera = make_dino(1, "Pteranodon_Character_BP_C", Sex::Female, STEAM);
    let rex = make_rex();
    let ravager = make_dino(2, "Ravager_Character_BP_C", Sex::Male, STEAM);
    let rock_drake = make_dino(3, "RockDrake_Character_BP_C", Sex::Female, STEAM);
    assert!(aber.download_rejection(&ptera).is_some(), "non-native flyer blocked on Aberration");
    assert!(aber.download_rejection(&rex).is_some(), "foreign dino blocked on Aberration");
    assert_eq!(aber.download_rejection(&ravager), None, "native ground dino allowed");
    assert_eq!(aber.download_rejection(&rock_drake), None, "native cave flyer allowed");
    assert_eq!(island.download_rejection(&ptera), None, "flyers transfer freely to TheIsland");
    assert_eq!(gen2.download_rejection(&ptera), None);

    // Live rule: TheIsland -> Aberration_P pteranodon upload is rejected at
    // download and the entry remains downloadable on TheIsland.
    let dir = temp_dir("aberration");
    let mut a = dispatcher(&dir, "TheIsland");
    a.upload_dino_record("pter-1", make_dino(77, "Pteranodon_Character_BP_C", Sex::Female, STEAM), 1000.0).expect("pter uploads on island");
    let mut b = dispatcher(&dir, "Aberration_P");
    let err = b.download_dino_record("pter-1", 1001.0).expect_err("aberration rejects non-native flyer");
    assert!(err.contains("flyer transfer blocked on Aberration_P"), "{err}");
    assert!(dir.join(format!("{STEAM}{CLUSTER_FILE_SUFFIX}")).exists(), "rejected download keeps the entry");
    let back = a.download_dino_record("pter-1", 1002.0).expect("island re-downloads its pteranodon");
    assert_eq!(back.species, "Pteranodon_Character_BP_C");
    let _ = std::fs::remove_dir_all(&dir);

    // In-memory (cluster_dir = None) regression: legacy item RPC still works.
    let mut mem = DinoClusterRpcDispatcher::default();
    assert!(mem.cluster_dir.is_none());
    let legacy = ItemUpload { item_class: "PrimalItem_WeaponCrossbow_C".into(), quantity: 1, is_element_or_tek: false, uploaded_at: 5.0 };
    let ev = mem.handle(DinoClusterRequest::UploadItem { player_id: STEAM, item: legacy });
    assert!(matches!(ev[0], DinoClusterClientEvent::UploadedItem { .. }), "{ev:?}");
    let ev = mem.handle(DinoClusterRequest::DownloadItems { player_id: STEAM, now: 6.0 });
    assert_eq!(ev, vec![DinoClusterClientEvent::DownloadedItems { player_id: STEAM, count: 1 }]);
    assert_eq!(mem.last_downloaded_items.len(), 1);
    assert_eq!(mem.last_downloaded_items[0].item_class, "PrimalItem_WeaponCrossbow_C");
}
