//! Unit & end-to-end integration tests for `games/evolved/ark-server`.

use crate::boot::BootedServer;
use crate::cli::LaunchConfig;
use crate::diag::summarize_ticks;
use crate::gameplay_world::GameplayWorld;
use crate::physics_bridge::{PhysicsWorld, discover_map_umaps};
use ark_bpvm::host::ClassDef;
use ark_bpvm::opcode::Opcode;
use ark_bpvm::program::{CompiledArg, CompiledExpr, CompiledFunction, SymbolRef};
use ark_bpvm::value::Value as VmValue;
use ark_gameplay::ServerRules;
use ark_handover::gate::{StandbyGate, query_a2s_owning_id};
use ark_mods_runtime::ModRuntime;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_mods_runtime::vfs::VirtualFs;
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
use std::collections::{BTreeMap, HashMap};
use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;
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
    cm.set_movement_mode(MovementMode::Walking, 0, &physics);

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
        client_base_bone_name: ark_movement::BoneName::NONE,
        client_movement_mode: MovementMode::Walking.pack_network(0),
    };
    let ctx = ark_movement::ServerMoveContext::player(0.0333, 0.0333);
    let outcome = cm.server_move(bad_move, &ctx, &mut pred, &net_cfg, &physics);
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
        "900",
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

    let summary = booted.run_smoke_test().expect("run server with live smoke client");
    assert_eq!(summary.verdict, VerdictStatus::Pass);
    assert!((1..900).contains(&summary.tick_summary.ticks));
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
    let rcon_addr = booted
        .network
        .as_ref()
        .expect("network bound")
        .bound
        .rcon_tcp
        .expect("rcon bound");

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

#[test]
fn cli_parses_standby_parity_and_navmesh_flags() {
    let args = [
        "Gen2?listen",
        "--standby-dir",
        "/tmp/handover",
        "--steam-id",
        "90200012345678901",
        "--standby-timeout",
        "45",
        "--parity-out",
        "/tmp/parity.jsonl",
        "--parity-empty",
        "12",
        "--parity-route",
        "24",
        "--parity-seed",
        "42",
        "--freeze-wild",
        "--navmesh-max-tiles",
        "512",
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse extended args");
    assert_eq!(cfg.map_name, "Gen2");
    assert_eq!(cfg.ue_map_path(), "/Game/Maps/Genesis2/Gen2");
    assert_eq!(cfg.standby_dir, Some(PathBuf::from("/tmp/handover")));
    assert_eq!(cfg.steam_id, Some(90200012345678901));
    assert_eq!(cfg.standby_timeout_secs, 45);
    assert_eq!(cfg.parity_out, Some(PathBuf::from("/tmp/parity.jsonl")));
    assert_eq!(cfg.parity_empty_secs, 12);
    assert_eq!(cfg.parity_route_secs, 24);
    assert_eq!(cfg.parity_seed, 42);
    assert!(cfg.freeze_wild);
    assert_eq!(cfg.navmesh_max_tiles, Some(512));
}

#[test]
fn cli_map_aliases_resolve_to_the_same_ue_map_path_as_the_package_name() {
    // Display names players/tools use (`Aberration`, `Genesis2`) must advertise
    // the same Welcome travel URL as the server package names (`Aberration_P`,
    // `Gen2`) — ark-server-abi maps.rs is the ground-truth table.
    for (input, want) in [
        ("Aberration?listen", "/Game/Maps/Aberration/Aberration_P"),
        ("Aberration_P?listen", "/Game/Maps/Aberration/Aberration_P"),
        ("Genesis2?listen", "/Game/Maps/Genesis2/Gen2"),
        ("Gen2?listen", "/Game/Maps/Genesis2/Gen2"),
    ] {
        let cfg = LaunchConfig::parse_args([input]).expect("parse map alias");
        assert_eq!(cfg.ue_map_path(), want, "{input}");
    }
}

#[test]
fn ark_native_host_executes_bp_singleton_and_flushes_pending_kill() {
    let mut world = World::new();
    let mut physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut mods = ModRuntime::default();
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.sync_bp_host_from_world(&world, "TheIsland", 30.0);

    // Compile a tiny synthetic Blueprint singleton class with `ReceiveBeginPlay` + `ReceiveTick`
    // calling `ark-bp-thunks` native C++ thunks (`IsDedicatedServer`, `K2_DestroyActor`).
    let mut functions = HashMap::new();
    functions.insert(
        "receivebeginplay".to_string(),
        Rc::new(CompiledFunction {
            name: "ReceiveBeginPlay".into(),
            owner_class: "TestSingleton_C".into(),
            function_flags: 0,
            params: vec![],
            locals: vec![],
            memory_size: 2,
            stmts: vec![
                CompiledExpr {
                    token: Opcode::FinalFunction as u8,
                    mem_offset: 0,
                    args: vec![
                        CompiledArg::Sym(SymbolRef::with_owner(
                            "IsDedicatedServer",
                            "KismetSystemLibrary",
                        )),
                        CompiledArg::Exprs(vec![]),
                    ],
                },
                CompiledExpr {
                    token: Opcode::EndOfScript as u8,
                    mem_offset: 1,
                    args: vec![],
                },
            ],
            offset_to_stmt: HashMap::from([(0, 0), (1, 1)]),
        }),
    );
    functions.insert(
        "receivetick".to_string(),
        Rc::new(CompiledFunction {
            name: "ReceiveTick".into(),
            owner_class: "TestSingleton_C".into(),
            function_flags: 0,
            params: vec![],
            locals: vec![],
            memory_size: 2,
            stmts: vec![
                CompiledExpr {
                    token: Opcode::FinalFunction as u8,
                    mem_offset: 0,
                    args: vec![
                        CompiledArg::Sym(SymbolRef::with_owner("K2_DestroyActor", "Actor")),
                        CompiledArg::Exprs(vec![]),
                    ],
                },
                CompiledExpr {
                    token: Opcode::EndOfScript as u8,
                    mem_offset: 1,
                    args: vec![],
                },
            ],
            offset_to_stmt: HashMap::from([(0, 0), (1, 1)]),
        }),
    );
    gp.bp_host.memory.register_class(ClassDef {
        name: "TestSingleton_C".into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    });

    let wid = world.spawn_actor("TestSingleton_C", [0.0; 6]);
    let vm_id = gp.bp_host.memory.spawn_object("TestSingleton_0", "TestSingleton_C");
    gp.bp_host.vm_to_world.insert(vm_id, wid);
    gp.bp_host.world_to_vm.insert(wid, vm_id);
    gp.bp_singletons.push((wid, vm_id, "TestSingleton_C".into()));

    gp.run_bp_singleton_boot(&mut world, &mut physics, &mut mods);
    assert_eq!(gp.bp_boot_calls_ok, 1);
    assert_eq!(gp.bp_boot_calls_err, 0);
    assert!(gp.bp_host.is_valid_object(vm_id));

    gp.bp_tick_costs = Some(Default::default());
    // Tick calls `K2_DestroyActor`, marking pending_kill and reclaiming at end-of-tick flush.
    gp.tick_bp_singletons_live(&mut world, &mut physics, &mut mods, 1.0 / 30.0, &[]);
    assert_eq!(gp.bp_tick_calls_ok, 1);
    let cost = &gp.bp_tick_costs.as_ref().unwrap()["TestSingleton_C"];
    assert_eq!((cost.calls, cost.failed), (1, 0));
    assert!(cost.steps > 0);
    assert!(!gp.bp_host.is_valid_object(vm_id));
    assert!(gp.bp_pending_kill_flushed >= 1);

    // Calling a truly unimplemented thunk records structured `missing_thunk` telemetry.
    gp.bp_host
        .set_active_caller(Some("TestSingleton_C::Test"), Some("/Game/Mods/Test/Test.uasset"));
    let _ = ark_bpvm::VmHost::call_native(
        &mut gp.bp_host,
        None,
        Some("UnknownNativeClass"),
        "TotallyUnimplementedServerThunkXYZ",
        &mut [VmValue::Int(1)],
    );
    gp.bp_host.set_active_caller(None, None);
    let ranked = gp.bp_host.missing_thunks().ranked();
    assert_eq!(ranked.len(), 1);
    assert!(ranked[0].symbol.contains("TotallyUnimplementedServerThunkXYZ"));
}

#[test]
fn bp_receive_tick_skips_stasised_dino_but_ticks_awakened_and_non_dino() {
    use ark_ai::dino_ai::{DinoAIController, DinoHabitat};
    use ark_ai::math::Vec3 as AiVec3;
    use ark_ai::perception::{ActorId as AiActorId, TargetingTeam};
    use crate::gameplay_world::{StasisedDino, wild_dino_ai_config};

    let mut world = World::new();
    let mut physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut mods = ModRuntime::default();
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.sync_bp_host_from_world(&world, "TheIsland", 30.0);

    // `ReceiveTick` destroys its own actor, so a tick execution is observable
    // both as a call count and as the VM object being flushed invalid.
    let mut functions = HashMap::new();
    functions.insert(
        "receivetick".to_string(),
        Rc::new(CompiledFunction {
            name: "ReceiveTick".into(),
            owner_class: "TestDino_C".into(),
            function_flags: 0,
            params: vec![],
            locals: vec![],
            memory_size: 2,
            stmts: vec![
                CompiledExpr {
                    token: Opcode::FinalFunction as u8,
                    mem_offset: 0,
                    args: vec![
                        CompiledArg::Sym(SymbolRef::with_owner("K2_DestroyActor", "Actor")),
                        CompiledArg::Exprs(vec![]),
                    ],
                },
                CompiledExpr {
                    token: Opcode::EndOfScript as u8,
                    mem_offset: 1,
                    args: vec![],
                },
            ],
            offset_to_stmt: HashMap::from([(0, 0), (1, 1)]),
        }),
    );
    gp.bp_host.memory.register_class(ClassDef {
        name: "TestDino_C".into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    });

    // One registered dino pawn held in stasis (stub only, no active AI), plus
    // one registered non-dino singleton actor.
    let dino_wid = world.spawn_actor("TestDino_C", [0.0; 6]);
    let dino_vm = gp.bp_host.memory.spawn_object("TestDino_0", "TestDino_C");
    gp.bp_host.vm_to_world.insert(dino_vm, dino_wid);
    gp.bp_host.world_to_vm.insert(dino_wid, dino_vm);
    gp.bp_singletons.push((dino_wid, dino_vm, "TestDino_C".into()));
    gp.dino_stubs.insert(
        dino_wid,
        StasisedDino {
            pos: [0.0; 3],
            team: TargetingTeam::Wild(0),
            is_tamed: false,
            owner_tribe: None,
            is_herbivore_flee: false,
            habitat: DinoHabitat::Land,
            is_land_walker: true,
            bad_floor_penetrations: 0,
            ground_clearance_z: None,
            stasis_mult: 1.0,
            tick_id: None,
        },
    );
    let other_wid = world.spawn_actor("TestDino_C", [10.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let other_vm = gp.bp_host.memory.spawn_object("TestDino_1", "TestDino_C");
    gp.bp_host.vm_to_world.insert(other_vm, other_wid);
    gp.bp_host.world_to_vm.insert(other_wid, other_vm);
    gp.bp_singletons.push((other_wid, other_vm, "TestDino_C".into()));

    // Engage the stasis system with an unrelated awakened dino.
    let awake_wid = world.spawn_actor("TestDino_C", [20.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    gp.active_dinos.insert(
        awake_wid,
        DinoAIController::new(
            AiActorId(awake_wid.index as u64),
            TargetingTeam::Wild(0),
            AiVec3::new(20.0, 0.0, 0.0),
            wild_dino_ai_config("TestDino_C", false),
            1,
        ),
    );

    gp.tick_bp_singletons_live(&mut world, &mut physics, &mut mods, 1.0 / 30.0, &[]);
    // The non-dino singleton ticked (and destroyed itself); the stasised
    // dino's `ReceiveTick` did not run at all.
    assert_eq!(gp.bp_tick_calls_ok, 1);
    assert!(gp.bp_host.is_valid_object(dino_vm));
    assert!(!gp.bp_host.is_valid_object(other_vm));

    // Once awakened (unstasised), the same dino's `ReceiveTick` runs again.
    gp.active_dinos.insert(
        dino_wid,
        DinoAIController::new(
            AiActorId(dino_wid.index as u64),
            TargetingTeam::Wild(0),
            AiVec3::new(0.0, 0.0, 0.0),
            wild_dino_ai_config("TestDino_C", false),
            1,
        ),
    );
    gp.tick_bp_singletons_live(&mut world, &mut physics, &mut mods, 1.0 / 30.0, &[]);
    assert_eq!(gp.bp_tick_calls_ok, 2);
    assert!(!gp.bp_host.is_valid_object(dino_vm));
}

/// Three loopback ports free for TCP and UDP, below every OS's ephemeral range (Linux 32768-60999,
/// Windows 49152-65535), so no socket bound to port 0 can be handed one before the test binds it.
/// Each process starts at its own offset so parallel suites keep apart too.
fn unclaimable_ports() -> [u16; 3] {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let base = 20_000 + (std::process::id() % 1_000) * 12;
    let mut out = Vec::with_capacity(3);
    while out.len() < 3 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(n < 12_000, "no free loopback port below the ephemeral range");
        let port = (20_000 + (base - 20_000 + n) % 12_000) as u16;
        let free = TcpListener::bind(("127.0.0.1", port)).is_ok() && std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok();
        if free {
            out.push(port);
        }
    }
    [out[0], out[1], out[2]]
}

#[test]
fn standby_gate_go_reloads_delta_and_abort_never_binds_ports() {
    let dir = temp_test_dir("standby");
    let hdir_go = dir.join("hdir-go");
    let hdir_abort = dir.join("hdir-abort");
    let save_dir = dir.join("SavedArks");
    let delta_dir = dir.join("DeltaSave");
    std::fs::create_dir_all(&hdir_go).unwrap();
    std::fs::create_dir_all(&hdir_abort).unwrap();
    std::fs::create_dir_all(&save_dir).unwrap();
    std::fs::create_dir_all(&delta_dir).unwrap();

    // Build initial warm save (1 dino) and fresh delta save (3 dinos + 1 structure + profile + tribe).
    let mut warm_world = World::new();
    warm_world.spawn_actor("Dodo_Character_BP_C", [100.0, 0.0, 50.0, 0.0, 0.0, 0.0]);
    let warm_path = save_dir.join("TheIsland.ark");
    std::fs::write(&warm_path, warm_world.export_save_bytes()).unwrap();

    let mut fresh_world = World::new();
    fresh_world.spawn_actor("Dodo_Character_BP_C", [100.0, 0.0, 50.0, 0.0, 0.0, 0.0]);
    fresh_world.spawn_actor("Rex_Character_BP_C", [500.0, 200.0, 50.0, 0.0, 0.0, 0.0]);
    fresh_world.spawn_actor("Para_Character_BP_C", [900.0, -100.0, 50.0, 0.0, 0.0, 0.0]);
    fresh_world.spawn_actor("StructureBP_MetalFloor_C", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let fresh_path = delta_dir.join("TheIsland.ark");
    std::fs::write(&fresh_path, fresh_world.export_save_bytes()).unwrap();
    let prof = ArkProfile::new_minimal("76561198000000099", 100099, "HandoverPlayer", "HandoverPlayer", Some(777), "TheIsland");
    std::fs::write(delta_dir.join("76561198000000099.arkprofile"), prof.write()).unwrap();
    let tribe = ArkTribe::new_minimal(777, "HandoverTribe", 100099, "HandoverPlayer", "TheIsland");
    std::fs::write(delta_dir.join("777.arktribe"), tribe.write()).unwrap();

    // Ports the standby binds only after `go`, so they are picked now and left free. Picked from
    // port 0 they raced: a parallel test's server bound port 0 and got the same one, and the A2S
    // probe below read that server's steam id (issues #111, #116).
    let [game_port, query_port, rcon_port] = unclaimable_ports();
    let want_steam_id = 90200012345000077u64;

    // 1. Test `go` path: boot standby -> ready -> verify port still free -> signal go -> live!
    let hdir_clone = hdir_go.clone();
    let warm_clone = warm_path.clone();
    let server_thread = std::thread::spawn(move || {
        let launch = LaunchConfig::parse_args([
            "TheIsland?listen",
            &format!("-Port={game_port}"),
            &format!("-QueryPort={query_port}"),
            &format!("-RCONPort={rcon_port}"),
            "-ServerAdminPassword=handoverpw",
            "--bind",
            "127.0.0.1",
            "--save-file",
            warm_clone.to_str().unwrap(),
            "--standby-dir",
            hdir_clone.to_str().unwrap(),
            "--steam-id",
            &want_steam_id.to_string(),
            "--max-ticks",
            "30",
            "--tick-hz",
            "60",
            "--no-physics-submaps",
            // Like every other server test: never Valve's Steam master. Without it, a runner with
            // `/srv/ark/server` (a door runner) loads the real libsteam_api, logs a game
            // server on anonymously, and Valve's library answers A2S on the query port with its
            // own id (0x0140000000000000) instead of this `--steam-id` (issues #1-#3, #8, #10).
            "--no-steam-auth",
        ])
        .unwrap();
        assert!(!crate::boot::steam_master_wanted(&launch), "a test must never register with Valve's Steam master");
        let booted = BootedServer::boot(launch).expect("standby boot + go takeover");
        assert_eq!(booted.hydration.dinos_hydrated, 3);
        assert_eq!(booted.hydration.structures_hydrated, 1);
        assert_eq!(booted.hydration.profiles_loaded, 1);
        assert_eq!(booted.hydration.tribes_loaded, 1);
        booted.run(None).expect("run after takeover")
    });

    let mut coord = StandbyGate::new(&hdir_go);
    let ready = coord.wait_for_ready(Duration::from_secs(5)).expect("standby ready");
    assert_eq!(ready.steam_id, want_steam_id);
    assert!(ready.pid > 0);

    // While parked in standby, the live RCON TCP port MUST still be unbound!
    let probe_bind = TcpListener::bind(("127.0.0.1", rcon_port));
    assert!(probe_bind.is_ok(), "standby bound live port before go!");
    drop(probe_bind);

    coord
        .signal_go(Some(&fresh_path), Some(&delta_dir))
        .expect("signal go");
    let live = coord.wait_for_live(Duration::from_secs(5)).expect("standby live");
    assert_eq!(live.owning_id, want_steam_id);
    assert_eq!(live.objects_loaded, 4);
    assert!(live.resume_ms < 5_000.0);

    // Verify A2S answers with our `OWNINGID` on the live port.
    let a2s_addr = format!("127.0.0.1:{query_port}").parse().unwrap();
    let a2s = query_a2s_owning_id(a2s_addr, Duration::from_secs(2)).expect("A2S probe after go");
    assert_eq!(a2s.owning_id, want_steam_id);

    let summary = server_thread.join().unwrap();
    assert_eq!(summary.verdict, VerdictStatus::Pass);
    assert!(!summary.standby_aborted);
    assert!(summary.standby_swap_ms.is_some());

    // 2. Test `abort` path: standby exits cleanly without binding any ports.
    let hdir_abort_clone = hdir_abort.clone();
    let abort_thread = std::thread::spawn(move || {
        let launch = LaunchConfig::parse_args([
            "TheIsland?listen",
            "-Port=0",
            "-QueryPort=0",
            "-RCONPort=0",
            "--standby-dir",
            hdir_abort_clone.to_str().unwrap(),
            "--no-physics-submaps",
        ])
        .unwrap();
        crate::run_server(launch).expect("standby abort exits cleanly")
    });
    let mut coord_abort = StandbyGate::new(&hdir_abort);
    let _ = coord_abort.wait_for_ready(Duration::from_secs(5)).unwrap();
    coord_abort.signal_abort("unit test rollback").unwrap();
    let abort_summary = abort_thread.join().unwrap();
    assert!(abort_summary.standby_aborted);
    assert_eq!(abort_summary.verdict, VerdictStatus::Pass);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_parity_probe_emits_stage105_jsonl_and_freeze_wild_stops_dinos() {
    let dir = temp_test_dir("parity");
    let save_path = dir.join("TheIsland.ark");

    let mut w = World::new();
    for i in 0..35 {
        let x = (i % 7) as f32 * 500.0;
        let y = (i / 7) as f32 * 500.0;
        w.spawn_actor("Dodo_Character_BP_C", [x, y, 100.0, 0.0, 0.0, 0.0]);
    }
    w.spawn_actor("StructureBP_StoneWall_C", [1000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
    std::fs::write(&save_path, w.export_save_bytes()).unwrap();

    let out_normal = dir.join("parity-normal.jsonl");
    let out_frozen = dir.join("parity-frozen.jsonl");

    let run_one = |out: &PathBuf, freeze: bool, limit: Option<u64>| {
        let mut args = vec![
            "TheIsland?listen".to_string(),
            "-Port=0".into(),
            "-QueryPort=0".into(),
            "-RCONPort=0".into(),
            "--save-file".into(),
            save_path.to_str().unwrap().into(),
            "--parity-out".into(),
            out.to_str().unwrap().into(),
            "--parity-empty".into(),
            "7".into(),
            "--parity-route".into(),
            "15".into(),
            "--parity-seed".into(),
            "7".into(),
            "--tick-hz".into(),
            "10".into(),
            "--no-physics-submaps".into(),
            "--no-sleep".into(),
        ];
        if let Some(n) = limit {
            args.extend(["--max-ticks".to_string(), n.to_string()]);
        }
        args.extend(["--diag-out".to_string(), out.with_extension("diag").display().to_string()]);
        if freeze {
            args.push("--freeze-wild".into());
        }
        let cfg = LaunchConfig::parse_args(args).unwrap();
        crate::run_server(cfg).unwrap()
    };

    let sum_normal = run_one(&out_normal, false, None);
    assert_eq!(sum_normal.verdict, VerdictStatus::Pass);
    assert_eq!(sum_normal.parity_samples, 22);
    assert!(
        sum_normal.parity_near_moving_dino_s >= 300,
        "expected >= 300 near moving dino-s, got {}",
        sum_normal.parity_near_moving_dino_s
    );
    let txt_normal = std::fs::read_to_string(&out_normal).unwrap();
    assert!(txt_normal.contains("\"kind\":\"start\""));
    assert!(txt_normal.contains("\"kind\":\"player\",\"run\":\"ark-server-TheIsland\",\"ok\":true"));
    assert!(txt_normal.contains("\"kind\":\"end\""));

    let diag = std::fs::read_to_string(out_normal.with_extension("diag")).unwrap();
    assert!(diag.contains("ticks=220/220") && diag.contains("blueprint_ms="));
    let partial = dir.join("partial.jsonl");
    assert_eq!(run_one(&partial, false, Some(15)).verdict, VerdictStatus::Fail);
    assert!(std::fs::read_to_string(partial).unwrap().contains("incomplete"));

    let sum_frozen = run_one(&out_frozen, true, None);
    assert_eq!(sum_frozen.verdict, VerdictStatus::Pass);
    assert_eq!(sum_frozen.parity_near_moving_dino_s, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn supplement_indexes_saved_class_names_without_shadowing_installed_packages() {
    let dir = temp_test_dir("supplement-index");
    let content = dir.join("Content");
    let supplement = dir.join("missing");
    for root in [&content, &supplement] {
        std::fs::create_dir_all(root.join("Dinos")).unwrap();
    }
    let actor = "Dinos/Dodo_Character_BP.uasset";
    let status = "Dinos/DinoCharacterStatusComponent_BP_Dodo.uasset";
    std::fs::write(content.join(actor), b"installed").unwrap();
    std::fs::write(supplement.join(actor), b"shadow").unwrap();
    std::fs::write(supplement.join(status), b"missing").unwrap();
    let mut world = World::new();
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [0.0; 6]);
    world.spawn_component(dodo, "DinoCharacterStatusComponent_BP_Dodo_C", "MyCharacterStatusComponent");
    let save = dir.join("world.ark");
    std::fs::write(&save, world.export_save_bytes()).unwrap();
    let mut launch = LaunchConfig::parse_args([
        "TheIsland?listen", "--bind", "127.0.0.1", "--no-steam-auth", "--no-physics-submaps",
        "--save-file", save.to_str().unwrap(),
    ]).unwrap();
    launch.content_dir = Some(content);
    launch.game_port = 0;
    launch.query_port = 0;
    launch.rcon_enabled = false;
    let server = BootedServer::boot_with_cdo_supplement(launch, Some(supplement)).unwrap();
    let index = &server.gameplay.world_cdos.stem_to_vpath;
    assert_eq!(server.mod_runtime.vfs.read_bytes(&index["dodo_character_bp"]).unwrap(), b"installed");
    let path = &index["dinocharacterstatuscomponent_bp_dodo"];
    assert_eq!(server.mod_runtime.vfs.read_bytes(path).unwrap(), b"missing");
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn discover_map_umaps_prioritizes_gen2_persistent_and_pgs_navigation() {
    let dir = temp_test_dir("gen2-vfs");
    let gen2_dir = dir.join("Maps").join("Genesis2");
    std::fs::create_dir_all(&gen2_dir).unwrap();
    for name in [
        "A1_Near_Gardens_2.umap",
        "B1_Near_Gardens_2.umap",
        "Gen2.umap",
        "PGS_Navigation.umap",
    ] {
        std::fs::write(gen2_dir.join(name), b"stub").unwrap();
    }
    let mut vfs = VirtualFs::new();
    vfs.mount_base_dir(&dir).unwrap();

    // Even when `max_submaps = Some(1)` caps regular streaming submaps, both `Gen2.umap`
    // and `PGS_Navigation.umap` are discovered first ahead of regular submaps!
    let found = discover_map_umaps(&vfs, "Gen2", Some(1));
    assert_eq!(found.len(), 3, "expected Gen2 + PGS_Navigation + 1 capped submap, got {found:?}");
    assert!(
        found[0].ends_with("/Gen2.umap") || found[0].ends_with("/PGS_Navigation.umap"),
        "priority nav/persistent maps must come first: {found:?}"
    );
    assert!(found.iter().any(|p| p.ends_with("/Gen2.umap")));
    assert!(found.iter().any(|p| p.ends_with("/PGS_Navigation.umap")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_start_world_waypoints_crates_and_bee_zones_work_end_to_end() {
    use crate::gameplay_world::{
        CRATE_MATINEE_DURATION_SECS, CookedNpcZoneSpec, GameplayWorld, SupplyCrateVolumeSpec,
        crate_matinee_z_offset,
    };
    use crate::physics_bridge::PhysicsWorld;
    use ark_gameplay::ServerRules;

    // 1. CLI parsing for `--parity-start-world` and `--parity-waypoints`.
    let cfg = LaunchConfig::parse_args([
        "TheIsland?listen",
        "--parity-start-world",
        "414043.861",
        "--parity-waypoints",
        "100,200,300;-400,500,-600",
    ])
    .unwrap();
    assert_eq!(cfg.parity_start_world, Some(414043.861));
    assert_eq!(
        cfg.parity_waypoints,
        vec![[100.0, 200.0, 300.0], [-400.0, 500.0, -600.0]]
    );

    // 2. Cooked `InterpDataTest` matinee descent curve starts at +51,516.88 cm and lands at 0 cm.
    assert!((crate_matinee_z_offset(0.0) - 51_516.88).abs() < 1.0);
    let mid_z = crate_matinee_z_offset(CRATE_MATINEE_DURATION_SECS * 0.5);
    assert!(mid_z > 20_000.0 && mid_z < 36_000.0, "unexpected mid_z={mid_z}");
    assert_eq!(crate_matinee_z_offset(CRATE_MATINEE_DURATION_SECS), 0.0);

    // 3. Supply crate volume + BeeZoneManager simulation spawns real actors & descends sky drops.
    let mut world = World::new();
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.init_cooked_world_spawners(
        &world,
        vec![
            SupplyCrateVolumeSpec {
                volume_name: "Cave1SupplyDropsVolume".into(),
                crate_classes: vec!["SupplyCrate_Cave_QualityTier1_C".into()],
                max_num_crates: 1,
                delay_first_min: 1.0,
                delay_first_max: 1.0,
                interval_min: 3600.0,
                interval_max: 3600.0,
                instantaneous: true,
                is_artifact: false,
                spawn_points: vec![[1000.0, 2000.0, 0.0]],
            },
            SupplyCrateVolumeSpec {
                volume_name: "SupplyCrateSpawningVolume_0".into(),
                crate_classes: vec!["SupplyCrate_Level03_C".into()],
                max_num_crates: 1,
                delay_first_min: 5.0,
                delay_first_max: 5.0,
                interval_min: 60.0,
                interval_max: 60.0,
                instantaneous: false,
                is_artifact: false,
                spawn_points: vec![[3000.0, 4000.0, 0.0]],
            },
        ],
        vec![CookedNpcZoneSpec {
            zone_name: "BeeRedwood".into(),
            location: [5000.0, 6000.0, 100.0],
            min_desired_npc: 10,
            increase_interval_min: 30.0,
            increase_interval_max: 30.0,
            is_bee_zone: true,
            spawn_class: "Bee_Queen_Character_BP_C".into(),
        }],
    );

    let mut sky_crate_id = None;
    let mut bee_spawned = 0usize;
    let mut hives_spawned = 0u32;
    for _ in 0..500 {
        let _ = world.tick(0.1);
        let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 0.1);
        for cid in ev.spawned_crates {
            let cls = world.names().resolve(world.objects().class_of(cid).unwrap());
            if cls == "SupplyCrate_Level03_C" {
                sky_crate_id = Some(cid);
            }
        }
        bee_spawned += ev.spawned_dinos.len();
        hives_spawned += ev.spawned_structures;
    }
    let cid = sky_crate_id.expect("sky crate should have spawned");
    let loc = world.objects().location_of(cid).unwrap();
    // After ~45 s of descent from +51,516.88 cm, crate has fallen substantially toward floor_z=0.
    assert!(
        loc[2] < 40_000.0 && loc[2] > 10_000.0,
        "expected descending sky crate Z between 10k and 40k, got {}",
        loc[2]
    );
    assert!(bee_spawned >= 1, "expected BeeRedwood to spawn at least 1 Bee Queen");
    assert_eq!(hives_spawned as usize, bee_spawned, "each Bee Queen spawns 1 BeeHive_C");
}

#[test]
fn net_trace_jsonl_and_stock_post_join_smoke_pass() {
    let dir = temp_test_dir("net-trace");
    let trace_path = dir.join("net-trace.jsonl");
    let launch = LaunchConfig::parse_args([
        "TheIsland?listen",
        "-Port=0",
        "-QueryPort=0",
        "-RCONPort=0",
        "--bind",
        "127.0.0.1",
        "--net-trace",
        trace_path.to_str().unwrap(),
        "--no-steam-auth",
        "--max-ticks",
        "900",
        "--tick-hz",
        "60",
        "--no-physics-submaps",
        "--smoke-client",
    ])
    .expect("parse --net-trace args");
    assert_eq!(launch.net_trace.as_deref(), Some(trace_path.as_path()));
    assert!(launch.no_steam_auth);

    let booted = BootedServer::boot(launch).expect("boot server");
    let summary = booted.run_smoke_test().expect("run smoke client with net-trace");
    assert_eq!(summary.verdict, VerdictStatus::Pass);
    assert_eq!(summary.players_joined_total, 1);
    let smoke = summary.smoke_report.expect("smoke report");
    assert!(smoke.server_move_ack_received);

    let raw = std::fs::read_to_string(&trace_path).expect("read net-trace.jsonl");
    assert!(raw.contains("\"kind\":\"control\""), "missing control trace rows");
    assert!(raw.contains("\"name\":\"NMT_Hello\""), "missing NMT_Hello trace");
    assert!(raw.contains("\"name\":\"NMT_Welcome\""), "missing NMT_Welcome trace");
    assert!(raw.contains("\"name\":\"NMT_Join\""), "missing NMT_Join trace");
    assert!(raw.contains("\"kind\":\"actor_open\""), "missing actor_open trace");
    assert!(raw.contains("\"name\":\"ShooterCharacter\""), "missing ShooterCharacter spawn");
    assert!(raw.contains("\"kind\":\"netguid_export\""), "missing netguid_export trace");
    assert!(raw.contains("\"name\":\"ShooterPlayerController::ClientRestart\""), "missing ClientRestart RPC");
    assert!(raw.contains("\"name\":\"CharacterMovementComponent::ServerMove\""), "missing inbound ServerMove RPC");
    assert!(raw.contains("\"kind\":\"a2s\""), "missing A2S trace rows");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stage_88_32_interactive_gameplay_combat_craft_build_and_full_persistence_rejoin() {
    use crate::gameplay_world::MeleeHarvestOutcome;
    use ark_server_net::netguid::NetworkGuid;

    let dir = temp_test_dir("stage-88-32-persist");
    let save_path = dir.join("TheIsland.ark");
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Create world with a wild Dodo right in front of the player, hydrate, spawn player.
    let mut world = World::new();
    let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [250.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ark_gameplay::ServerRules::default());
    let _hyd = gp.hydrate_from_world(&mut world, 15.0);

    let steam_id = 76561198000088321u64;
    let saved_pos = [1234.5f32, -678.25, 98.0];
    gp.spawn_player_for_connection(
        &mut world,
        1,
        steam_id,
        "IslandSurvivor".into(),
        NetworkGuid(200),
        NetworkGuid(201),
        [0.0, 0.0, 98.0],
    );
    // Stage 149-D: fresh spawns now get only the Specimen Implant (stock parity);
    // this fixture explicitly seeds the dev starter kit it exercises below.
    gp.seed_starter_inventory(1);
    assert!(
        gp.players[&1].inventory.items.len() >= 8,
        "explicitly seeded starter survival inventory"
    );

    // 2. Unlock an engram and craft a Stone Hatchet (consuming Flint/Wood/Thatch).
    // Fresh Level 1 survivors start with 0 EP; grant EP via level-up for this unlock test.
    gp.players.get_mut(&1).unwrap().engram_points_remaining = 24;
    assert!(gp.unlock_engram(1, "PrimalItem_WeaponStoneHatchet_C"));
    assert!(!gp.unlock_engram(1, "PrimalItem_WeaponStoneHatchet_C")); // duplicate rejected
    let craft = gp
        .craft_item_by_class(1, "PrimalItem_WeaponStoneHatchet_C")
        .expect("craft Stone Hatchet from starter resources");
    assert_eq!(craft.crafted_item.class_name, "PrimalItem_WeaponStoneHatchet_C");
    assert!(!craft.consumed_updates.is_empty());

    // 3. Melee combat against the nearby wild Dodo until killed (granting RawMeat + Hide).
    let mut killed = false;
    let mut total_loot = 0usize;
    for _ in 0..10 {
        match gp.perform_melee_or_harvest(&mut world, 1) {
            MeleeHarvestOutcome::HitDino {
                dino_id,
                killed: k,
                loot_added,
                ..
            } => {
                assert_eq!(dino_id, dodo_id);
                total_loot += loot_added.len();
                if k {
                    killed = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(killed, "wild Dodo must die after repeated melee hits");
    assert_eq!(total_loot, 2, "killing wild Dodo must grant RawMeat + Hide");

    // 4. Next swing (no dino in range) harvests beach resources.
    match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => {
            assert_eq!(items_added.len(), 1);
        }
        other => panic!("expected Harvested when no dino in range, got {other:?}"),
    }

    // 5. Move player to `saved_pos` and place a real `Campfire_C` structure nearby.
    gp.players.get_mut(&1).unwrap().movement.location =
        ark_movement::math::Vec3::new(saved_pos[0], saved_pos[1], saved_pos[2]);
    let campfire_item_id = gp.players[&1]
        .inventory
        .items
        .iter()
        .find(|it| it.class_name == "PrimalItemStructure_Campfire_C")
        .map(|it| it.id);
    let placed = gp
        .place_structure(
            &mut world,
            &physics,
            1,
            "Campfire_C",
            [saved_pos[0] + 250.0, saved_pos[1], 10.0],
            [0.0, 45.0, 0.0],
            campfire_item_id,
            false,
        )
        .expect("place Campfire_C");
    assert_eq!(placed.structure_class, "Campfire_C");
    assert_eq!(placed.consumed_item_id, campfire_item_id);

    // 6. Disconnect + persist `.ark` v9 + `.arkprofile` to disk.
    let expected_item_count = gp.players[&1].inventory.items.len();
    gp.despawn_player_for_connection(&mut world, 1);
    let written_profiles = gp.write_profiles_to_dir(&dir).expect("write .arkprofile");
    assert_eq!(written_profiles, 1);
    let save_bytes = world.export_save_bytes();
    std::fs::write(&save_path, &save_bytes).unwrap();

    // 7. Cold reload `.ark` v9 + `.arkprofile` into a brand-new `World` + `GameplayWorld` and rejoin!
    let (mut world2, _) = World::load_save_bytes(&std::fs::read(&save_path).unwrap()).unwrap();
    let mut gp2 = GameplayWorld::new(ark_gameplay::ServerRules::default());
    let (profs, _) = gp2.load_profiles_and_tribes(&dir);
    assert_eq!(profs, 1);
    let hyd2 = gp2.hydrate_from_world(&mut world2, 15.0);
    assert!(
        hyd2.structures_hydrated >= 1,
        "placed Campfire_C must persist in .ark v9 save across restart"
    );

    let restored = gp2
        .find_saved_player(&world2, steam_id)
        .expect("saved player must be found on rejoin");
    assert!((restored.location[0] - saved_pos[0]).abs() < 0.5);
    assert!((restored.location[1] - saved_pos[1]).abs() < 0.5);
    assert!(
        restored
            .unlocked_engrams
            .iter()
            .any(|e| e == "PrimalItem_WeaponStoneHatchet_C"),
        "unlocked engram must persist in .arkprofile"
    );
    assert_eq!(
        restored.items.len(),
        expected_item_count,
        "exact inventory items must persist across save/restart/rejoin"
    );

    gp2.spawn_player_for_connection(
        &mut world2,
        2,
        steam_id,
        "IslandSurvivor".into(),
        NetworkGuid(300),
        NetworkGuid(301),
        [0.0, 0.0, 98.0],
    );
    let p2 = &gp2.players[&2];
    assert!((p2.movement.location.x - saved_pos[0]).abs() < 0.5);
    assert!((p2.movement.location.y - saved_pos[1]).abs() < 0.5);
    assert_eq!(p2.inventory.items.len(), expected_item_count);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multiplayer_tribe_taming_remote_inventory_and_riding_round_trip() {
    use crate::gameplay_world::GameplayWorld;
    use crate::physics_bridge::PhysicsWorld;
    use ark_gameplay::ServerRules;
    use ark_mods_runtime::profiles::ArkTribe;
    use ark_server_net::netguid::NetworkGuid;
    use ark_world::World;

    let dir = std::env::temp_dir().join(format!(
        "openark_mp_tribe_tame_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut world = World::new();
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ServerRules::default());

    let s1 = 76561198000001001u64;
    let s2 = 76561198000001002u64;
    gp.spawn_player_for_connection(
        &mut world,
        1,
        s1,
        "AlphaOne".into(),
        NetworkGuid(100),
        NetworkGuid(101),
        [100.0, 200.0, 98.0],
    );
    gp.spawn_player_for_connection(
        &mut world,
        2,
        s2,
        "BetaTwo".into(),
        NetworkGuid(200),
        NetworkGuid(201),
        [350.0, 200.0, 98.0],
    );

    // 1. Tribe create + member join + `.arktribe` persistence.
    let (tid, tname) = gp
        .create_tribe(&mut world, 1, "OpenARK Pioneers", "TheIsland")
        .expect("tribe creation must succeed");
    assert!(tid >= 1_000_000_000);
    assert_eq!(tname, "OpenARK Pioneers");
    let (tid2, tname2) = gp
        .join_tribe(&mut world, 2, tid)
        .expect("second player must join tribe");
    assert_eq!(tid2, tid);
    assert_eq!(tname2, "OpenARK Pioneers");
    assert_eq!(gp.players[&1].targeting_team, tid);
    assert_eq!(gp.players[&2].targeting_team, tid);

    gp.write_profiles_to_dir(&dir).unwrap();
    let tribe_path = dir.join(format!("{tid}.arktribe"));
    assert!(tribe_path.exists(), ".arktribe must be written to disk");
    let tribe_bytes = std::fs::read(&tribe_path).unwrap();
    let parsed_tribe = ArkTribe::read(&tribe_bytes).expect(".arktribe must parse cleanly");
    assert_eq!(parsed_tribe.tribe_id(), Some(tid));
    assert_eq!(parsed_tribe.tribe_name().as_deref(), Some("OpenARK Pioneers"));
    assert_eq!(parsed_tribe.members_player_names().len(), 2);

    // Stage 149-D: fresh spawns carry only the Specimen Implant; seed the dev kit
    // this fixture's campfire/wood transfer steps need.
    gp.seed_starter_inventory(1);

    // 2. Campfire placement + remote inventory transfer (to & from).
    let placed = gp
        .place_structure(
            &mut world,
            &physics,
            1,
            "Campfire_C",
            [200.0, 200.0, 10.0],
            [0.0; 3],
            None,
            false,
        )
        .expect("campfire placement must succeed");
    let wood_id = gp.players[&1]
        .inventory
        .items
        .iter()
        .find(|it| it.class_name == "PrimalItemResource_Wood_C")
        .unwrap()
        .id;
    let to_out = gp
        .transfer_to_remote_inventory(1, placed.world_id, wood_id, 5)
        .expect("transfer to campfire must succeed");
    assert_eq!(to_out.moved_item.quantity, 5);
    assert_eq!(gp.inventories[&placed.world_id].items.len(), 1);
    let from_out = gp
        .transfer_from_remote_inventory(2, placed.world_id, to_out.moved_item.id, 2)
        .expect("player 2 must transfer from shared campfire");
    assert_eq!(from_out.moved_item.quantity, 2);
    assert_eq!(gp.inventories[&placed.world_id].items[0].quantity, 3);

    // 3. Dino taming + dino inventory transfer + mount + ride step + dismount.
    let tamed = gp
        .tame_dino(&mut world, &physics, 1, None, Some("TribePara"))
        .expect("dino taming must succeed");
    assert_eq!(tamed.targeting_team, tid);
    assert_eq!(tamed.tamed_name, "TribePara");
    assert!(gp.dino_stubs[&tamed.world_id].is_tamed);

    // Stock CanRide: a Para needs its saddle equipped before anyone rides it.
    assert!(
        !gp.mount_dino(&mut world, 2, tamed.world_id, NetworkGuid(999)),
        "mount without an equipped saddle must be refused"
    );
    gp.dino_saddles
        .insert(tamed.world_id, "PrimalItemArmor_ParaSaddle_C".to_string());
    assert!(gp.mount_dino(&mut world, 2, tamed.world_id, NetworkGuid(999)));
    assert_eq!(gp.players[&2].mounted_dino, Some(tamed.world_id));
    let before_loc = world.objects().location_of(tamed.world_id).unwrap();
    let (_, after_loc, _) = gp
        .ride_step(&mut world, &physics, 2, 300.0)
        .expect("ride step must move dino");
    let moved_dist = ((after_loc[0] - before_loc[0]).powi(2)
        + (after_loc[1] - before_loc[1]).powi(2))
    .sqrt();
    assert!(moved_dist > 250.0, "mounted dino must move on ride step");

    let (dismounted_id, _, _) = gp
        .dismount_dino(&mut world, &physics, 2)
        .expect("dismount must succeed");
    assert_eq!(dismounted_id, tamed.world_id);
    assert_eq!(gp.players[&2].mounted_dino, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stock_rotation_rpc_indices_registered_on_movement_component() {
    use ark_server_net::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, stock_rpc_indices};
    let cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
    for (name, idx) in [
        ("ServerMoveDualOnlyRotation", stock_rpc_indices::SERVER_MOVE_DUAL_ONLY_ROTATION),
        ("ServerMoveDualWithRotation", stock_rpc_indices::SERVER_MOVE_DUAL_WITH_ROTATION),
        ("ServerMoveOldWithRotation", stock_rpc_indices::SERVER_MOVE_OLD_WITH_ROTATION),
        ("ServerMoveOnlyRotation", stock_rpc_indices::SERVER_MOVE_ONLY_ROTATION),
        ("ServerMoveWithRotation", stock_rpc_indices::SERVER_MOVE_WITH_ROTATION),
    ] {
        assert_eq!(cache.index_of(name), Some(idx), "{name}");
    }
    assert_eq!(stock_rpc_indices::SERVER_MOVE_DUAL_ONLY_ROTATION, 10);
    assert_eq!(stock_rpc_indices::SERVER_MOVE_DUAL_WITH_ROTATION, 11);
    assert_eq!(stock_rpc_indices::SERVER_MOVE_OLD_WITH_ROTATION, 13);
    assert_eq!(stock_rpc_indices::SERVER_MOVE_ONLY_ROTATION, 14);
    assert_eq!(stock_rpc_indices::SERVER_MOVE_WITH_ROTATION, 15);

    // Mounted dinos inherit `APrimalCharacter::ServerSetRunning` (121) alongside `ServerClearRider` (214).
    let (_, dino_cache) = crate::net_bridge::build_dino_net_class();
    assert_eq!(dino_cache.index_of("ServerSetRunning"), Some(stock_rpc_indices::CHAR_SERVER_SET_RUNNING));
    assert_eq!(dino_cache.index_of("ServerClearRider"), Some(stock_rpc_indices::DINO_SERVER_CLEAR_RIDER));
}

#[test]
fn placement_validation_rejects_enemy_radius_and_unsupported_wall_without_consuming_item() {
    use ark_gameplay::structures::{Structure, StructureMaterial};
    use ark_gameplay::Vec3 as GpVec3;
    use ark_server_net::netguid::NetworkGuid;

    let mut world = World::new();
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.spawn_player_for_connection(
        &mut world,
        1,
        4242,
        "Builder".into(),
        NetworkGuid(100),
        NetworkGuid(101),
        [0.0, 0.0, 98.0],
    );
    // Seed a wall item + a foundation item so consumption is observable.
    gp.seed_starter_inventory(1);
    let wall_item = gp.make_item(987_001, "PrimalItemStructure_Wall_Wood_C", 1);
    let wall_item_id = wall_item.id;
    gp.players.get_mut(&1).unwrap().inventory.items.push(wall_item);

    // Enemy foundation 1000 cm away (team 999 != builder solo team).
    let enemy_oid = world.spawn_actor("Foundation_C", [1000.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let mut enemy = Structure::new(
        77,
        "Foundation_C",
        StructureMaterial::Wood,
        GpVec3::new(1000.0, 0.0, 0.0),
        999,
        999,
        5000.0,
        true,
        0.0,
    );
    enemy.requires_foundation_support = false;
    gp.structures.insert(enemy_oid, enemy);

    // Foundation inside the enemy prevention radius: refused, nothing consumed.
    let placed = gp.place_structure(
        &mut world,
        &physics,
        1,
        "Foundation_Wood_C",
        [900.0, 0.0, 10.0],
        [0.0; 3],
        None,
        false,
    );
    assert!(placed.is_none(), "enemy-radius foundation placement must be refused");

    // Unsupported wall (no friendly foundation within 600 cm): refused and the
    // wall item is NOT consumed.
    let placed = gp.place_structure(
        &mut world,
        &physics,
        1,
        "Wall_Wood_C",
        [20_000.0, 0.0, 10.0],
        [0.0; 3],
        Some(wall_item_id),
        false,
    );
    assert!(placed.is_none(), "unsupported wall placement must be refused");
    assert!(
        gp.players[&1].inventory.items.iter().any(|it| it.id == wall_item_id),
        "refused placement must not consume the structure item"
    );

    // Standalone campfire needs no foundation support: still places.
    let placed = gp.place_structure(
        &mut world,
        &physics,
        1,
        "Campfire_C",
        [30_000.0, 0.0, 10.0],
        [0.0; 3],
        None,
        false,
    );
    assert!(placed.is_some(), "standalone campfire must place without a foundation");
    // Placer identity is stamped (was hardcoded 0).
    let rec = gp.structures.get(&placed.unwrap().world_id).unwrap();
    assert_eq!(rec.original_placer_player_id, 4242);
}

#[test]
fn structure_decay_pass_destroys_overdue_and_refreshes_nearby() {
    use ark_gameplay::structures::{Structure, StructureMaterial};
    use ark_gameplay::Vec3 as GpVec3;
    use ark_server_net::netguid::NetworkGuid;

    let mut rules = ServerRules::default();
    rules.server_pve = true;
    let mut world = World::new();
    let mut gp = GameplayWorld::new(rules);
    let now = world.clock().world_time_seconds();
    gp.spawn_player_for_connection(
        &mut world,
        1,
        777,
        "Owner".into(),
        NetworkGuid(100),
        NetworkGuid(101),
        [0.0, 0.0, 98.0],
    );
    let team = gp.players[&1].targeting_team;

    // Overdue wood foundation far from the player: destroyed by the pass.
    let old_oid = world.spawn_actor("Foundation_Wood_C", [500_000.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let mut old = Structure::new(
        501,
        "Foundation_Wood_C",
        StructureMaterial::Wood,
        GpVec3::new(500_000.0, 0.0, 0.0),
        team,
        777,
        5000.0,
        true,
        now - 900_000.0,
    );
    old.last_in_ally_range_time = now - 900_000.0; // wood period = 8d = 691200 s
    gp.structures.insert(old_oid, old);

    // Equally overdue foundation next to the player: refreshed, survives.
    let near_oid = world.spawn_actor("Foundation_Wood_C", [100.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let mut near = Structure::new(
        502,
        "Foundation_Wood_C",
        StructureMaterial::Wood,
        GpVec3::new(100.0, 0.0, 0.0),
        team,
        777,
        5000.0,
        true,
        now - 900_000.0,
    );
    near.last_in_ally_range_time = now - 900_000.0;
    gp.structures.insert(near_oid, near);

    gp.run_structure_decay_pass(&mut world);
    assert!(!gp.structures.contains_key(&old_oid), "overdue far foundation must decay-destroy");
    assert!(!world.objects().is_active(old_oid), "decayed foundation actor must be destroyed in World");
    assert!(gp.structures.contains_key(&near_oid), "ally-near foundation must refresh and survive");
    assert_eq!(gp.structures[&near_oid].last_in_ally_range_time, now);
}
