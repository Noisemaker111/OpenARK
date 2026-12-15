use ark_contracts::join::{
    FailureKind, InstallMode, JoinFailure, JoinSnapshot, JoinStage, ModSyncSummary, ModTransferSource,
    ProgressMetric, StageSubstate, StuckInfo, StuckReason, compute_progress,
};

use super::strip::{StripFrame, Tone};
use super::{StageSize, StageSizes, map_key_of_name, map_key_of_umap, short_asset_path};

const MB: u64 = 1 << 20;

#[test]
fn stage_sizes_round_trip_bytes_and_assets_and_backwards_compat() {
    let dir = std::env::temp_dir().join(format!("openark-sizes-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("stage-sizes.json");

    // Legacy v1 JSON without `assets` field still loads cleanly.
    std::fs::write(&path, r#"{"version":1,"stages":{"boot":{"bytes":235000000,"ms":4200}}}"#).unwrap();
    let mut loaded = StageSizes::load(&path);
    assert_eq!(loaded.get("boot"), Some(StageSize { bytes: 235_000_000, assets: 0, ms: 4200 }));
    assert_eq!(loaded.expected("boot"), Some(235_000_000));
    assert_eq!(loaded.expected_assets("boot"), None);

    // Recording bytes + assets persists both and supports warm 0-byte asset totals.
    loaded.record_with_assets("gamedata:8:deadbeef", 0, 30_800, 14_000);
    loaded.save(&path).unwrap();
    let again = StageSizes::load(&path);
    assert_eq!(again.expected("gamedata:8:deadbeef"), None);
    assert_eq!(again.expected_assets("gamedata:8:deadbeef"), Some(30_800));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strip_frame_projects_cold_game_data_step_3_of_5_with_eta() {
    let mut progress = ProgressMetric {
        bytes_done: 1_500 * MB,
        bytes_expected: Some(4_608 * MB),
        bytes_from_disk: 500 * MB,
        bytes_from_network: 1_000 * MB,
        read_bps: 25 * MB,
        net_bps: 20 * MB,
        expected_is_estimate: true,
        ..Default::default()
    };
    compute_progress(&mut progress, false);
    let snap = JoinSnapshot {
        install_mode: InstallMode::Tiny,
        target_label: "147.135.6.166:7777".into(),
        stage: JoinStage::LoadGameData,
        elapsed_ms: 90_000,
        stage_elapsed_ms: 60_000,
        progress,
        mods: Some(ModSyncSummary {
            ready: 8,
            total: 8,
            source: ModTransferSource::SteamCmd,
            items: Vec::new(),
        }),
        ..Default::default()
    };

    let f = StripFrame::from_snapshot(&snap, 1.0, false);
    assert_eq!(f.tone, Tone::Normal);
    assert_eq!(f.title, "Loading game data & 8 mods");
    assert_eq!(f.stepper.unwrap().0, 2); // Step 3 of 5: Game Data (NEVER Mods!)
    assert!(f.left_caption.contains("~4.50 GB"), "got: {}", f.left_caption);
    assert!(f.left_caption.contains("33%"), "got: {}", f.left_caption);
    assert!(f.right_caption.contains("left"), "got: {}", f.right_caption);
}

#[test]
fn strip_frame_switches_to_assets_on_warm_local_load() {
    let mut progress = ProgressMetric {
        items_done: 15_000,
        items_expected: Some(30_000),
        items_per_sec: 1_500.0,
        expected_is_estimate: false,
        ..Default::default()
    };
    compute_progress(&mut progress, false);
    let snap = JoinSnapshot {
        install_mode: InstallMode::Tiny,
        stage: JoinStage::LoadGameData,
        progress,
        ..Default::default()
    };
    let f = StripFrame::from_snapshot(&snap, 1.0, false);
    assert!(f.left_caption.contains("15000 / 30000 assets"), "got: {}", f.left_caption);
    assert!(f.right_caption.contains("1500 assets/s"), "got: {}", f.right_caption);
    assert!(f.right_caption.contains("0:10 left"), "got: {}", f.right_caption);
}

#[test]
fn strip_frame_renders_stuck_and_failed_and_in_world_truthfully() {
    let stuck_snap = JoinSnapshot {
        stage: JoinStage::LoadGameData,
        stuck: Some(StuckInfo {
            reason: StuckReason::LoadStalled,
            quiet_secs: 35,
            summary: "Load stalled in load_game_data for 35s".into(),
            next_step: "Restart ARK if loading does not resume".into(),
            top_frames: Vec::new(),
        }),
        ..Default::default()
    };
    let sf = StripFrame::from_snapshot(&stuck_snap, 1.0, false);
    assert_eq!(sf.tone, Tone::Stuck);
    assert!(sf.left_caption.contains("35s"));
    assert!(sf.right_caption.contains("Restart ARK"));

    let fail_snap = JoinSnapshot {
        stage: JoinStage::Failed,
        failure: Some(JoinFailure {
            kind: FailureKind::InvalidPassword,
            stage: JoinStage::ConnectServer,
            summary: "Invalid server password".into(),
            next_step: "Check the server password and try joining again".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ff = StripFrame::from_snapshot(&fail_snap, 1.0, false);
    assert_eq!(ff.tone, Tone::Failed);
    assert_eq!(ff.title, "Join failed: Invalid server password");
    assert!(ff.left_caption.contains("Check the server password"));

    let world_snap = JoinSnapshot {
        stage: JoinStage::InWorld,
        map: Some("TheIsland".into()),
        elapsed_ms: 84_000,
        ..Default::default()
    };
    let wf = StripFrame::from_snapshot(&world_snap, 1.0, true);
    assert!(wf.compact);
    assert_eq!(wf.tone, Tone::Done);
    assert_eq!(wf.title, "Welcome to The Island · joined in 1:24");
}

#[test]
fn strip_frame_handles_spawn_character_creation() {
    let snap = JoinSnapshot {
        stage: JoinStage::Spawning,
        substate: StageSubstate::SpawnCharacterCreation,
        map: Some("TheIsland".into()),
        ..Default::default()
    };
    let f = StripFrame::from_snapshot(&snap, 1.0, true);
    assert!(f.compact);
    assert_eq!(f.title, "Choose a spawn point in ARK");
}

#[test]
fn helper_paths_and_map_keys() {
    assert_eq!(map_key_of_name("/Game/Maps/TheIslandSubMaps/TheIsland?listen"), "theisland");
    assert_eq!(map_key_of_umap("shootergame/content/maps/theislandsubmaps/theisland.umap").as_deref(), Some("theisland"));
    assert_eq!(
        short_asset_path("ShooterGame/Content/Maps/TheIslandSubMaps/Foo/Bar/Baz.umap"),
        "Maps/TheIslandSubMaps/…/Baz.umap"
    );
}
