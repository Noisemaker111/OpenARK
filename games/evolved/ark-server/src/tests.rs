//! Unit & end-to-end integration tests for `games/evolved/ark-server`.

use crate::boot::BootedServer;
use crate::cli::LaunchConfig;
use crate::diag::summarize_ticks;
use crate::physics_bridge::PhysicsWorld;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_movement::component::CharacterMovement;
use ark_movement::config::{MovementConfig, NetworkConfig};
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::{ReconcileOutcome, ServerMoveInput, ServerPredictionData};
use ark_movement::types::{CapsuleShape, CompressedFlags, MovementMode};
use ark_native_diag::boot_diag::{BootSummaryOptions, VerdictStatus, analyze_file};
use ark_physics::channel::CollisionFilter;
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Transform as PhysTransform, Vec3 as PhysVec3};
use ark_physics::scene::StaticSceneBuilder;
use ark_server_net::rcon::rcon_client_command;
use ark_world::World;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(tag: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "openark-ark-server-test-{}-{tag}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn cli_parses_real_ark_url_and_native_flags() {
    let args = [
        "TheIsland?listen?SessionName=OpenARK Test?MaxPlayers=40?RCONEnabled=True?AltSaveDirectoryName=ArkBench",
        "-Port=7778",
        "-QueryPort=27016",
        "-RCONPort=32331",
        "-ActiveMods=731604991,2016338122,1404697612",
        "-ServerPassword=joinpw",
        "-ServerAdminPassword=adminpw",
        "-NoBattlEye",
        "--content-dir",
        "/srv/ark/server/ShooterGame/Content",
        "--save-file",
        "/tmp/TheIsland.ark",
        "--config-dir",
        "/tmp/cfg",
        "--diag-out",
        "/tmp/diag.jsonl",
        "--max-ticks",
        "300",
        "--tick-hz",
        "30",
        "--save-out",
        "/tmp/out.ark",
        "--no-physics-submaps",
        "--smoke-client",
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse args");
    assert_eq!(cfg.map_name, "TheIsland");
    assert!(cfg.listen);
    assert_eq!(cfg.session_name.as_deref(), Some("OpenARK Test"));
    assert_eq!(cfg.max_players, Some(40));
    assert_eq!(cfg.game_port, 7778);
    assert_eq!(cfg.query_port, 27016);
    assert_eq!(cfg.rcon_port, 32331);
    assert!(cfg.rcon_enabled);
    assert_eq!(cfg.active_mods, vec![731604991, 2016338122, 1404697612]);
    assert_eq!(cfg.alt_save_directory_name.as_deref(), Some("ArkBench"));
    assert_eq!(cfg.server_password.as_deref(), Some("joinpw"));
    assert_eq!(cfg.server_admin_password.as_deref(), Some("adminpw"));
    assert!(cfg.no_battleye);
    assert_eq!(cfg.max_ticks, Some(300));
    assert!((cfg.tick_hz - 30.0).abs() < 1e-6);
    assert!(cfg.no_physics_submaps);
    assert!(cfg.smoke_client);
    assert_eq!(cfg.ue_map_path(), "/Game/Maps/TheIslandSubMaps/TheIsland");
}

#[test]
fn physics_bridge_drives_character_movement_and_server_move() {
    // Build a real `ark-physics` BVH scene with a solid floor slab at z = 0..20 (top at z = 20).
    let mut store = GeometryStore::new();
    let slab = store.add_box(PhysVec3::new(5_000.0, 5_000.0, 10.0));
    let mut builder = StaticSceneBuilder::new(store);
    builder.add_body(
        slab,
        PhysTransform::from_translation(PhysVec3::new(0.0, 0.0, 10.0)),
        CollisionFilter::block_all(),
        1,
    );
    let scene = builder.build();
    let physics = PhysicsWorld::from_built(
        scene,
        ark_ai::navmesh::NavMesh::new(7, ark_ai::navmesh::DtNavMeshParams::default()),
        1,
        0,
        1,
        0,
        0,
        0,
    );

    let capsule = CapsuleShape::default();
    let start_z = 20.0 + capsule.half_height + 2.0;
    let mut cm = CharacterMovement::new(
        MoveVec3::new(0.0, 0.0, start_z),
        capsule,
        MovementConfig::default(),
    );
    cm.set_movement_mode(MovementMode::Walking, 0);

    let mut pred = ServerPredictionData::default();
    let net_cfg = NetworkConfig::default();

    // A large client-claimed teleport should trigger `ReconcileOutcome::Corrected`.
    let bad_move = ServerMoveInput {
        timestamp: 0.0333,
        in_accel: MoveVec3::new(500.0, 0.0, 0.0),
        client_loc: MoveVec3::new(9999.0, 0.0, start_z),
        compressed_flags: CompressedFlags(0),
        client_roll: 0,
        view: 0,
        client_movement_base: None,
        client_movement_mode: MovementMode::Walking.pack_network(0),
    };
    let outcome = cm.server_move(bad_move, 0.0333, 0.0333, &mut pred, &net_cfg, &physics);
    assert!(
        matches!(outcome, ReconcileOutcome::Corrected { .. }),
        "expected correction on large client drift, got {outcome:?}"
    );
}

#[test]
fn end_to_end_live_udp_a2s_rcon_save_and_diag_pass() {
    let dir = temp_test_dir("e2e");
    let cfg_dir = dir.join("Config");
    let save_dir = dir.join("SavedArks");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&save_dir).unwrap();

    // Write real GameUserSettings.ini + Game.ini + Engine.ini
    std::fs::write(
        cfg_dir.join("GameUserSettings.ini"),
        "[ServerSettings]\n\
         ServerPVE=True\n\
         ServerPassword=testjoin\n\
         ServerAdminPassword=testadmin\n\
         XPMultiplier=2.0\n\
         TamingSpeedMultiplier=5.0\n\
         HarvestAmountMultiplier=3.0\n\
         DifficultyOffset=1.0\n\
         OverrideOfficialDifficulty=5.0\n\
         AutoSavePeriodMinutes=15.0\n\
         [SessionSettings]\n\
         SessionName=OpenARK Native E2E\n\
         [/Script/Engine.GameSession]\n\
         MaxPlayers=32\n",
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("Game.ini"),
        "[/Script/ShooterGame.ShooterGameMode]\n\
         BabyMatureSpeedMultiplier=10.0\n\
         EggHatchSpeedMultiplier=10.0\n\
         OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_StoneWall_C\",EngramHidden=True,EngramPointsCost=0,EngramLevelRequirement=1,RemoveEngramPreReq=False)\n",
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("Engine.ini"),
        "[/Script/OnlineSubsystemUtils.IpNetDriver]\n\
         NetServerMaxTickRate=30\n",
    )
    .unwrap();

    // Build a synthetic `.ark` v9 save with dinos, structures, items, status, inventory, and spawner.
    let mut seed_world = World::new();
    let dodo = seed_world.spawn_actor("Dodo_Character_BP_C", [120.0, 240.0, 50.0, 0.0, 45.0, 0.0]);
    let _ = seed_world.spawn_component(dodo, "DinoCharacterStatusComponent_BP_Dodo_C", "MyCharacterStatusComponent");
    let inv = seed_world
        .spawn_component(dodo, "PrimalInventoryBP_Dodo_C", "MyInventoryComponent")
        .unwrap();
    let _ = seed_world.spawn_component(inv, "PrimalItemConsumable_RawMeat_C", "PrimalItem_1");
    let _ = seed_world.spawn_actor("Rex_Character_BP_C", [600.0, -300.0, 50.0, 0.0, 180.0, 0.0]);
    let _ = seed_world.spawn_actor("StructureBP_MetalFloor_C", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let _ = seed_world.spawn_actor("NPCZoneManager", [1000.0, 1000.0, 100.0, 0.0, 0.0, 0.0]);
    let save_path = save_dir.join("TheIsland.ark");
    std::fs::write(&save_path, seed_world.export_save_bytes()).unwrap();

    // Write valid `.arkprofile` and `.arktribe` alongside the save.
    let profile = ArkProfile::new_minimal(
        "76561198000000042",
        100042,
        "SmokeSurvivor",
        "SmokeSurvivor",
        Some(123456),
        "TheIsland",
    );
    std::fs::write(save_dir.join("76561198000000042.arkprofile"), profile.write()).unwrap();
    let tribe = ArkTribe::new_minimal(123456, "OpenARK Tribe", 100042, "SmokeSurvivor", "TheIsland");
    std::fs::write(save_dir.join("123456.arktribe"), tribe.write()).unwrap();

    let diag_out = dir.join("diag.jsonl");
    let save_out = dir.join("TheIsland_out.ark");

    let launch = LaunchConfig::parse_args([
        "TheIsland?listen",
        "-Port=0",
        "-QueryPort=0",
        "-RCONPort=0",
        "--bind",
        "127.0.0.1",
        "--config-dir",
        cfg_dir.to_str().unwrap(),
        "--save-file",
        save_path.to_str().unwrap(),
        "--diag-out",
        diag_out.to_str().unwrap(),
        "--save-out",
        save_out.to_str().unwrap(),
        "--max-ticks",
        "60",
        "--tick-hz",
        "60",
        "--no-physics-submaps",
        "--smoke-client",
    ])
    .expect("parse e2e launch");

    let booted = BootedServer::boot(launch).expect("boot server");
    assert_eq!(booted.hydration.dinos_hydrated, 2);
    assert_eq!(booted.hydration.structures_hydrated, 1);
    assert_eq!(booted.hydration.profiles_loaded, 1);
    assert_eq!(booted.hydration.tribes_loaded, 1);

    let summary = booted.run(None).expect("run server with live smoke client");
    assert_eq!(summary.verdict, VerdictStatus::Pass);
    assert_eq!(summary.tick_summary.ticks, 60);
    assert_eq!(summary.players_joined_total, 1);
    assert!(summary.rpcs_processed_total >= 1);
    assert!(summary.rcon_commands_total >= 3);
    assert_eq!(summary.save_export_byte_identical, Some(true));
    assert!(save_out.is_file());

    let smoke = summary.smoke_report.expect("smoke report present");
    assert!(smoke.server_move_ack_received);
    assert!(smoke.replicated_actor_bunches >= 2);
    assert_eq!(smoke.a2s_player_count, 1);
    assert!(smoke.rcon_list_players.contains("SmokeSurvivor"));
    assert!(smoke.rcon_save_world.contains("World Saved"));

    // Verify `arkdiag boot-summary` analyzer passes our emitted JSONL with exit_code == 0!
    let boot_summary = analyze_file(&diag_out, &BootSummaryOptions::default())
        .expect("analyze diag jsonl");
    assert_eq!(
        boot_summary.verdict,
        VerdictStatus::Pass,
        "expected PASS verdict from arkdiag boot-summary, got {:?}: failures={:?} warns={:?}",
        boot_summary.verdict,
        boot_summary.failure_reasons,
        boot_summary.warning_reasons,
    );
    assert_eq!(boot_summary.exit_code(), 0);
    assert!(boot_summary.parse_errors.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rcon_doexit_triggers_graceful_shutdown() {
    let launch = LaunchConfig::parse_args([
        "TheIsland?listen",
        "-Port=0",
        "-QueryPort=0",
        "-RCONPort=0",
        "-ServerAdminPassword=pw123",
        "--bind",
        "127.0.0.1",
        "--max-ticks",
        "500",
        "--tick-hz",
        "60",
        "--no-physics-submaps",
    ])
    .unwrap();
    let booted = BootedServer::boot(launch).unwrap();
    let rcon_addr = booted.network.bound.rcon_tcp.expect("rcon bound");

    let client = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let status = rcon_client_command(rcon_addr, "pw123", "ServerStatus", Duration::from_secs(3))
            .expect("RCON ServerStatus");
        assert!(status.contains("map=TheIsland"), "unexpected status: {status}");
        let exit = rcon_client_command(rcon_addr, "pw123", "DoExit", Duration::from_secs(3))
            .expect("RCON DoExit");
        assert!(exit.contains("Exiting"), "unexpected DoExit reply: {exit}");
    });

    let summary = booted.run(None).expect("graceful shutdown via RCON DoExit");
    client.join().unwrap();
    assert!(
        summary.tick_summary.ticks < 500,
        "expected early exit before 500 ticks, ran {}",
        summary.tick_summary.ticks
    );
    assert_eq!(summary.verdict, VerdictStatus::Pass);
}

#[test]
fn tick_summary_percentiles_and_overruns() {
    let samples = [0.2, 0.3, 0.4, 0.5, 1.0, 2.0, 40.0];
    let s = summarize_ticks(&samples, 30.0, 100, 4);
    assert_eq!(s.ticks, 7);
    assert_eq!(s.overruns, 1);
    assert!((s.p50_ms - 0.5).abs() < 1e-6);
    assert!((s.max_ms - 40.0).abs() < 1e-6);
    assert_eq!(s.actors, 100);
    assert_eq!(s.timers, 4);
}
