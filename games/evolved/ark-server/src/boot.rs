//! Structured 8-phase boot orchestrator for `ark-server`.
//!
//! Emits `ark-server-diag/v1` JSONL phase timings, `/proc/self/status` `VmRSS` snapshots,
//! save fidelity checks, and ranked unhandled symbol diagnostics at every stage:
//! 1. `mount_vfs` — mounts base `ShooterGame/Content` + `SeekFreeContent` + ordered `-ActiveMods`
//! 2. `load_config` — parses `GameUserSettings.ini` + `Game.ini` + `Engine.ini` + CLI overrides
//! 3. `stack_pgd` — stacks base + mod `PrimalGameData` remaps & builds O(1) `EngramOverrideIndex`
//! 4. `load_save_world` — loads `.ark` v9 world save + `.arkprofile`/`.arktribe` into `ark-world`
//! 5. `hydrate_gameplay` — hydrates `ark-gameplay` + `ark-ai` + `ark-world` tick/timer registrations
//! 6. `load_physics_nav` — extracts cooked `.umap` PhysX collision/heightfields + Recast navmesh
//! 7. `bind_bpvm` — loads mod/singleton Blueprint bytecode into `ark-bpvm` + thunk census
//! 8. `bind_network` — binds real UDP game port, UDP A2S query port, and TCP Source RCON port

use ark_ai::navmesh::{DtNavMeshParams, NavMesh};
use ark_bp_thunks::{evaluate_census_coverage, is_supported_thunk};
use ark_handover::gate::{
    GateDecision, HandoverEngine, LiveReceipt, ReadyReceipt, StandbyGate, StandbyMode,
    StandbyRequest, WireFormat,
};
use ark_handover::now_unix_ms;
use ark_handover::parity_probe::{
    DINO_FLAG_CARNIVORE, DINO_FLAG_DEATH_LOOT, DINO_FLAG_FLYER, DINO_FLAG_UNDERGROUND,
    DINO_FLAG_WATER, META_DRAG_WEIGHT_PREFIX, META_FLAGS_PREFIX, META_LEVEL_STRUCTURES,
    META_SPEED_PREFIX,
};
use ark_mods_runtime::ModRuntime;
use ark_mods_runtime::ini::{EngramOverrideIndex, ServerConfig};
use ark_mods_runtime::pgd::PrimalGameDataStack;
use ark_mods_runtime::vfs::{VfsLayer, VfsSource, VirtualFs};
use ark_native_diag::boot_diag::{PhaseStatus, SaveDiffEvent, Severity, UnhandledKind};
use ark_native_diag::thunk_census::CensusBuilder;
use ark_package::Package;
use ark_package::props::{RF_CLASS_DEFAULT_OBJECT, Value as PkgValue};
use ark_physics::geometry::{GeometryStore, ShapeId};
use ark_physics::math::Transform as PhysTransform;
use ark_physics::package::extract_package_collision;
use ark_physics::scene::StaticSceneBuilder;
use ark_world::World;
use ark_world::store::ObjectKind;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ark_server_net::a2s::{ARK_A2S_BUILD_VERSION, A2sState};
use ark_server_net::bitstream::Guid;
use ark_server_net::steam_master::{SteamMasterHandle, ensure_loader_path_reexec, find_libsteam_api};

use crate::cli::LaunchConfig;
use crate::diag::{DiagRecorder, sample_os_memory};
use crate::gameplay_world::{
    CookedNpcZoneSpec, GameplayWorld, HydrationReport, SupplyCrateVolumeSpec,
};
use crate::net_bridge::NetworkRuntime;
use crate::physics_bridge::{
    DEFAULT_MAX_NAVMESH_TILES, PhysicsWorld, discover_map_umaps, load_navmesh_from_umap_bytes,
    map_content_prefixes,
};

pub const SERVER_VERSION: &str = "0.1.0-native-ase";
const BASE_PGD_VPATH: &str = "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP";
const MAX_BP_LINKED_PACKAGES: usize = 1024;

/// Fully booted native ASE dedicated server ready for the 30 Hz simulation loop.
pub struct BootedServer {
    pub launch: LaunchConfig,
    pub mod_runtime: ModRuntime,
    pub engram_index: EngramOverrideIndex,
    pub world: World,
    pub gameplay: GameplayWorld,
    pub physics: PhysicsWorld,
    pub network: Option<NetworkRuntime>,
    pub diag: DiagRecorder,
    pub hydration: HydrationReport,
    pub effective_rcon_password: String,
    pub effective_server_password: Option<String>,
    pub source_save_path: Option<PathBuf>,
    pub source_save_bytes_len: usize,
    pub cold_boot_ms: f64,
    pub steam_id: u64,
    pub standby_aborted: bool,
    pub standby_swap_ms: Option<f64>,
    pub bp_classes_loaded: usize,
    pub bp_functions_loaded: usize,
    pub bp_static_missing_thunks: usize,
    pub bp_static_covered_pct: f64,
    /// Cooked `APlayerStart` / `AShooterPlayerStart` world locations extracted from map `.umap`s.
    pub player_starts: Vec<[f32; 3]>,
}

impl BootedServer {
    /// Executes the full 8-phase structured server boot sequence (with optional `--standby-dir` gate
    /// parking between Phase 7 and Phase 8 so live ports are bound only after `go`).
    pub fn boot(launch: LaunchConfig) -> Result<Self, String> {
        Self::boot_with_cdo_supplement(launch, None)
    }

    /// Additional cooked base packages for an incomplete streamed install.
    /// Use the same class resolution during hydration and network encoding.
    pub fn boot_with_cdo_supplement(mut launch: LaunchConfig, supplement: Option<PathBuf>) -> Result<Self, String> {
        let boot_started = Instant::now();
        let build_sha = option_env!("OPENARK_BUILD_SHA").unwrap_or("dev");

        // Stage 139B: `libsteam_api.so` internally dlopens bare `steamclient.so`, which glibc
        // resolves from the startup-cached `LD_LIBRARY_PATH` (runtime `setenv` has no effect —
        // measured on build-box) or a transitive `DT_RPATH` (stock `ShooterGameServer`'s
        // `${ORIGIN}` trick, which our binary lacks). Re-exec once, before anything is opened
        // (and long before the standby gate), with the library dir prepended. No-op unless
        // Steam master registration is wanted (see `steam_master_wanted`).
        if steam_master_wanted(&launch)
            && let Some(lib) = find_libsteam_api(launch.content_dir.as_deref()) {
                let _ = ensure_loader_path_reexec(&lib);
            }

        // When `--standby-dir` is set, read optional `standby.req`/`request` overrides before Phase 1.
        let standby_req = if let Some(ref hdir) = launch.standby_dir {
            let req = StandbyRequest::load_from_dir_and_env(hdir)?;
            if req.port > 0 && launch.game_port == 7777 {
                launch.game_port = req.port;
            }
            if req.query_port > 0 && launch.query_port == 27015 {
                launch.query_port = req.query_port;
            }
            if let Some(rp) = req.rcon_port
                && launch.rcon_port == 32330
            {
                launch.rcon_port = rp;
            }
            if launch.active_mods.is_empty() && !req.active_mods.is_empty() {
                launch.active_mods = req.active_mods.clone();
            }
            if launch.steam_id.is_none() && req.requested_steam_id.is_some() {
                launch.steam_id = req.requested_steam_id;
            }
            if launch.save_file.is_none() && req.mode != StandbyMode::LoadWorld {
                launch.save_file = req.warm_save.clone().or_else(|| req.full_save.clone());
            }
            Some(req)
        } else {
            None
        };

        let steam_id = launch.steam_id.unwrap_or_else(generate_unique_steam_id);
        let mut diag = DiagRecorder::new(&launch.map_name, SERVER_VERSION, build_sha, launch.tick_hz);

        // ------------------------------------------------------------------
        // Phase 1: Mount VFS (base Content + SeekFreeContent + -ActiveMods)
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let mut vfs = VirtualFs::new();
        let mut base_files = 0usize;
        let mut seek_files = 0usize;
        let mut mounted_mod_count = 0usize;
        let mut vfs_status = PhaseStatus::Ok;
        let mut vfs_notes: Vec<String> = Vec::new();

        // First peek at INI config if CLI didn't specify `-ActiveMods=` so we mount INI mods too.
        let pre_config = load_ini_bundle(&launch);
        if launch.active_mods.is_empty() && !pre_config.user_settings.active_mods.is_empty() {
            launch.active_mods = pre_config.user_settings.active_mods.clone();
        }

        if let Some(content_dir) = &launch.content_dir {
            match vfs.mount_base_dir(content_dir) {
                Ok(n) => base_files = n,
                Err(e) => {
                    vfs_status = PhaseStatus::Warn;
                    vfs_notes.push(format!("base_content: {e}"));
                }
            }
            // A disk search root alone only resolves explicit /Game paths.
            // Saved actors and status components start with a short class
            // name, so their missing packages must enter the VFS index too.
            // Equal-priority mounts keep the installed package first.
            if let Some(root) = &supplement {
                base_files += vfs.mount_base_dir(root)?;
            }
            // Official DLC maps located under `ShooterGame/Content/Mods/<MapDir>` (e.g. Ragnarok,
            // TheCenter, Valguero, CrystalIsles, LostIsland, FjordurOfficial) are skipped by
            // `mount_base_dir` so Workshop mods stay isolated; mount the active map's own DLC dir.
            base_files += mount_dlc_map_dir(&mut vfs, content_dir, &launch.map_name);
            if let Some(shooter_game) = content_dir.parent() {
                let seek_free = shooter_game.join("SeekFreeContent");
                if seek_free.is_dir()
                    && let Ok(n) = vfs.mount_seek_free_dir(&seek_free)
                {
                    seek_files = n;
                }
            }
            if !launch.active_mods.is_empty() {
                let mods_dir = content_dir.join("Mods");
                match vfs.mount_mods_dir(&mods_dir, &launch.active_mods) {
                    Ok(ms) => mounted_mod_count = ms.len(),
                    Err(e) => {
                        vfs_status = PhaseStatus::Warn;
                        vfs_notes.push(format!("mods: {e}"));
                    }
                }
            }
        } else {
            vfs_notes.push("no --content-dir specified (headless/synthetic mode)".into());
        }

        let vfs_stats = vfs.stats();
        let vfs_detail = format!(
            "base={base_files} seek_free={seek_files} mods={mounted_mod_count} total_entries={} shadowed={}{}",
            vfs_stats.total_entries,
            vfs_stats.shadowed_paths,
            if vfs_notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", vfs_notes.join("; "))
            }
        );
        diag.record_phase(
            "mount_vfs",
            vfs_status,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(vfs_detail),
            Some(vfs_stats.estimated_heap_bytes as f64 / (1024.0 * 1024.0)),
            None,
        );

        // ------------------------------------------------------------------
        // Phase 2: Load & merge INI configuration
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let mut config = pre_config;
        if !launch.active_mods.is_empty() {
            config.user_settings.active_mods = launch.active_mods.clone();
        }
        if let Some(ref sn) = launch.session_name {
            config.user_settings.session_name = sn.clone();
        }
        if let Some(ref pw) = launch.server_password {
            config.user_settings.server_password = pw.clone();
        }
        if let Some(ref apw) = launch.server_admin_password {
            config.user_settings.server_admin_password = apw.clone();
        }
        if let Some(mp) = launch.max_players {
            config.user_settings.max_players = mp;
        }
        if config.user_settings.session_name.is_empty() {
            config.user_settings.session_name = format!("OpenARK Native {}", launch.map_name);
        }

        let effective_rcon_password = if !config.user_settings.server_admin_password.is_empty() {
            config.user_settings.server_admin_password.clone()
        } else {
            "openark-native-rcon".to_string()
        };
        let effective_server_password = (!config.user_settings.server_password.is_empty())
            .then(|| config.user_settings.server_password.clone());

        let cfg_status = if config.game.parse_warnings.is_empty() {
            PhaseStatus::Ok
        } else {
            PhaseStatus::Warn
        };
        let cfg_detail = format!(
            "session='{}' max_players={} pve={} mods={} engram_overrides={} npc_replacements={} xp={:.2}x tame={:.2}x harvest={:.2}x warnings={}",
            config.user_settings.session_name,
            config.user_settings.max_players,
            config.user_settings.server_pve,
            config.user_settings.active_mods.len(),
            config.game.override_engram_entries.len(),
            config.game.npc_replacements.len(),
            config.user_settings.xp_multiplier,
            config.user_settings.taming_speed_multiplier,
            config.user_settings.harvest_amount_multiplier,
            config.game.parse_warnings.len(),
        );
        diag.record_phase(
            "load_config",
            cfg_status,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(cfg_detail),
            Some(config.estimated_heap_bytes() as f64 / (1024.0 * 1024.0)),
            None,
        );

        // ------------------------------------------------------------------
        // Phase 3: Stack PrimalGameData layers & build O(1) EngramOverrideIndex
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let (pgd, pgd_status, pgd_err) = if vfs.is_empty() {
            (PrimalGameDataStack::new(), PhaseStatus::Ok, None)
        } else {
            match PrimalGameDataStack::load_from_vfs(&vfs, Some(BASE_PGD_VPATH)) {
                Ok(stack) => (stack, PhaseStatus::Ok, None),
                Err(e) => (PrimalGameDataStack::new(), PhaseStatus::Warn, Some(e)),
            }
        };
        let pgd_stats = pgd.stats();
        let mut mod_runtime = ModRuntime::new(vfs, config, pgd);
        let engram_index = mod_runtime.build_engram_index();
        let pgd_detail = format!(
            "layers={} engrams={} removed={} items={} extra_structs={} singletons={} remaps(item={},npc={},engram={},spawn={}){}",
            pgd_stats.layers_loaded,
            pgd_stats.total_engrams,
            pgd_stats.removed_engrams,
            pgd_stats.master_items,
            pgd_stats.extra_structures,
            pgd_stats.world_singletons,
            pgd_stats.item_remaps,
            pgd_stats.npc_remaps,
            pgd_stats.engram_remaps,
            pgd_stats.spawn_entry_remaps,
            pgd_err
                .as_deref()
                .map(|e| format!(" warn={e}"))
                .unwrap_or_default(),
        );
        diag.record_phase(
            "stack_pgd",
            pgd_status,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(pgd_detail),
            Some(mod_runtime.estimated_heap_bytes() as f64 / (1024.0 * 1024.0)),
            None,
        );

        // ------------------------------------------------------------------
        // Phase 4: Load `.ark` v9 world save + `.arkprofile` / `.arktribe`
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let rules = GameplayWorld::rules_from_config(&mod_runtime.config);
        let mut gameplay = GameplayWorld::new(rules);

        let source_save_path = launch.resolved_save_file();
        let mut source_save_bytes_len = 0usize;
        let (mut world, save_detail, save_verify_ev) = if let Some(ref save_path) = source_save_path {
            let raw_bytes = std::fs::read(save_path)
                .map_err(|e| format!("read save {}: {e}", save_path.display()))?;
            source_save_bytes_len = raw_bytes.len();
            let (world, stats) = World::load_save_bytes(&raw_bytes)
                .map_err(|e| format!("parse save {}: {e}", save_path.display()))?;
            // Verify byte-identical `.ark` v9 round-trip right after load before any ticks mutate state.
            // Fast path: when raw bytes match exactly, skip allocating two extra `ark_save::Save` DOMs.
            let verify_t0 = Instant::now();
            let exported = world.export_save_bytes();
            let sd = if raw_bytes == exported {
                SaveDiffEvent {
                    save_path: save_path.display().to_string(),
                    bytes_checked: raw_bytes.len() as u64,
                    byte_identical: true,
                    objects_checked: stats.objects_loaded as u64,
                    diff_count: 0,
                    first_diff_offset: None,
                    duration_ms: verify_t0.elapsed().as_secs_f64() * 1_000.0,
                    detail: None,
                }
            } else {
                SaveDiffEvent::from_save_bytes(
                    save_path.display().to_string(),
                    &raw_bytes,
                    &exported,
                )?
            };
            let detail = format!(
                "path={} bytes={} objs={} links={} game_time={:.1}s byte_identical={}",
                save_path.display(),
                raw_bytes.len(),
                stats.objects_loaded,
                stats.hierarchy_links,
                world.clock().world_time_seconds(),
                sd.byte_identical,
            );
            (world, detail, Some(sd))
        } else {
            let w = World::new();
            (w, "fresh empty world (no .ark save file)".to_string(), None)
        };

        let (profiles_loaded, tribes_loaded) = match launch.resolved_save_dir() {
            Some(ref dir) => gameplay.load_profiles_and_tribes(dir),
            None => (0, 0),
        };
        let world_mem = world.memory_breakdown();
        let full_save_detail = format!(
            "{save_detail} profiles={profiles_loaded} tribes={tribes_loaded} struct_mem={:.2}MiB",
            world_mem.total_mib()
        );
        diag.record_phase(
            "load_save_world",
            PhaseStatus::Ok,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(full_save_detail),
            Some(world_mem.total_mib()),
            Some(world.objects().len() as u64),
        );
        if let Some(sd) = save_verify_ev {
            diag.record_save_diff(sd);
        }

        // ------------------------------------------------------------------
        // Phase 5: Hydrate `ark-gameplay` + `ark-ai` + tick/timer graph
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        // Spawners read only mounted map packages. Keep gameplay and its
        // thread-local CDO registry on the boot thread, and join before init.
        let (reclassified_objs, stasis_mults_loaded, stem_to_vpath, mut class_info_cache,
             mut hydration, (cooked_crate_vols, cooked_npc_zones)) = std::thread::scope(|scope| {
            let spawners = (!mod_runtime.vfs.is_empty()).then(|| {
                scope.spawn(|| extract_cooked_world_spawners(&mod_runtime.vfs, &launch.map_name))
            });
            let (reclassified_objs, stasis_mults_loaded, stem_to_vpath, class_info_cache) =
                if !mod_runtime.vfs.is_empty() {
                    resolve_cooked_world_classes_and_stasis(&mod_runtime.vfs, &mut world, &mut gameplay)
                } else {
                    (0, 0, HashMap::new(), HashMap::new())
                };
            // Stage 150-A / 151: register lazy cooked-CDO caches (item weights/recipes/durability,
            // engram costs, species stats/water flags, harvest tables) BEFORE `hydrate_from_world`
            // so hydrated wild dinos and saved items resolve real cooked CDOs from the start.
            {
                let content_roots: Vec<PathBuf> = launch
                    .content_dir
                    .clone()
                    .into_iter()
                    .chain(supplement.iter().cloned())
                    .collect();
                let mod_roots: Vec<PathBuf> = launch
                    .content_dir
                    .as_ref()
                    .map(|content| {
                        launch
                            .active_mods
                            .iter()
                            .map(|id| content.join("Mods").join(id.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                gameplay.set_cdo_context(content_roots, mod_roots, stem_to_vpath.clone());
                gameplay.set_item_remaps(mod_runtime.pgd.item_remaps().clone());
            }
            let report = gameplay.hydrate_from_world(
                &mut world,
                mod_runtime.config.user_settings.auto_save_period_minutes,
            );
            let spawns = spawners.map(|job| job.join().expect("map spawners")).unwrap_or_default();
            (reclassified_objs, stasis_mults_loaded, stem_to_vpath, class_info_cache, report, spawns)
        });
        let crate_vol_count = cooked_crate_vols.len();
        let npc_zone_count = cooked_npc_zones.len();
        gameplay.init_cooked_world_spawners(&world, cooked_crate_vols, cooked_npc_zones);
        let map_package = launch.ue_map_path();
        if let Some(entry) = mod_runtime.vfs.resolve(&format!("{map_package}.umap")) {
            let day_cycle = match &entry.source {
                VfsSource::Disk(path) => std::fs::File::open(path).ok().and_then(|mut file| {
                    ark_package::level::day_cycle_track(&mut file, &map_package)
                }),
                VfsSource::Memory(bytes) => ark_package::level::day_cycle_track(
                    &mut std::io::Cursor::new(bytes.as_ref()),
                    &map_package,
                ),
            };
            if let Some(track) = day_cycle {
                gameplay.load_day_cycle_track(track, &world, &map_package, source_save_path.is_some());
            }
        }
        for (cls, &cnt) in &hydration.unhandled_classes {
            diag.record_unhandled(
                UnhandledKind::Class,
                cls.clone(),
                cnt,
                None,
                Some("hydrate_gameplay".into()),
                Severity::Warn,
            );
        }
        let hyd_detail = format!(
            "objs={} dinos={}(tamed={},wild={}) structs={} items={} statuses={} invs={} spawners={} crate_vols={} npc_zones={} stasis_cdo={} reclass={} ticks={} timers={} unknown_classes={}",
            hydration.total_world_objects,
            hydration.dinos_hydrated,
            hydration.tamed_dinos,
            hydration.wild_dinos,
            hydration.structures_hydrated,
            hydration.items_hydrated,
            hydration.status_components_hydrated,
            hydration.inventories_hydrated,
            hydration.spawners_hydrated,
            crate_vol_count,
            npc_zone_count,
            stasis_mults_loaded,
            reclassified_objs,
            hydration.tick_functions_registered,
            hydration.timers_scheduled,
            hydration.unhandled_classes.len(),
        );
        diag.record_phase(
            "hydrate_gameplay",
            PhaseStatus::Ok,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(hyd_detail),
            Some(world.memory_breakdown().total_mib()),
            Some(world.objects().len() as u64),
        );

        // ------------------------------------------------------------------
        // Phase 6: Load cooked map collision / heightfields & Recast navmesh
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let max_nav_tiles = launch.navmesh_max_tiles.unwrap_or(DEFAULT_MAX_NAVMESH_TILES);
        let mut level_struct_counts: HashMap<String, usize> = HashMap::new();
        let mut player_starts: Vec<[f32; 3]> = Vec::new();
        let mut foliage_instances: Vec<(String, [f32; 3])> = Vec::new();
        let mut umap_foliage_bindings: Vec<crate::foliage_visibility::UmapFoliageActorBinding> =
            Vec::new();
        let (mut physics, phys_cache_label) = if launch.no_physics_submaps || mod_runtime.vfs.is_empty() {
            (PhysicsWorld::empty_with_fallback_floor(0.0), "disabled".to_string())
        } else {
            load_map_physics_and_navmesh(
                &mod_runtime.vfs,
                &launch.map_name,
                launch.physics_max_submaps,
                max_nav_tiles,
                &stem_to_vpath,
                &mut class_info_cache,
                &mut level_struct_counts,
                &mut player_starts,
                &mut foliage_instances,
                &mut umap_foliage_bindings,
                launch.resolved_save_dir().as_deref(),
            )
        };
        // Stage 150-A: cooked harvestable foliage index for melee/`E` gathering.
        let foliage_node_count = foliage_instances.len();
        gameplay.set_foliage_instances(foliage_instances);
        let unsaved_level_structures =
            compute_unsaved_level_structures(&world, &level_struct_counts);
        if unsaved_level_structures > 0 {
            gameplay
                .stasis_range_multipliers
                .insert(META_LEVEL_STRUCTURES.into(), unsaved_level_structures as f32);
        }
        let phys_stats = physics.scene.memory_stats();
        let phys_detail = format!(
            "submaps={} bodies={} bvh_nodes={} heightfields={} body_setups={} static_meshes={} isms={} foliage_nodes={} level_structs={} nav_tiles={} nav_indexed={} nav_polys={} static={:.2}MiB geom={:.2}MiB bytes_per_body={:.1}",
            physics.submaps_scanned,
            phys_stats.body_count,
            phys_stats.bvh_node_count,
            physics.heightfields_loaded,
            physics.body_setups_loaded,
            physics.static_meshes_loaded,
            physics.instanced_meshes_loaded,
            foliage_node_count,
            unsaved_level_structures,
            physics.navmesh_tiles_loaded,
            physics.navmesh_tiles_indexed,
            physics.navmesh.total_polys(),
            phys_stats.static_scene_bytes as f64 / (1024.0 * 1024.0),
            phys_stats.shared_geometry_bytes as f64 / (1024.0 * 1024.0),
            phys_stats.bytes_per_body,
        );
        let phys_detail = format!("{phys_detail} cache={phys_cache_label}");
        diag.record_phase(
            "load_physics_nav",
            PhaseStatus::Ok,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(phys_detail),
            Some(physics.estimated_heap_bytes() as f64 / (1024.0 * 1024.0)),
            None,
        );

        // ------------------------------------------------------------------
        // Phase 7: Bind `ark-bp-thunks` (`ArkNativeHost`) + cross-package BP linking
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        gameplay.sync_bp_host_from_world(&world, &launch.map_name, launch.tick_hz);
        let bp_stats = bind_bpvm_from_runtime(
            &mut mod_runtime,
            &mut world,
            &mut gameplay,
            &mut physics,
            &mut diag,
            &stem_to_vpath,
        );
        let bp_classes_loaded = bp_stats.classes_loaded;
        let bp_functions_loaded = bp_stats.functions_loaded;
        let bp_static_missing_thunks = bp_stats.static_missing_thunks;
        let bp_static_covered_pct = bp_stats.static_covered_pct;
        gameplay.bp_static_missing_thunks = bp_static_missing_thunks;
        gameplay.bp_static_covered_pct = bp_static_covered_pct;

        let bp_detail = format!(
            "packages={} classes={} functions={} bound_actors={} singletons={} boot_ok={} boot_err={} static_cov={:.2}% missing_static={} runtime_missing={}",
            bp_stats.pkgs_loaded,
            bp_classes_loaded,
            bp_functions_loaded,
            bp_stats.bound_actors,
            gameplay.bp_singletons.len(),
            gameplay.bp_boot_calls_ok,
            gameplay.bp_boot_calls_err,
            bp_static_covered_pct,
            bp_static_missing_thunks,
            gameplay.bp_host.missing_thunks().unique_count(),
        );
        diag.record_phase(
            "bind_bpvm",
            PhaseStatus::Ok,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(bp_detail),
            None,
            None,
        );

        // ------------------------------------------------------------------
        // Standby Gate (`--standby-dir`): park before binding live ports!
        // ------------------------------------------------------------------
        let mut standby_gate: Option<StandbyGate> = None;
        let mut swap_started: Option<Instant> = None;
        let mut standby_swap_ms: Option<f64> = None;
        if let Some(ref hdir) = launch.standby_dir {
            let mut gate = StandbyGate::new(hdir).with_format(WireFormat::Json);
            let mode = standby_req
                .as_ref()
                .map(|r| r.mode)
                .unwrap_or(StandbyMode::Tick);
            let active_mods: Vec<u64> = if !mod_runtime.vfs.mounted_mods().is_empty() {
                mod_runtime
                    .vfs
                    .mounted_mods()
                    .iter()
                    .map(|m| m.mod_id)
                    .collect()
            } else {
                launch.active_mods.clone()
            };
            let ready_boot_ms = boot_started.elapsed().as_secs_f64() * 1_000.0;
            let mem = sample_os_memory();
            let ready = ReadyReceipt {
                pid: std::process::id(),
                steam_id,
                port: launch.game_port,
                query_port: launch.query_port,
                rcon_port: launch.rcon_enabled.then_some(launch.rcon_port),
                active_mods,
                rss_mb: mem.rss_mib,
                boot_ms: ready_boot_ms,
                engine: HandoverEngine::Rust,
                mode,
            };
            gate.write_ready(&ready)?;
            diag.record_phase(
                "standby_ready",
                PhaseStatus::Ok,
                ready_boot_ms,
                Some(format!(
                    "dir={} pid={} steam_id={} rss={:.1}MiB mods={}",
                    hdir.display(),
                    ready.pid,
                    ready.steam_id,
                    ready.rss_mb,
                    ready.active_mods.len()
                )),
                Some(world.memory_breakdown().total_mib()),
                Some(world.objects().len() as u64),
            );

            match gate.wait_for_go_or_abort(Duration::from_secs(launch.standby_timeout_secs)) {
                Ok(GateDecision::Abort { reason }) => {
                    diag.record_phase(
                        "standby_abort",
                        PhaseStatus::Ok,
                        0.0,
                        Some(format!("aborted cleanly without binding ports: {reason}")),
                        None,
                        None,
                    );
                    let cold_boot_ms = boot_started.elapsed().as_secs_f64() * 1_000.0;
                    return Ok(Self {
                        launch,
                        mod_runtime,
                        engram_index,
                        world,
                        gameplay,
                        physics,
                        network: None,
                        diag,
                        hydration,
                        effective_rcon_password,
                        effective_server_password,
                        source_save_path,
                        source_save_bytes_len,
                        cold_boot_ms,
                        steam_id,
                        standby_aborted: true,
                        standby_swap_ms: None,
                        bp_classes_loaded,
                        bp_functions_loaded,
                        bp_static_missing_thunks,
                        bp_static_covered_pct,
                        player_starts,
                    });
                }
                Ok(GateDecision::Go {
                    handoff_save,
                    handoff_save_dir,
                }) => {
                    swap_started = Some(Instant::now());
                    let fresh_save = handoff_save.or_else(|| {
                        standby_req
                            .as_ref()
                            .and_then(|r| r.full_save.clone().or_else(|| r.delta_save.clone()))
                    });
                    let fresh_dir = handoff_save_dir
                        .or_else(|| fresh_save.as_deref().and_then(|p| p.parent().map(PathBuf::from)))
                        .or_else(|| standby_req.as_ref().and_then(|r| r.save_dir.clone()))
                        .or_else(|| launch.resolved_save_dir());

                    if let Some(ref sp) = fresh_save {
                        let bytes = match std::fs::read(sp) {
                            Ok(b) => b,
                            Err(e) => {
                                let msg = format!("read handoff save {}: {e}", sp.display());
                                let _ = gate.write_error(&msg);
                                return Err(msg);
                            }
                        };
                        source_save_bytes_len = bytes.len();
                        let (fresh_world, _) = match World::load_save_bytes(&bytes) {
                            Ok(w) => w,
                            Err(e) => {
                                let msg = format!("parse handoff save {}: {e}", sp.display());
                                let _ = gate.write_error(&msg);
                                return Err(msg);
                            }
                        };
                        world = fresh_world;
                        gameplay.reset_for_world_reload();
                        if let Some(ref sd) = fresh_dir {
                            let _ = gameplay.load_profiles_and_tribes(sd);
                        }
                        if !mod_runtime.vfs.is_empty() {
                            let (_, _, _, fresh_classes) = resolve_cooked_world_classes_and_stasis(
                                &mod_runtime.vfs,
                                &mut world,
                                &mut gameplay,
                            );
                            class_info_cache = fresh_classes;
                        }
                        hydration = gameplay.hydrate_from_world(
                            &mut world,
                            mod_runtime.config.user_settings.auto_save_period_minutes,
                        );
                        if !mod_runtime.vfs.is_empty() {
                            let (vols, zones) =
                                extract_cooked_world_spawners(&mod_runtime.vfs, &launch.map_name);
                            gameplay.init_cooked_world_spawners(&world, vols, zones);
                        }
                        gameplay.sync_bp_host_from_world(&world, &launch.map_name, launch.tick_hz);
                    } else if let Some(ref sd) = fresh_dir {
                        let _ = gameplay.load_profiles_and_tribes(sd);
                    }
                    standby_gate = Some(gate);
                }
                Err(e) => {
                    let _ = gate.write_error(&e);
                    return Err(e);
                }
            }
        }

        // ------------------------------------------------------------------
        // Phase 8: Bind live UDP Game + UDP A2S + TCP RCON sockets
        // ------------------------------------------------------------------
        let t0 = Instant::now();
        let bind_timeout = if standby_gate.is_some() {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(0)
        };
        // Stage 139B: start Valve Steam Master registration ONLY now — after the standby
        // gate (if any) has released — so a standby server never steals the query port from
        // the active server. `None` (library missing / Init failed / Steam auth off) keeps
        // the pure-Rust `A2sUdpServer` responder on the query port, unchanged.
        let steam_master: Option<SteamMasterHandle> = if steam_master_wanted(&launch) {
            let initial =
                initial_steam_master_state(&launch, &mod_runtime, effective_server_password.as_deref());
            SteamMasterHandle::start(&initial, launch.query_port, launch.content_dir.as_deref())
        } else {
            None
        };
        let mut network = match bind_network_with_retry(
            &launch,
            &mod_runtime,
            &effective_rcon_password,
            effective_server_password.as_deref(),
            bind_timeout,
            steam_master.clone(),
        ) {
            Ok(n) => n,
            Err(e) => {
                if let Some(mut g) = standby_gate {
                    let _ = g.write_error(&e);
                }
                return Err(e);
            }
        };

        // The package advertised in NMT_Welcome is the persistent level the client loaded.
        if let Some(entry) = mod_runtime.vfs.resolve(&format!("{map_package}.umap")) {
            let cooked = match &entry.source {
                VfsSource::Disk(path) => std::fs::File::open(path).ok().and_then(|mut file| {
                    ark_package::level::world_settings_export(&mut file, &map_package)
                }),
                VfsSource::Memory(bytes) => ark_package::level::world_settings_export(
                    &mut std::io::Cursor::new(bytes.as_ref()), &map_package,
                ),
            };
            if let Some(cooked) = cooked
                && let Some(guid) = network.udp.net.bind_placed_world_settings(
                    network.world_singletons.world_settings, &cooked,
                )
            {
                network.world_singletons.world_settings = guid;
            }
        }

        // Explicit Steam-auth wiring: the launch flag alone decides (never
        // BattlEye). `--steam-auth` (default) arms the fail-closed ticket
        // gate backed by the Steam master handle started above when present;
        // `--no-steam-auth` is the explicit Goldberg/rig opt-in.
        network.set_no_steam_auth(launch.no_steam_auth);
        // Read persistent gameplay data from the active mounts on every boot,
        // including physnav cache hits and restores without collision submaps.
        network.water_volumes =
            crate::physics_bridge::water::WaterVolumes::load(&mod_runtime.vfs, &launch.map_name);
        physics.water = network.water_volumes.clone();
        network.swim_profiles = class_info_cache
            .into_iter()
            .filter_map(|(stem, info)| Some((stem, info.swim_profile?)))
            .collect();

        // Stamp our server's 64-bit Steam `OWNINGID` into A2S rules & INFO reply.
        if let Ok(mut guard) = network.a2s.state().write() {
            guard.server_steam_id = steam_id;
            guard
                .extra_rules
                .insert("OWNINGID".into(), steam_id.to_string());
        }

        // Provide the VFS Blueprint package path index and cooked content root to `NetworkRuntime`
        // so nearby live actors replicate using real cooked archetypes and `FItemNetInfo` resolves
        // exact cooked CDO `bUseItemStats` even on unmodded servers.
        if let Some(content_dir) = launch.content_dir.clone() {
            network.set_item_cdo_content_dir(content_dir);
        }
        if let Some(root) = supplement {
            network.set_item_cdo_content_dir(root);
        }
        network.live.dinos.cluster_dir = launch.cluster_dir.clone();
        network.live.dinos.map_profile =
            crate::rpc_dinos_cluster::MapClusterProfile::for_map(&launch.map_name);
        network.set_class_vpaths(stem_to_vpath);
        // An isolated stock-observe run can supply resolved Blueprint
        // defaults for the matching content build and mod set.
        if let Some(dir) = launch.resolved_config_dir() {
            let file = dir.join("actor-defaults.tsv");
            match std::fs::read_to_string(&file) {
                Ok(data) => network.udp.net.load_actor_defaults(&data)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", file.display())),
            }
        }
        network.restore_item_fields(&world);
        if let Some(content) = &launch.content_dir {
            network.add_saved_package_names(content, &world);
        }
        if !umap_foliage_bindings.is_empty() || launch.content_dir.is_some() {
            let saved_foliage =
                crate::foliage_visibility::parse_saved_foliage_visibility(&world);
            if let Some(content) = &launch.content_dir {
                crate::foliage_visibility::fill_missing_bindings(
                    content, &launch.map_name, &saved_foliage, &mut umap_foliage_bindings,
                );
            }
            let mut resolved_foliage = crate::foliage_visibility::resolve_foliage_visibility_actors(
                &saved_foliage,
                &umap_foliage_bindings,
            );
            if let Some(content) = &launch.content_dir {
                crate::foliage_visibility::extend_empty_level_foliage(
                    content, &launch.map_name, &world, &mut resolved_foliage,
                );
            }
            network.set_foliage_visibility_actors(resolved_foliage);
        }
        network.update_game_state(
            world.clock().world_time_seconds(),
            gameplay.day_number,
            gameplay.day_time_s as f32,
            gameplay.dino_stubs.len() as i32,
            gameplay.active_dinos.len() as i32,
            gameplay.dino_stubs.values().filter(|s| s.is_tamed).count() as i32,
            launch.tick_hz as f32,
        );
        network.sync_game_state_config(&gameplay.rules);
        network.sync_a2s(world.clock().world_time_seconds());

        if let Some(mut gate) = standby_gate {
            let resume_ms = swap_started
                .map(|t| t.elapsed().as_secs_f64() * 1_000.0)
                .unwrap_or(0.0);
            standby_swap_ms = Some(resume_ms);
            let live_mem = sample_os_memory();
            let live = LiveReceipt {
                pid: std::process::id(),
                owning_id: steam_id,
                resume_ms,
                port: network.bound.game_udp.port(),
                query_port: network.bound.query_udp.port(),
                rcon_port: network.bound.rcon_tcp.map(|a| a.port()),
                rss_mb: live_mem.rss_mib,
                objects_loaded: world.objects().len(),
                engine: HandoverEngine::Rust,
            };
            gate.write_live(&live)?;
            diag.record_phase(
                "standby_takeover",
                PhaseStatus::Ok,
                resume_ms,
                Some(format!(
                    "resume_ms={resume_ms:.2} owning_id={steam_id} objs={} profiles={} tribes={}",
                    live.objects_loaded,
                    gameplay.profiles.len(),
                    gameplay.tribe_files.len(),
                )),
                Some(world.memory_breakdown().total_mib()),
                Some(world.objects().len() as u64),
            );
        }

        let net_detail = format!(
            "udp={} a2s={} rcon={} steam_id={} net_actors={} foliage_vis={} mods_advertised={} steam_master={}",
            network.bound.game_udp,
            network.bound.query_udp,
            network
                .bound
                .rcon_tcp
                .map_or_else(|| "disabled".to_string(), |a| a.to_string()),
            steam_id,
            network.udp.net.actors.len(),
            network.foliage_visibility_actors.len(),
            mod_runtime.vfs.mounted_mods().len(),
            network
                .steam_master
                .as_ref()
                .map(|h| h.steam_id().to_string())
                .unwrap_or_else(|| "off (a2s responder)".to_string()),
        );
        diag.record_phase(
            "bind_network",
            PhaseStatus::Ok,
            t0.elapsed().as_secs_f64() * 1_000.0,
            Some(net_detail),
            None,
            None,
        );

        if physics.scene.body_count() > 0 && let Some(content) = launch.content_dir.as_deref() {
            gameplay.prepare_foundations(&world, content);
        }
        let cold_boot_ms = boot_started.elapsed().as_secs_f64() * 1_000.0;

        Ok(Self {
            launch,
            mod_runtime,
            engram_index,
            world,
            gameplay,
            physics,
            network: Some(network),
            diag,
            hydration,
            effective_rcon_password,
            effective_server_password,
            source_save_path,
            source_save_bytes_len,
            cold_boot_ms,
            steam_id,
            standby_aborted: false,
            standby_swap_ms,
            bp_classes_loaded,
            bp_functions_loaded,
            bp_static_missing_thunks,
            bp_static_covered_pct,
            player_starts,
        })
    }
}

fn generate_unique_steam_id() -> u64 {
    let pid = u64::from(std::process::id());
    let ms = now_unix_ms() & 0xFFFF_FFFF;
    90_200_000_000_000_000u64
        .wrapping_add((pid << 24) ^ ms)
        .max(90_200_000_000_000_001)
}

/// Whether Valve Steam Master registration should be attempted: a real query port is
/// required, `OPENARK_NO_STEAM_MASTER` always vetoes, `OPENARK_STEAM_MASTER` forces it on
/// (ops escape hatch), otherwise stock-auth mode (`!no_steam_auth`, the default;
/// `--no-steam-auth` opts out) enables it. The library's presence is checked
/// separately by `SteamMasterHandle::start` (missing library = clean A2S-responder fallback).
fn steam_master_wanted(launch: &LaunchConfig) -> bool {
    fn env_truthy(name: &str) -> bool {
        std::env::var(name).is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    }
    launch.query_port != 0
        && !env_truthy("OPENARK_NO_STEAM_MASTER")
        && (env_truthy("OPENARK_STEAM_MASTER") || !launch.no_steam_auth || launch.state_dir.is_some())
}

/// Initial A2S snapshot for Steam master registration, mirroring the state
/// `NetworkRuntime::bind` publishes (session name, map, ports, mods, password/PvE/BattlEye).
fn initial_steam_master_state(
    launch: &LaunchConfig,
    mod_runtime: &ModRuntime,
    server_password: Option<&str>,
) -> A2sState {
    let mods: Vec<(u64, Guid)> = mod_runtime
        .vfs
        .mounted_mods()
        .iter()
        .map(|m| (m.mod_id, m.identity.map(|id| Guid(id.guid)).unwrap_or(Guid::ZERO)))
        .collect();
    A2sState {
        server_name: mod_runtime.config.user_settings.session_name.clone(),
        ark_version: Some(ARK_A2S_BUILD_VERSION.into()),
        map_name: launch.map_name.clone(),
        game_port: launch.game_port,
        max_players: mod_runtime.config.user_settings.max_players.min(255) as u8,
        password_protected: server_password.is_some_and(|p| !p.is_empty()),
        is_pve: mod_runtime.config.user_settings.server_pve,
        battleye: !launch.no_battleye,
        raw_sockets: true,
        mods,
        ..A2sState::default()
    }
}

fn bind_network_with_retry(
    launch: &LaunchConfig,
    mod_runtime: &ModRuntime,
    rcon_password: &str,
    server_password: Option<&str>,
    retry_window: Duration,
    steam_master: Option<SteamMasterHandle>,
) -> Result<NetworkRuntime, String> {
    let deadline = Instant::now() + retry_window;
    loop {
        match NetworkRuntime::bind_with_steam_master(
            &launch.bind_ip,
            launch.game_port,
            launch.query_port,
            launch.rcon_port,
            launch.rcon_enabled,
            rcon_password.to_string(),
            mod_runtime.config.user_settings.session_name.clone(),
            launch.map_name.clone(),
            launch.ue_map_path(),
            server_password.map(str::to_string),
            mod_runtime.config.user_settings.max_players,
            mod_runtime.config.user_settings.server_pve,
            !launch.no_battleye,
            launch.no_steam_auth,
            mod_runtime.vfs.mounted_mods(),
            steam_master.clone(),
        ) {
            Ok(net) => return Ok(net),
            Err(e) if !retry_window.is_zero() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
                let _ = e;
            }
            Err(e) => return Err(e),
        }
    }
}

fn load_ini_bundle(launch: &LaunchConfig) -> ServerConfig {
    let Some(cfg_dir) = launch.resolved_config_dir() else {
        return ServerConfig::default();
    };
    let gus = std::fs::read_to_string(cfg_dir.join("GameUserSettings.ini")).unwrap_or_default();
    let game = std::fs::read_to_string(cfg_dir.join("Game.ini")).unwrap_or_default();
    let engine = std::fs::read_to_string(cfg_dir.join("Engine.ini")).ok();
    ServerConfig::from_ini_texts(&gus, &game, engine.as_deref())
}

/// Mounts an official DLC map directory under `ShooterGame/Content/Mods/<MapFolder>` (e.g.
/// `Ragnarok`, `TheCenter`, `Valguero`, `CrystalIsles`, `LostIsland`, `FjordurOfficial`)
/// into `vfs` as `VfsLayer::BaseContent` so its `.umap` submaps, spawners, and custom `.uasset`
/// Blueprints resolve identically to `Content/Maps/*` DLCs.
fn mount_dlc_map_dir(vfs: &mut VirtualFs, content_dir: &std::path::Path, map_name: &str) -> usize {
    let mut mounted = 0usize;
    let mut seen_dirs: HashSet<String> = HashSet::new();
    for pfx in map_content_prefixes(map_name) {
        let Some(rest) = pfx.strip_prefix("/Game/Mods/") else {
            continue;
        };
        let folder = rest.trim_matches('/');
        if folder.is_empty() || folder.contains('/') || !seen_dirs.insert(folder.to_ascii_lowercase())
        {
            continue;
        }
        let dlc_dir = content_dir.join("Mods").join(folder);
        if !dlc_dir.is_dir() {
            continue;
        }
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let dir = dlc_dir.join(&rel);
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                let next_rel = rel.join(&name);
                let full = item.path();
                if let Ok(meta) = item.metadata() {
                    if meta.is_dir() {
                        stack.push(next_rel);
                    } else if meta.is_file() {
                        let rel_slash = next_rel.to_string_lossy().replace('\\', "/");
                        let vpath = format!("/Game/Mods/{folder}/{rel_slash}");
                        vfs.insert(&vpath, VfsLayer::BaseContent, VfsSource::Disk(full), meta.len());
                        mounted += 1;
                    }
                }
            }
        }
    }
    mounted
}

/// Pre-validates cooked `UBodySetup` `PhysXPC` `FFormatContainer` headers before handing `bytes`
/// to `ark_physics::package::extract_package_collision` so a malformed/non-standard cooked
/// `PhysXPC` bulk header (e.g. Genesis `Persistent_Ocean.umap` `num_convex = 0x2C9DCB70`) is
/// skipped cleanly instead of aborting on a multi-gigabyte `Vec::with_capacity`.
fn package_has_safe_physx_headers(bytes: &[u8]) -> bool {
    let Ok(pkg) = Package::read(bytes) else {
        return true;
    };
    const BULKDATA_PAYLOAD_AT_END_OF_FILE: u32 = 0x0001;
    const BULKDATA_FORCE_INLINE_PAYLOAD: u32 = 0x0040;
    const BULKDATA_STORE_IN_SEPARATE_FILE: u32 = 0x0100;
    const MAX_SANE_CONVEX: i32 = 4096;

    for exp in &pkg.exports {
        if !pkg.class_of(exp).eq_ignore_ascii_case("BodySetup") {
            continue;
        }
        let Ok(data) = pkg.export_data(bytes, exp) else {
            continue;
        };
        let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
            continue;
        };
        let mut r = ue_archive::Reader::new(body.native);
        if r.remaining() < 20 {
            continue;
        }
        if r.bytes(16).is_err() {
            continue;
        }
        let Ok(b_cooked) = r.u32() else {
            continue;
        };
        if b_cooked == 0 || r.remaining() < 8 {
            continue;
        }
        let _ = r.u32();
        let Ok(num_formats) = r.i32() else {
            continue;
        };
        if !(0..=32).contains(&num_formats) {
            return false;
        }
        for _ in 0..num_formats {
            let Ok(fmt_ref) = r.name() else {
                return false;
            };
            let fmt_name = pkg.name(fmt_ref);
            let Ok(flags) = r.u32() else {
                return false;
            };
            let Ok(elem_count) = r.i32() else {
                return false;
            };
            let Ok(size_on_disk) = r.i32() else {
                return false;
            };
            let Ok(offset_in_file) = (if pkg.summary.file_version_ue4 >= 0xc6 {
                r.i64()
            } else {
                r.i32().map(i64::from)
            }) else {
                return false;
            };
            if elem_count <= 0 || size_on_disk <= 0 {
                continue;
            }
            let size = size_on_disk as usize;
            let bulk: &[u8] = if (flags & BULKDATA_STORE_IN_SEPARATE_FILE) != 0 {
                &[]
            } else if (flags & BULKDATA_PAYLOAD_AT_END_OF_FILE) != 0
                && (flags & BULKDATA_FORCE_INLINE_PAYLOAD) == 0
            {
                let bulk_base = pkg.summary.bulk_data_start();
                let abs_off = if offset_in_file < bulk_base {
                    bulk_base.saturating_add(offset_in_file)
                } else {
                    offset_in_file
                };
                let Ok(start) = usize::try_from(abs_off) else {
                    return false;
                };
                match bytes.get(start..start.saturating_add(size)) {
                    Some(s) => s,
                    None => return false,
                }
            } else {
                match r.bytes(size) {
                    Ok(s) => s,
                    Err(_) => return false,
                }
            };
            if fmt_name.eq_ignore_ascii_case("PhysXPC") && !bulk.is_empty() {
                if bulk.len() < 11 {
                    return false;
                }
                let le = bulk[0];
                let num_convex = i32::from_le_bytes([bulk[1], bulk[2], bulk[3], bulk[4]]);
                let num_convex_neg_x = i32::from_le_bytes([bulk[5], bulk[6], bulk[7], bulk[8]]);
                let has_tri = bulk[9];
                let has_tri_neg_x = bulk[10];
                if le != 1
                    || !(0..=MAX_SANE_CONVEX).contains(&num_convex)
                    || !(0..=MAX_SANE_CONVEX).contains(&num_convex_neg_x)
                    || has_tri > 1
                    || has_tri_neg_x > 1
                    || (num_convex as usize) > bulk.len()
                    || (num_convex_neg_x as usize) > bulk.len()
                {
                    return false;
                }
                // Guard against corrupt/unrecognized PhysXPC convex/tri counts that would cause
                // `Vec::with_capacity` OOM inside `PhysXFormatData::read`.
                if (num_convex > 0 || num_convex_neg_x > 0)
                    && !bulk.windows(8).any(|w| w == b"NXS\x01CVXM")
                {
                    return false;
                }
                if (has_tri != 0 || has_tri_neg_x != 0)
                    && !bulk.windows(8).any(|w| w == b"NXS\x01MESH")
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Scans cooked `.umap` packages for `<map_name>` in `vfs`, building a compact `ark-physics`
/// SAH BVH `StaticScene` (heightfields, body setups, static meshes, instanced meshes) and
/// loading cooked `ARecastNavMesh` tiles into `ark-ai`'s `NavMesh` (including `<Map>SubMaps`,
/// canonical DLC folders like `/Game/Maps/Genesis2/`, and `*Navigation*.umap` sublevels).
#[allow(clippy::too_many_arguments)]
fn load_map_physics_and_navmesh(
    vfs: &VirtualFs,
    map_name: &str,
    max_submaps: Option<usize>,
    max_nav_tiles: usize,
    stem_to_vpath: &HashMap<String, String>,
    class_cache: &mut HashMap<String, CookedClassInfo>,
    level_struct_counts: &mut HashMap<String, usize>,
    player_starts: &mut Vec<[f32; 3]>,
    foliage_instances: &mut Vec<(String, [f32; 3])>,
    umap_foliage_bindings: &mut Vec<crate::foliage_visibility::UmapFoliageActorBinding>,
    save_dir: Option<&std::path::Path>,
) -> (PhysicsWorld, String) {
    let umap_paths = discover_map_umaps(vfs, map_name, max_submaps);

    // Lossless binary disk cache: on a fingerprint hit, skip the ~39 s cooked-package
    // extraction entirely and restore scene/navmesh/foliage byte-identically (plus the
    // level-structure counts and player starts the extraction also produces).
    let cache_path =
        crate::physics_bridge::physnav_cache_path_for(vfs, map_name, max_submaps, max_nav_tiles, &umap_paths, save_dir);
    let mut cache_label = "disabled".to_string();
    if let Some(path) = &cache_path {
        let existed_before = path.exists();
        match crate::physics_bridge::load_physnav_cache(path) {
            Ok(hit) => {
                foliage_instances.extend(hit.foliage_instances);
                umap_foliage_bindings.extend(hit.umap_foliage_bindings);
                level_struct_counts.extend(hit.level_struct_counts);
                player_starts.extend(hit.player_starts);
                return (hit.world, "hit".to_string());
            }
            Err(_) => {
                if existed_before {
                    cache_label = "miss(corrupt)".to_string();
                }
            }
        }
    }

    let mut builder = StaticSceneBuilder::new(GeometryStore::new());
    let mut mesh_shape_cache: HashMap<String, Option<ShapeId>> = HashMap::new();
    let mut navmesh = NavMesh::new(7, DtNavMeshParams::default());

    let mut submaps_scanned = 0usize;
    let mut heightfields_loaded = 0usize;
    let mut body_setups_loaded = 0usize;
    let mut static_meshes_loaded = 0usize;
    let mut instanced_meshes_loaded = 0usize;
    let mut navmesh_tiles_loaded = 0usize;
    let mut navmesh_tiles_indexed = 0usize;
    let mut next_user_id = 1u32;

    for vpath in &umap_paths {
        let Ok(bytes) = vfs.read_bytes(vpath) else {
            continue;
        };
        submaps_scanned += 1;
        let mut submap_centroid_sum = [0.0f64; 3];
        let mut submap_centroid_count = 0u64;

        if package_has_safe_physx_headers(&bytes)
            && let Ok(col) = extract_package_collision(&bytes)
        {
            for hf in col.heightfields {
                let shape_id = builder.geometry_mut().add_heightfield(hf.heightfield);
                builder.add_body(shape_id, hf.transform, hf.filter, next_user_id);
                next_user_id = next_user_id.wrapping_add(1);
                heightfields_loaded += 1;
            }
            for bs in col.body_setups {
                let filter = bs.default_filter;
                let shape_id = builder.geometry_mut().add_body_setup(bs);
                if builder.add_body(shape_id, PhysTransform::IDENTITY, filter, next_user_id) {
                    next_user_id = next_user_id.wrapping_add(1);
                    body_setups_loaded += 1;
                }
            }
            for sm in col.static_meshes {
                // Stage 152-A: single-mesh rocks/boulders/stumps/driftwood/logs placed as
                // static components are harvestable too, so feed their world translations
                // into the same cooked foliage harvest index as instanced foliage.
                if crate::gameplay_world::classify_harvest_mesh(&sm.mesh_path).is_some() {
                    foliage_instances.push((
                        sm.mesh_path.clone(),
                        [
                            sm.transform.translation.x,
                            sm.transform.translation.y,
                            sm.transform.translation.z,
                        ],
                    ));
                }
                let shape_opt = resolve_mesh_shape(vfs, &sm.mesh_path, &mut builder, &mut mesh_shape_cache);
                if let Some(shape_id) = shape_opt
                    && builder.add_body(shape_id, sm.transform, sm.filter, next_user_id)
                {
                    next_user_id = next_user_id.wrapping_add(1);
                    static_meshes_loaded += 1;
                }
            }
            for ism in col.instanced_meshes {
                // Stage 150-A: harvestable foliage/rock/tree/bush instances feed
                // `FoliageHarvestIndex` regardless of collision profile (most
                // gatherable bushes/trees are `NoCollision` ISMs) — mesh path +
                // composed world position only, classified later by kind.
                let harvestable =
                    crate::gameplay_world::classify_harvest_mesh(&ism.mesh_path).is_some();
                // Keep cooked ISM collision profiles intact (do NOT promote `NoCollision`
                // decorative foliage/debris ISMs to `block_all`, which falsely traps wild
                // dinos on `GroundTrace` in Extinction Sanctuary City / Wasteland).
                let no_collision =
                    ism.filter.enabled == ark_physics::CollisionEnabled::NoCollision;
                let shape_opt = if no_collision {
                    None
                } else {
                    resolve_mesh_shape(vfs, &ism.mesh_path, &mut builder, &mut mesh_shape_cache)
                };
                let filter = ism.filter;
                for inst_xf in ism.instances {
                    let world_xf = compose_transform(ism.component_transform, inst_xf);
                    submap_centroid_sum[0] += f64::from(world_xf.translation.x);
                    submap_centroid_sum[1] += f64::from(world_xf.translation.y);
                    submap_centroid_sum[2] += f64::from(world_xf.translation.z);
                    submap_centroid_count += 1;
                    if harvestable {
                        foliage_instances.push((
                            ism.mesh_path.clone(),
                            [
                                world_xf.translation.x,
                                world_xf.translation.y,
                                world_xf.translation.z,
                            ],
                        ));
                    }
                    if let Some(shape_id) = shape_opt
                        && builder.add_body(shape_id, world_xf, filter, next_user_id)
                    {
                        next_user_id = next_user_id.wrapping_add(1);
                        instanced_meshes_loaded += 1;
                    }
                }
            }
        }

        // Check for cooked `ARecastNavMesh` tiles in this `.umap` using bounded indexed decoding.
        let remaining_nav_budget = max_nav_tiles.saturating_sub(navmesh_tiles_loaded);
        if let Some((sub_nav, indexed, _loaded)) =
            load_navmesh_from_umap_bytes(&bytes, remaining_nav_budget)
        {
            navmesh_tiles_indexed += indexed;
            if navmesh.tiles.is_empty() {
                navmesh.navmesh_version = sub_nav.navmesh_version;
                navmesh.params = sub_nav.params;
                navmesh.props = sub_nav.props;
            }
            for tile in sub_nav.tiles {
                navmesh.add_tile(tile);
                navmesh_tiles_loaded += 1;
            }
        }

        // Count cooked level-placed `APrimalStructure` / `AMissionDispatcher` actors in this
        // submap (skipping >128 MiB navmesh-only persistent maps like 1.5 GB `Gen2.umap`).
        if bytes.len() <= 128 * 1024 * 1024
            && let Ok(pkg) = Package::read(&bytes)
        {
            collect_umap_level_structures(
                vfs,
                &pkg,
                stem_to_vpath,
                class_cache,
                level_struct_counts,
            );
            collect_umap_player_starts(&pkg, &bytes, player_starts);
            let centroid = (submap_centroid_count > 0).then(|| {
                let n = submap_centroid_count as f64;
                [
                    (submap_centroid_sum[0] / n) as f32,
                    (submap_centroid_sum[1] / n) as f32,
                    (submap_centroid_sum[2] / n) as f32,
                ]
            });
            umap_foliage_bindings.extend(
                crate::foliage_visibility::extract_umap_foliage_bindings(
                    &pkg,
                    &bytes,
                    vpath,
                    centroid,
                ),
            );
        }
    }

    let scene = builder.build();
    let world = PhysicsWorld::from_built(
        scene,
        navmesh,
        submaps_scanned,
        heightfields_loaded,
        body_setups_loaded,
        static_meshes_loaded,
        instanced_meshes_loaded,
        navmesh_tiles_loaded,
    )
    .with_navmesh_indexed(navmesh_tiles_indexed);
    if let Some(path) = &cache_path {
        match crate::physics_bridge::save_physnav_cache(
            path,
            &world,
            foliage_instances,
            umap_foliage_bindings,
            level_struct_counts,
            player_starts,
        ) {
            Ok(()) => {
                if cache_label != "miss(corrupt)" {
                    cache_label = "miss(saved)".to_string();
                }
            }
            Err(_) => {
                if cache_label != "miss(corrupt)" {
                    cache_label = "disabled".to_string();
                }
            }
        }
    }
    (world, cache_label)
}

fn resolve_mesh_shape(
    vfs: &VirtualFs,
    mesh_path: &str,
    builder: &mut StaticSceneBuilder,
    cache: &mut HashMap<String, Option<ShapeId>>,
) -> Option<ShapeId> {
    if mesh_path.is_empty() {
        return None;
    }
    let key = mesh_path.to_ascii_lowercase();
    if let Some(&cached) = cache.get(&key) {
        return cached;
    }
    let loaded = vfs
        .read_bytes(mesh_path)
        .ok()
        .filter(|bytes| package_has_safe_physx_headers(bytes))
        .and_then(|bytes| extract_package_collision(&bytes).ok())
        .and_then(|col| col.body_setups.into_iter().next())
        .map(|bs| builder.geometry_mut().add_body_setup(bs));
    cache.insert(key, loaded);
    loaded
}

fn compose_transform(parent: PhysTransform, child: PhysTransform) -> PhysTransform {
    let scaled = ark_physics::math::Vec3::new(
        child.translation.x * parent.scale.x,
        child.translation.y * parent.scale.y,
        child.translation.z * parent.scale.z,
    );
    let translation = parent.translation + parent.rotation.rotate(scaled);
    let rotation = parent.rotation.mul(child.rotation).normalize();
    let scale = ark_physics::math::Vec3::new(
        parent.scale.x * child.scale.x,
        parent.scale.y * child.scale.y,
        parent.scale.z * child.scale.z,
    );
    PhysTransform::new(translation, rotation, scale)
}

struct BpBindStats {
    classes_loaded: usize,
    functions_loaded: usize,
    pkgs_loaded: usize,
    bound_actors: usize,
    static_missing_thunks: usize,
    static_covered_pct: f64,
}

fn bind_bpvm_from_runtime(
    mod_runtime: &mut ModRuntime,
    world: &mut World,
    gameplay: &mut GameplayWorld,
    physics: &mut PhysicsWorld,
    diag: &mut DiagRecorder,
    stem_to_vpath: &HashMap<String, String>,
) -> BpBindStats {
    let mut classes_loaded = 0usize;
    let mut functions_loaded = 0usize;
    let mut pkgs_loaded = 0usize;
    let mut census = CensusBuilder::new();
    let census_started = Instant::now();

    // Prioritized BFS worklist (earlier tiers load first when the package cap bites):
    // 0. PGD `ServerExtraWorldSingletonActorClasses` (base + mods)
    // 1. Blueprint classes of actors already present in the loaded world save
    //    (mod structures/dinos/buffs/items and base classes alike)
    // 2. Mod PGD-referenced classes (items/structures/dinos/engrams)
    // 3. Mod PrimalGameData packages, then mod function-library/singleton scans
    // Cross-package dependencies discovered while loading are appended as discovered.
    let mut queue: VecDeque<(String, bool, Option<String>)> = VecDeque::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut enqueue = |queue: &mut VecDeque<(String, bool, Option<String>)>,
                       path: String,
                       is_singleton: bool,
                       preferred_class: Option<String>| {
        let norm = normalize_bp_vpath(&path);
        let key = norm.to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            queue.push_back((norm, is_singleton, preferred_class));
        }
    };

    for singleton in mod_runtime.pgd.server_extra_world_singletons() {
        enqueue(
            &mut queue,
            singleton.path.clone(),
            true,
            Some(singleton.short_name.clone()),
        );
    }

    // Tier 1: every distinct class present in the world save. Previously only PGD
    // singletons and token-matched mod files were seeded, so mod/base structure,
    // dino, buff, and item Blueprint classes never loaded and could never run
    // `ReceiveBeginPlay`/`ReceiveTick` (`bp_boot_ok`/`bp_tick_ok` stayed 0).
    {
        let mut world_classes: Vec<String> = Vec::new();
        let mut world_class_seen: HashSet<String> = HashSet::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_alive(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let resolved = world.names().resolve(cls_ref);
            let short = resolved
                .rsplit(['.', '/'])
                .next()
                .unwrap_or(resolved.as_str())
                .trim_end_matches('_')
                .to_string();
            if !short.is_empty() && world_class_seen.insert(short.to_ascii_lowercase()) {
                world_classes.push(short);
            }
        }
        for short in world_classes {
            let lower = short.to_ascii_lowercase();
            let stem = lower.strip_suffix("_c").unwrap_or(&lower);
            if let Some(vpath) = stem_to_vpath.get(stem).or_else(|| stem_to_vpath.get(&lower)) {
                enqueue(&mut queue, vpath.clone(), false, Some(short));
            }
        }
    }

    // Tier 2: classes referenced by mod PrimalGameData layers (master items,
    // additional structures/dinos/engrams), resolved through the VFS stem index
    // when the ClassRef path itself is not directly readable.
    for layer in mod_runtime.pgd.layers() {
        if layer.mod_id.is_none() {
            continue;
        }
        for class_ref in layer
            .master_item_list
            .iter()
            .chain(layer.additional_structures_to_place.iter())
            .chain(layer.additional_dino_entries.iter())
            .chain(layer.additional_engram_blueprint_classes.iter())
        {
            enqueue(
                &mut queue,
                class_ref.path.clone(),
                false,
                Some(class_ref.short_name.clone()),
            );
        }
    }
    for layer in mod_runtime.pgd.layers() {
        if layer.mod_id.is_some() {
            enqueue(&mut queue, layer.package_path.clone(), false, None);
        }
    }
    // Discover mod Blueprint Function Libraries (e.g. S+ libraries) and mod CCA/Singleton helpers.
    for mounted in mod_runtime.vfs.mounted_mods() {
        let mod_prefix = format!("/Game/Mods/{}/", mounted.mod_id);
        for entry in mod_runtime.vfs.list_prefix(&mod_prefix) {
            let lower = entry.virtual_path.to_ascii_lowercase();
            if !lower.ends_with(".uasset") {
                continue;
            }
            let stem = lower
                .rsplit('/')
                .next()
                .unwrap_or(&lower)
                .trim_end_matches(".uasset");
            let is_func_lib = crate::cdo_compiler::name_has_any_token(
                stem,
                &["functionlibrary", "funclib", "bplibrary", "globalfunctions", "singleton", "cca"],
            );
            if is_func_lib {
                let is_singleton = crate::cdo_compiler::name_has_any_token(stem, &["singleton", "cca"])
                    && !crate::cdo_compiler::name_has_any_token(stem, &["buff", "widget", "ui"]);
                enqueue(&mut queue, entry.virtual_path.clone(), is_singleton, None);
            }
        }
    }

    // Canonical loaded class (lowercase) -> (canonical name, package vpath).
    let mut loaded_class_packages: HashMap<String, (String, String)> = HashMap::new();
    // Singleton classes to bind/spawn after the load sweep: (canonical class, vpath).
    let mut singleton_classes: Vec<(String, String)> = Vec::new();

    while let Some((vpath, is_singleton, preferred_class)) = queue.pop_front() {
        if pkgs_loaded >= MAX_BP_LINKED_PACKAGES {
            break;
        }
        let Ok(bytes) = mod_runtime.vfs.read_bytes(&vpath) else {
            continue;
        };
        let Ok(pkg) = Package::read(&bytes) else {
            continue;
        };
        census.scan_package(&vpath, &pkg, &bytes);

        if let Ok(loaded) = gameplay.bp_host.load_package(&pkg, &bytes) {
            pkgs_loaded += 1;
            classes_loaded += loaded.classes.len();
            functions_loaded += loaded.functions.len();

            for cls_name in &loaded.classes {
                loaded_class_packages
                    .entry(cls_name.to_ascii_lowercase())
                    .or_insert_with(|| (cls_name.clone(), vpath.clone()));
            }

            if is_singleton {
                // Prefer the PGD-declared singleton class; fall back to the package's
                // generated class (`*_C`) rather than blindly taking `classes.first()`.
                let cls_name = preferred_class
                    .as_ref()
                    .and_then(|pref| {
                        loaded
                            .classes
                            .iter()
                            .find(|c| c.eq_ignore_ascii_case(pref))
                            .cloned()
                    })
                    .or_else(|| {
                        loaded
                            .classes
                            .iter()
                            .find(|c| c.ends_with("_C"))
                            .cloned()
                    })
                    .or_else(|| loaded.classes.first().cloned());
                if let Some(cls_name) = cls_name
                    && !singleton_classes
                        .iter()
                        .any(|(c, _)| c.eq_ignore_ascii_case(&cls_name))
                {
                    singleton_classes.push((cls_name, vpath.clone()));
                }
            }

            // Follow cross-package Blueprint class/struct/function-library dependencies in `pkg.imports`
            // so superclasses, user structs, and S+/mod Blueprint libraries link cleanly at runtime.
            for dep_pkg in extract_bp_dependency_packages(&pkg) {
                enqueue(&mut queue, dep_pkg, false, None);
            }
        }
    }

    // Bind PGD singletons: reuse the actor already in the save when present (spawning a
    // second copy would double-execute singleton BeginPlay), otherwise spawn it once.
    for (cls_name, vpath) in &singleton_classes {
        let cls_stem = cls_name
            .to_ascii_lowercase()
            .strip_suffix("_c")
            .unwrap_or(&cls_name.to_ascii_lowercase())
            .to_string();
        let existing = world.objects().iter_ids().find(|&id| {
            world.objects().is_alive(id)
                && world.objects().class_of(id).is_some_and(|cls_ref| {
                    let resolved = world.names().resolve(cls_ref);
                    let short = resolved
                        .rsplit(['.', '/'])
                        .next()
                        .unwrap_or(resolved.as_str())
                        .trim_end_matches('_')
                        .to_ascii_lowercase();
                    short == cls_name.to_ascii_lowercase()
                        || short.strip_suffix("_c").unwrap_or(&short) == cls_stem
                })
        });
        let world_id = match existing {
            Some(id) => id,
            None => world.spawn_actor(cls_name, [0.0; 6]),
        };
        if gameplay.bp_host.world_to_vm.contains_key(&world_id) {
            continue;
        }
        let vm_id = gameplay
            .bp_host
            .memory
            .spawn_object(format!("{cls_name}_{}", world_id.index), cls_name);
        gameplay.bp_host.vm_to_world.insert(vm_id, world_id);
        gameplay.bp_host.world_to_vm.insert(world_id, vm_id);
        gameplay
            .bp_singleton_packages
            .insert(cls_name.to_ascii_lowercase(), vpath.clone());
        if !gameplay.bp_singletons.iter().any(|(wid, _, _)| *wid == world_id) {
            gameplay
                .bp_singletons
                .push((world_id, vm_id, cls_name.clone()));
        }
    }

    // Bind every remaining live world actor whose class loaded (mod structures,
    // dinos, buffs, items and base actors alike) to a VM object, and register the
    // ones whose class chain implements a lifecycle/tick event with the existing
    // `run_bp_singleton_boot` / `tick_bp_singletons_live` drivers. This is what makes
    // mod actors execute `ReceiveBeginPlay` at boot and `ReceiveTick` per tick.
    let mut bound_actors = 0usize;
    let mut lifecycle_cache: HashMap<String, bool> = HashMap::new();
    let live_ids: Vec<ark_world::ObjectId> = world
        .objects()
        .iter_ids()
        .filter(|&id| world.objects().is_alive(id))
        .collect();
    for world_id in live_ids {
        if gameplay.bp_host.world_to_vm.contains_key(&world_id) {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(world_id) else {
            continue;
        };
        let resolved = world.names().resolve(cls_ref);
        let short = resolved
            .rsplit(['.', '/'])
            .next()
            .unwrap_or(resolved.as_str())
            .trim_end_matches('_')
            .to_string();
        let Some((canonical, vpath)) = loaded_class_packages.get(&short.to_ascii_lowercase()) else {
            continue;
        };
        let canonical = canonical.clone();
        let vpath = vpath.clone();
        let vm_id = gameplay
            .bp_host
            .memory
            .spawn_object(format!("{canonical}_{}", world_id.index), &canonical);
        gameplay.bp_host.vm_to_world.insert(vm_id, world_id);
        gameplay.bp_host.world_to_vm.insert(world_id, vm_id);
        gameplay
            .bp_singleton_packages
            .entry(canonical.to_ascii_lowercase())
            .or_insert(vpath);
        bound_actors += 1;
        let has_lifecycle = *lifecycle_cache.entry(canonical.to_ascii_lowercase()).or_insert_with(|| {
            crate::gameplay_world::find_bp_class_function(
                &gameplay.bp_host,
                &canonical,
                &["receivebeginplay", "beginplay", "bpserverinitialize"],
            )
            .is_some()
                || crate::gameplay_world::find_bp_class_function(
                    &gameplay.bp_host,
                    &canonical,
                    &["receivetick"],
                )
                .is_some()
        });
        if has_lifecycle && !gameplay.bp_singletons.iter().any(|(wid, _, _)| *wid == world_id) {
            gameplay
                .bp_singletons
                .push((world_id, vm_id, canonical));
        }
    }

    // Execute boot-time lifecycle events (`ReceiveBeginPlay` / `BeginPlay` / `BPServerInitialize`)
    // on all registered mod world singletons with `ArkNativeHost` live context.
    gameplay.run_bp_singleton_boot(world, physics, mod_runtime);

    // Evaluate static thunk coverage against `ark-bp-thunks` (608 native thunks + Kismet builtins)
    // and surface only truly unimplemented `/Script/*` thunks into `ark-server-diag/v1`.
    let report = census.finish(census_started);
    let cov = evaluate_census_coverage(&report, 64);
    let mut static_missing_thunks = 0usize;
    for t in &report.thunks {
        let cls_hint = (!t.class_name.is_empty()).then_some(t.class_name.as_str());
        let fn_key = t.function_name.to_ascii_lowercase();
        if !is_supported_thunk(cls_hint, &t.function_name)
            && !gameplay.bp_host.memory.custom_natives.contains_key(&fn_key)
        {
            static_missing_thunks += 1;
            diag.record_unhandled(
                UnhandledKind::Thunk,
                t.full_path.clone(),
                t.call_sites,
                t.sample_packages.first().cloned(),
                Some("bind_bpvm:missing_thunk".into()),
                Severity::Warn,
            );
        }
    }

    // Surface any runtime missing-thunk telemetry captured during singleton boot execution.
    for rec in gameplay.bp_host.missing_thunks().ranked() {
        let ctx = if rec.sample_callers.is_empty() {
            Some("runtime:missing_thunk".into())
        } else {
            Some(format!("missing_thunk callers={}", rec.sample_callers.join(",")))
        };
        diag.record_unhandled(
            UnhandledKind::Thunk,
            rec.symbol,
            rec.count,
            rec.sample_packages.first().cloned(),
            ctx,
            Severity::Warn,
        );
    }
    gameplay.bp_host.clear_missing_thunks();

    BpBindStats {
        classes_loaded,
        functions_loaded,
        pkgs_loaded,
        bound_actors,
        static_missing_thunks,
        static_covered_pct: cov.covered_percent(),
    }
}

fn normalize_bp_vpath(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_obj = trimmed.split('.').next().unwrap_or(trimmed);
    if without_obj.to_ascii_lowercase().ends_with(".uasset")
        || without_obj.to_ascii_lowercase().ends_with(".umap")
    {
        without_obj.to_string()
    } else {
        format!("{without_obj}.uasset")
    }
}

/// Extracts `/Game/...` package paths referenced by cross-package Blueprint function calls,
/// Blueprint function libraries, user structs, and class `super_index` parents (without pulling
/// unrelated data-table `BlueprintGeneratedClass` asset references like dino spawn lists).
fn extract_bp_dependency_packages(pkg: &Package) -> Vec<String> {
    let mut out = Vec::new();
    let resolve_root_pkg = |mut cur: i32| -> Option<String> {
        let mut depth = 0usize;
        while cur < 0 && depth < 16 {
            depth += 1;
            let idx = (-cur - 1) as usize;
            let parent = pkg.imports.get(idx)?;
            if parent.outer == 0 {
                let pkg_path = pkg.name(parent.object_name);
                if pkg_path.starts_with("/Game/") && !is_non_script_asset_path(&pkg_path) {
                    return Some(pkg_path);
                }
                return None;
            }
            cur = parent.outer;
        }
        None
    };

    // 1. Cross-package called functions, function libraries, and user-defined structs.
    for imp in &pkg.imports {
        let cls = pkg.name(imp.class_name);
        let is_callable_or_struct = cls.eq_ignore_ascii_case("Function")
            || cls.eq_ignore_ascii_case("UserDefinedStruct")
            || cls.eq_ignore_ascii_case("BlueprintFunctionLibrary");
        if is_callable_or_struct
            && let Some(p) = resolve_root_pkg(imp.outer)
        {
            out.push(p);
        }
    }

    // 2. Super-class inheritance parents for exported Blueprint classes.
    for exp in &pkg.exports {
        if exp.super_index < 0
            && let Some(p) = resolve_root_pkg(exp.super_index)
        {
            out.push(p);
        }
    }
    out
}

fn is_non_script_asset_path(vpath: &str) -> bool {
    let lower = vpath.to_ascii_lowercase();
    const SKIP_DIRS: &[&str] = &[
        "materials",
        "textures",
        "meshes",
        "animations",
        "audio",
        "sounds",
        "icons",
        "particles",
        "effects",
        "fx",
    ];
    SKIP_DIRS
        .iter()
        .any(|d| crate::cdo_compiler::name_has_token(&lower, d))
}

#[derive(Clone, Copy, Debug, Default)]
struct CookedClassInfo {
    takeoff: Option<crate::gameplay_world::flight::DeferredTakeoff>,
    use_bp_can_fly: Option<bool>,
    swim_profile: Option<crate::physics_bridge::water::SwimProfile>,
    kind_override: Option<ObjectKind>,
    stasis_range_mult: Option<f32>,
    max_walk_speed: Option<f32>,
    max_fly_speed: Option<f32>,
    max_swim_speed: Option<f32>,
    is_flyer: Option<bool>,
    is_water: Option<bool>,
    is_carnivore: Option<bool>,
    has_death_loot: Option<bool>,
    is_underground: Option<bool>,
    drag_weight: Option<f32>,
}

fn collect_umap_level_structures(
    vfs: &VirtualFs,
    pkg: &Package,
    stem_to_vpath: &HashMap<String, String>,
    class_cache: &mut HashMap<String, CookedClassInfo>,
    counts: &mut HashMap<String, usize>,
) {
    for exp in &pkg.exports {
        if exp.class >= 0 {
            continue;
        }
        let Some(cls_name) = pkg_obj_name(pkg, exp.class) else {
            continue;
        };
        if !cls_name.ends_with("_C") || ObjectKind::is_supply_crate_class(&cls_name) {
            continue;
        }
        let lower = cls_name.to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        let imp_idx = (-exp.class - 1) as usize;
        let explicit_vpath = pkg.imports.get(imp_idx).and_then(|imp| {
            let mut cur = imp.outer;
            for _ in 0..8 {
                if cur >= 0 {
                    break;
                }
                let pimp = pkg.imports.get((-cur - 1) as usize)?;
                if pimp.outer == 0 {
                    let pp = pkg.name(pimp.object_name);
                    if pp.starts_with("/Game/") {
                        return Some(normalize_bp_vpath(&pp));
                    }
                    return None;
                }
                cur = pimp.outer;
            }
            None
        });
        let info = resolve_cooked_class_chain(
            vfs,
            stem_to_vpath,
            stem,
            explicit_vpath.as_deref(),
            class_cache,
            0,
        );
        if info.kind_override == Some(ObjectKind::Structure) {
            *counts.entry(lower).or_insert(0) += 1;
        }
    }
}

/// Extracts cooked `APlayerStart` / `AShooterPlayerStart` world locations from a `.umap` package
/// by reading the `RelativeLocation` on each `PlayerStart`'s root `CapsuleComponent` / `SceneComponent`.
fn collect_umap_player_starts(pkg: &Package, bytes: &[u8], out: &mut Vec<[f32; 3]>) {
    let mut player_start_exports: HashSet<i32> = HashSet::new();
    for (ei, exp) in pkg.exports.iter().enumerate() {
        let Some(cls_name) = pkg_obj_name(pkg, exp.class) else {
            continue;
        };
        if crate::cdo_compiler::name_has_token(&cls_name, "playerstart") {
            player_start_exports.insert((ei + 1) as i32);
        }
    }
    if player_start_exports.is_empty() {
        return;
    }
    for exp in &pkg.exports {
        if !player_start_exports.contains(&exp.outer) {
            continue;
        }
        let Ok(data) = pkg.export_data(bytes, exp) else {
            continue;
        };
        let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
            continue;
        };
        let Some(props) = body.props else {
            continue;
        };
        for p in &props.props {
            if pkg.name(p.name).eq_ignore_ascii_case("RelativeLocation")
                && let Some(loc) = decode_vec3(&p.value)
            {
                out.push(loc);
                break;
            }
        }
    }
}

fn compute_unsaved_level_structures(
    world: &World,
    umap_counts: &HashMap<String, usize>,
) -> u32 {
    if umap_counts.is_empty() {
        return 0;
    }
    let mut saved_by_class: HashMap<String, usize> = HashMap::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id)
            || world.objects().kind_of(id) != Some(ObjectKind::Structure)
        {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else {
            continue;
        };
        let cls = world.names().resolve(cls_ref);
        if ObjectKind::is_supply_crate_class(&cls) {
            continue;
        }
        let unique = match world.objects().full_name(id, world.names()) {
            Some(path) if !path.is_empty() => seen_paths.insert(path.to_ascii_lowercase()),
            _ => true,
        };
        if unique {
            *saved_by_class.entry(cls.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }
    let mut unsaved = 0usize;
    for (cls, &umap_cnt) in umap_counts {
        let saved_cnt = saved_by_class.get(cls).copied().unwrap_or(0);
        unsaved += umap_cnt.saturating_sub(saved_cnt);
    }
    unsaved as u32
}

/// Resolves real UE4 `SuperStruct` inheritance chains (`PrimalDinoCharacter`, `PrimalStructure`,
/// `MissionDispatcher`, `PrimalStructureItemContainer_SupplyCrate`) and cooked CDO movement,
/// carnivore, and `NetworkAndStasisRangeMultiplier` values for all actor classes present in `world`.
fn resolve_cooked_world_classes_and_stasis(
    vfs: &VirtualFs,
    world: &mut World,
    gameplay: &mut GameplayWorld,
) -> (usize, usize, HashMap<String, String>, HashMap<String, CookedClassInfo>) {
    // 1. Collect unique actor class names currently in `world`.
    gameplay.deferred_takeoffs.clear();
    let mut class_names: HashSet<String> = HashSet::new();
    for id in world.objects().iter_ids() {
        if world.objects().location_of(id).is_none() {
            continue;
        }
        if let Some(cls_ref) = world.objects().class_of(id) {
            class_names.insert(world.names().resolve(cls_ref));
        }
    }
    if class_names.is_empty() {
        return (0, 0, HashMap::new(), HashMap::new());
    }

    // 2. Build a fast lowercase asset stem -> VFS path map once from `VirtualFs`.
    let mut stem_to_vpath: HashMap<String, String> = HashMap::new();
    for entry in vfs.list_prefix("/Game/") {
        let lower = entry.virtual_path.to_ascii_lowercase();
        if !lower.ends_with(".uasset") || is_non_script_asset_path(&lower) {
            continue;
        }
        let stem = lower
            .rsplit('/')
            .next()
            .unwrap_or(&lower)
            .trim_end_matches(".uasset");
        stem_to_vpath
            .entry(stem.to_string())
            .or_insert_with(|| entry.virtual_path.clone());
    }

    // 3. Memoized recursive resolver walking cooked `.uasset` `SuperStruct` chains.
    let mut cache: HashMap<String, CookedClassInfo> = HashMap::new();

    let mut kind_by_class: HashMap<String, ObjectKind> = HashMap::new();
    let mut stasis_loaded = 0usize;
    for cls in &class_names {
        let lower = cls.to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        let info = resolve_cooked_class_chain(vfs, &stem_to_vpath, stem, None, &mut cache, 0);
        if let Some(k) = info.kind_override {
            kind_by_class.insert(lower.clone(), k);
        }
        if let Some(mult) = info.stasis_range_mult
            && mult.is_finite()
            && mult > 0.0
        {
            gameplay.stasis_range_multipliers.insert(lower.clone(), mult);
            stasis_loaded += 1;
        }
        if info.kind_override == Some(ObjectKind::Dino)
            || crate::cdo_compiler::name_has_any_token(&lower, &["character_bp", "dino"])
        {
            let is_flyer = info.is_flyer.unwrap_or(false);
            let is_water = info.is_water.unwrap_or(false);
            let is_carn = info.is_carnivore.unwrap_or(false);
            let mut flags = 0u32;
            if is_flyer {
                flags |= DINO_FLAG_FLYER;
            }
            if is_water {
                flags |= DINO_FLAG_WATER;
            }
            if is_carn {
                flags |= DINO_FLAG_CARNIVORE;
            }
            // Every `APrimalDinoCharacter` inherits `MyInventoryComponent` (`UPrimalInventoryComponent.c:4956`)
            // and can drop a `DeathItemCache` structure when harvested unless its cooked CDO/component
            // sets `bPreventDropInventoryDeposit = true` (`UPrimalInventoryComponent.c:1736`).
            if info.has_death_loot.unwrap_or(true) {
                flags |= DINO_FLAG_DEATH_LOOT;
            }
            if info.is_underground.unwrap_or(false) {
                flags |= DINO_FLAG_UNDERGROUND;
            }
            if flags != 0 {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_FLAGS_PREFIX}{lower}"), flags as f32);
            }
            let cooked_speed = if is_flyer {
                Some(info.max_fly_speed.unwrap_or(580.0).clamp(260.0, 820.0) * 0.96)
            } else if is_water {
                info.max_swim_speed
                    .or(info.max_walk_speed)
                    .map(|s| s.clamp(90.0, 750.0) * 0.96)
            } else {
                info.max_walk_speed
                    .map(|s| s.clamp(65.0, 680.0) * if is_carn { 1.15 } else { 0.98 })
            };
            if let Some(sp) = cooked_speed
                && sp.is_finite()
                && sp > 0.0
            {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_SPEED_PREFIX}{lower}"), sp);
            }
            if let Some(dw) = info.drag_weight
                && dw.is_finite()
                && dw > 0.0
            {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_DRAG_WEIGHT_PREFIX}{lower}"), dw);
            }
        }
    }

    // 4. Reclassify any actors in `world` whose cooked `SuperStruct` specifies `Dino` or `Structure`.
    let mut reclassified = 0usize;
    let ids: Vec<_> = world.objects().iter_ids().collect();
    for id in ids {
        if world.objects().location_of(id).is_none() {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else {
            continue;
        };
        let lower = world.names().resolve(cls_ref).to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        if let Some(takeoff) = cache.get(stem).and_then(|info| info.takeoff) {
            gameplay.deferred_takeoffs.insert(id, takeoff);
        }
        if let Some(&target_kind) = kind_by_class.get(&lower)
            && world.objects().kind_of(id) != Some(target_kind)
            && world.objects_mut().set_kind(id, target_kind)
        {
            reclassified += 1;
        }
    }

    (reclassified, stasis_loaded, stem_to_vpath, cache)
}

fn resolve_cooked_class_chain(
    vfs: &VirtualFs,
    stem_to_vpath: &HashMap<String, String>,
    stem: &str,
    explicit_vpath: Option<&str>,
    cache: &mut HashMap<String, CookedClassInfo>,
    depth: usize,
) -> CookedClassInfo {
    if depth >= 16 {
        return CookedClassInfo::default();
    }
    let cache_key = explicit_vpath
        .map(|p| p.to_ascii_lowercase())
        .unwrap_or_else(|| stem.to_string());
    if let Some(&cached) = cache.get(&cache_key) {
        return cached;
    }
    // A resolved AShooterCharacter parent must not fall through to the
    // generic native actor downgrade and lose the saved survivor's status.
    if stem == "shootercharacter" || stem == "primaldinocharacter" {
        let info = CookedClassInfo {
            kind_override: Some(if stem == "shootercharacter" { ObjectKind::Character } else { ObjectKind::Dino }),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }
    // Match all 31 native C++ `APrimalStructure*` subclasses PLUS `AMissionDispatcher`
    // (verified from Wildcard's decompile `AMissionDispatcher.c:688,892,2433`: inherits directly
    // from `APrimalStructure`), while excluding non-actor `UPrimalStructure*`.
    if stem == "missiondispatcher"
        || (stem.starts_with("primalstructure")
            && stem != "primalstructuresettings"
            && stem != "primalstructuretooltipwidget")
    {
        let info = CookedClassInfo {
            kind_override: Some(ObjectKind::Structure),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }
    // Native non-dino, non-structure engine base classes (e.g. `AActor`, `AInfo`, `AGameMode`):
    // explicitly return `ObjectKind::Object` so false-positive substring guesses from `ark-world`
    // (like Extinction's `ElementWall_Horde_C` -> `AActor`) are downgraded cleanly.
    if matches!(
        stem,
        "actor" | "info" | "gamemode" | "gamestate" | "daycyclemanager" | "hordecratemanager"
    ) {
        let info = CookedClassInfo {
            kind_override: Some(ObjectKind::Object),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }

    let resolved_vpath = explicit_vpath
        .filter(|p| vfs.resolve(p).is_some())
        .map(str::to_string)
        .or_else(|| stem_to_vpath.get(stem).cloned());
    let Some(vpath) = resolved_vpath else {
        let info = CookedClassInfo::default();
        cache.insert(cache_key, info);
        return info;
    };
    let Ok(bytes) = vfs.read_bytes(&vpath) else {
        return CookedClassInfo::default();
    };
    let Ok(pkg) = Package::read(&bytes) else {
        return CookedClassInfo::default();
    };

    let mut own = CookedClassInfo::default();
    let mut parent_stem: Option<String> = None;
    let mut parent_vpath: Option<String> = None;

    for exp in &pkg.exports {
        let exp_cls = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
        let exp_name = pkg.name(exp.object_name);

        // Read cooked CDO properties (`NetworkAndStasisRangeMultiplier`, flyer/water/carnivore).
        if exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            own.swim_profile = crate::physics_bridge::water::SwimProfile::read(&pkg, &bytes, &props);
            let mut suppress_wild_hunting = false;
            for p in &props.props {
                let pname = pkg.name(p.name);
                if pname.eq_ignore_ascii_case("NetworkAndStasisRangeMultiplier") {
                    if let PkgValue::F32(bits) = p.value {
                        let v = f32::from_bits(bits);
                        if v.is_finite() && v > 0.0 {
                            own.stasis_range_mult = Some(v);
                        }
                    }
                } else if pname.eq_ignore_ascii_case("bUseBP_CanFly") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.use_bp_can_fly = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsFlyerDino") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_flyer = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsWaterDino") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_water = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsCarnivore") {
                    // Use explicit cooked CDO `bIsCarnivore` (inherited along `SuperStruct`), NOT
                    // `DinoSettingsClass`: passive/neutral meat-eaters (`Kairuku`, `Ptero`, `Dimorph`,
                    // `Compy`, `Pelagornis`, `SpaceDolphin`, `MilkGlider`) carry `DinoSettings_Carnivore_*`
                    // for taming diet while their cooked CDO leaves `bIsCarnivore` false.
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_carnivore = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIgnoreTargetingCarnivores") {
                    if let ark_package::props::Tag::Bool(b) = p.tag
                        && b != 0
                    {
                        suppress_wild_hunting = true;
                    }
                } else if pname.eq_ignore_ascii_case("TargetingTeamNameOverride") {
                    // Species whose cooked targeting team is `Herbivore_Water_Large`
                    // (`Basilosaurus`) or `NonViolent` do not hunt wild dinos even when
                    // `bIsCarnivore` is true.
                    let team_str = match &p.value {
                        PkgValue::Name(nr) => Some(pkg.name(*nr)),
                        PkgValue::Str(s) => Some(s.to_string_lossy()),
                        _ => None,
                    };
                    if let Some(ts) = team_str {
                        let tl = ts.to_ascii_lowercase();
                        // `TargetingTeamNameOverride` values like `Herbivore_Water_Large`
                        // (`Basilosaurus`), `NonViolent`, or `Carnivore_Water_PlayerOrTamed`
                        // (`Angler`, `Eel`, `Salmon`) do not hunt wild dinos even when
                        // `bIsCarnivore` is true.
                        if crate::cdo_compiler::name_has_any_token(
                            &tl,
                            &["herbivore", "nonviolent", "playerortamed", "playeronly"],
                        ) {
                            suppress_wild_hunting = true;
                        }
                    }
                } else if pname.eq_ignore_ascii_case("DragWeight") {
                    if let PkgValue::F32(bits) = p.value {
                        let v = f32::from_bits(bits);
                        if v.is_finite() && v > 0.0 {
                            own.drag_weight = Some(v);
                        }
                    }
                } else if pname.eq_ignore_ascii_case("isUnderground")
                    || pname.eq_ignore_ascii_case("bIsUnderground")
                    || pname.eq_ignore_ascii_case("bIsBurrowed")
                {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_underground = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("DeathInventoryTemplates") {
                    let non_empty = match &p.value {
                        PkgValue::Array(items) => !items.is_empty(),
                        PkgValue::Object(ref_idx) => *ref_idx != 0,
                        _ => true,
                    };
                    if non_empty {
                        own.has_death_loot = Some(true);
                    }
                }
            }
            if suppress_wild_hunting {
                own.is_carnivore = Some(false);
            }
        }

        // Read cooked `DinoDropInventoryComponent_*` / `MyInventoryComponent` subobjects
        // (`UPrimalInventoryComponent.c:1736,4956`): check `bPreventDropInventoryDeposit`.
        if crate::cdo_compiler::name_has_token(&exp_cls, "inventory")
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                let pname = pkg.name(p.name);
                if pname.eq_ignore_ascii_case("bPreventDropInventoryDeposit")
                    && let ark_package::props::Tag::Bool(b) = p.tag
                    && b != 0
                {
                    own.has_death_loot = Some(false);
                }
            }
        }

        // Read cooked `CharacterMovementComponent` (`CharMoveComp`) speeds.
        if (exp_name.eq_ignore_ascii_case("CharMoveComp")
            || crate::cdo_compiler::name_has_token(&exp_cls, "movement"))
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                let pname = pkg.name(p.name);
                if let PkgValue::F32(bits) = p.value {
                    let v = f32::from_bits(bits);
                    if v.is_finite() && v > 0.0 {
                        if pname.eq_ignore_ascii_case("MaxWalkSpeed") {
                            own.max_walk_speed = Some(v);
                        } else if pname.eq_ignore_ascii_case("MaxFlySpeed") {
                            own.max_fly_speed = Some(v);
                        } else if pname.eq_ignore_ascii_case("MaxSwimSpeed") {
                            own.max_swim_speed = Some(v);
                        }
                    }
                }
            }
        }

        // Find the `BlueprintGeneratedClass` export's `super_index` parent name + exact package path.
        if exp.super_index < 0
            && parent_stem.is_none()
            && exp_cls.eq_ignore_ascii_case("BlueprintGeneratedClass")
        {
            let imp_idx = (-exp.super_index - 1) as usize;
            if let Some(imp) = pkg.imports.get(imp_idx) {
                let raw = pkg.name(imp.object_name).to_ascii_lowercase();
                let cleaned = raw.strip_suffix("_c").unwrap_or(&raw).to_string();
                let mut cur = imp.outer;
                let mut outer_hops = 0usize;
                while cur < 0 && outer_hops < 8 {
                    outer_hops += 1;
                    let Some(pimp) = pkg.imports.get((-cur - 1) as usize) else {
                        break;
                    };
                    if pimp.outer == 0 {
                        let pp = pkg.name(pimp.object_name);
                        if pp.starts_with("/Game/") {
                            parent_vpath = Some(normalize_bp_vpath(&pp));
                        }
                        break;
                    }
                    cur = pimp.outer;
                }
                if cleaned != stem
                    || parent_vpath
                        .as_deref()
                        .is_some_and(|pv| !pv.eq_ignore_ascii_case(&vpath))
                {
                    parent_stem = Some(cleaned);
                }
            }
        }
    }

    // Insert placeholder first to break any unexpected cycles.
    cache.insert(cache_key.clone(), own);

    let parent_info = parent_stem
        .as_deref()
        .map(|ps| {
            resolve_cooked_class_chain(
                vfs,
                stem_to_vpath,
                ps,
                parent_vpath.as_deref(),
                cache,
                depth + 1,
            )
        })
        .unwrap_or_default();

    // If this Blueprint resolved cleanly to a native `/Script/*` C++ parent (`parent_vpath.is_none()`)
    // that is NOT a `PrimalDinoCharacter` or `PrimalStructure`/`MissionDispatcher` (e.g. Extinction's
    // `ElementWall_Horde_C` -> `AActor` / `ADestructibleActor`), explicitly classify it as
    // `ObjectKind::Object` so `ark-world`'s substring guess (`"Wall"` -> `Structure`) is downgraded.
    let resolved_kind = own.kind_override.or(parent_info.kind_override).or_else(|| {
        (parent_stem.is_some() && parent_vpath.is_none()).then_some(ObjectKind::Object)
    });

    let is_flyer = own.is_flyer.or(parent_info.is_flyer);
    let use_bp_can_fly = own.use_bp_can_fly.or(parent_info.use_bp_can_fly);
    // Resolve only the actual class's event graph. A child may replace
    // either BeginPlay or a virtual call anywhere along its path.
    let takeoff = if resolved_kind == Some(ObjectKind::Dino) && is_flyer == Some(true)
        && use_bp_can_fly != Some(true)
    {
        crate::gameplay_world::flight::deferred_takeoff(&pkg, &bytes)
    } else {
        None
    };
    let info = CookedClassInfo {
        takeoff,
        use_bp_can_fly,
        swim_profile: own.swim_profile,
        kind_override: resolved_kind,
        stasis_range_mult: own.stasis_range_mult.or(parent_info.stasis_range_mult),
        max_walk_speed: own.max_walk_speed.or(parent_info.max_walk_speed),
        max_fly_speed: own.max_fly_speed.or(parent_info.max_fly_speed),
        max_swim_speed: own.max_swim_speed.or(parent_info.max_swim_speed),
        is_flyer,
        is_water: own.is_water.or(parent_info.is_water),
        is_carnivore: own.is_carnivore.or(parent_info.is_carnivore),
        has_death_loot: own.has_death_loot.or(parent_info.has_death_loot),
        is_underground: own.is_underground.or(parent_info.is_underground),
        drag_weight: own.drag_weight.or(parent_info.drag_weight),
    };
    cache.insert(cache_key, info);
    info
}

fn pkg_obj_name(pkg: &Package, idx: i32) -> Option<String> {
    if idx > 0 {
        pkg.exports
            .get((idx - 1) as usize)
            .map(|e| pkg.name(e.object_name))
    } else if idx < 0 {
        pkg.imports
            .get((-idx - 1) as usize)
            .map(|i| pkg.name(i.object_name))
    } else {
        None
    }
}

fn decode_vec3(val: &PkgValue) -> Option<[f32; 3]> {
    match val {
        PkgValue::Binary(b) if b.len() >= 12 => Some([
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        ]),
        _ => None,
    }
}

/// Extracts real cooked `ASupplyCrateSpawningVolume` and `ANPCZoneManager` actors from the
/// map's `*SupplyDrops*.umap`, `*DinoSpawns*.umap`, and persistent `<Map>.umap` sublevels.
fn extract_cooked_world_spawners(
    vfs: &VirtualFs,
    map_name: &str,
) -> (Vec<SupplyCrateVolumeSpec>, Vec<CookedNpcZoneSpec>) {
    let mut candidate_umaps: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let persistent_file = format!("{}.umap", map_name.to_ascii_lowercase());

    for prefix in map_content_prefixes(map_name) {
        let pfx_lower = prefix.to_ascii_lowercase();
        for entry in vfs.list_prefix(&prefix) {
            let lower = entry.virtual_path.to_ascii_lowercase();
            if !lower.starts_with(&pfx_lower) || !lower.ends_with(".umap") {
                continue;
            }
            let file_name = lower.rsplit('/').next().unwrap_or(&lower);
            if (file_name == persistent_file
                || crate::cdo_compiler::name_has_any_token(
                    &lower,
                    &[
                        "supplydrop",
                        "supplycrate",
                        "supply_crate",
                        "dinospawn",
                        "pgs_explorernotes",
                        "pgs_dinos",
                        "cave",
                        "cavern",
                        "dungeon",
                        "obelisk",
                        "crater_forest",
                        "underwater",
                    ],
                ))
                && seen.insert(lower)
            {
                candidate_umaps.push(entry.virtual_path.clone());
            }
        }
    }
    for root in [
        format!("/Game/Maps/{map_name}.umap"),
        format!("/Game/Maps/{map_name}/{map_name}.umap"),
        format!("/Game/Mods/{map_name}/{map_name}.umap"),
    ] {
        let lower = root.to_ascii_lowercase();
        if vfs.read_bytes(&root).is_ok() && seen.insert(lower) {
            candidate_umaps.push(root);
        }
    }

    let mut crate_volumes = Vec::new();
    let mut npc_zones = Vec::new();

    for vpath in &candidate_umaps {
        let Ok(bytes) = vfs.read_bytes(vpath) else {
            continue;
        };
        if bytes.len() > 128 * 1024 * 1024 {
            continue;
        }
        let Ok(pkg) = Package::read(&bytes) else {
            continue;
        };

        // Pass 1: Gather actor world locations from child SceneComponent `RelativeLocation`s.
        let mut actor_locs: HashMap<i32, [f32; 3]> = HashMap::new();
        let mut bee_points: Vec<[f32; 3]> = Vec::new();
        for (ei, exp) in pkg.exports.iter().enumerate() {
            let cls_name = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
            if !crate::cdo_compiler::name_has_any_token(&cls_name, &["component", "scene"]) {
                continue;
            }
            let Ok(data) = pkg.export_data(&bytes, exp) else {
                continue;
            };
            let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                continue;
            };
            let Some(props) = body.props else {
                continue;
            };
            for p in &props.props {
                if pkg.name(p.name).eq_ignore_ascii_case("RelativeLocation")
                    && let Some(loc) = decode_vec3(&p.value)
                {
                    if exp.outer > 0 {
                        actor_locs.entry(exp.outer).or_insert(loc);
                        if let Some(outer_exp) = pkg.exports.get((exp.outer - 1) as usize) {
                            let oname = pkg.name(outer_exp.object_name).to_ascii_lowercase();
                            if crate::cdo_compiler::name_has_token(&oname, "bee") {
                                bee_points.push(loc);
                            }
                        }
                    }
                    let self_idx = (ei + 1) as i32;
                    actor_locs.entry(self_idx).or_insert(loc);
                }
            }
        }

        // Pass 2: Extract `SupplyCrateSpawningVolume` and `NPCZoneManager` exports.
        let mut bee_zone_idx = 0usize;
        for (ei, exp) in pkg.exports.iter().enumerate() {
            let exp_idx = (ei + 1) as i32;
            let cls_name = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
            let obj_name = pkg.name(exp.object_name);

            if crate::cdo_compiler::name_has_token(&cls_name, "SupplyCrateSpawningVolume") {
                let Ok(data) = pkg.export_data(&bytes, exp) else {
                    continue;
                };
                let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                    continue;
                };
                let Some(props) = body.props else {
                    continue;
                };
                let mut max_num_crates = 1u32;
                let mut delay_first_min = 30.0f32;
                let mut delay_first_max = 90.0f32;
                let mut saw_delay_min = false;
                let mut saw_delay_max = false;
                let mut interval_min = 60.0f32;
                let mut interval_max = 150.0f32;
                let mut saw_iv_min = false;
                let mut saw_iv_max = false;
                let mut spawn_points: Vec<[f32; 3]> = Vec::new();
                let mut crate_classes: Vec<String> = Vec::new();

                for p in &props.props {
                    let pname = pkg.name(p.name);
                    if pname.eq_ignore_ascii_case("MaxNumCrates") {
                        if let PkgValue::I32(v) = p.value {
                            max_num_crates = v.max(0) as u32;
                        }
                    } else if pname.eq_ignore_ascii_case("DelayBeforeFirstCrate") {
                        if let PkgValue::F32(b) = p.value {
                            delay_first_min = f32::from_bits(b);
                            saw_delay_min = true;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxDelayBeforeFirstCrate") {
                        if let PkgValue::F32(b) = p.value {
                            delay_first_max = f32::from_bits(b);
                            saw_delay_max = true;
                        }
                    } else if pname.eq_ignore_ascii_case("IntervalBetweenCrateSpawns") {
                        if let PkgValue::F32(b) = p.value {
                            interval_min = f32::from_bits(b);
                            saw_iv_min = true;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxIntervalBetweenCrateSpawns") {
                        if let PkgValue::F32(b) = p.value {
                            interval_max = f32::from_bits(b);
                            saw_iv_max = true;
                        }
                    } else if pname.eq_ignore_ascii_case("LinkedSpawnPointEntries") {
                        if let PkgValue::Array(items) = &p.value {
                            for item in items {
                                if let PkgValue::Struct(sp) = item {
                                    for f in &sp.props {
                                        if let PkgValue::Object(ref_idx) = f.value
                                            && let Some(&loc) = actor_locs.get(&ref_idx)
                                        {
                                            spawn_points.push(loc);
                                        }
                                    }
                                }
                            }
                        }
                    } else if pname.eq_ignore_ascii_case("LinkedSupplyCrateEntries")
                        && let PkgValue::Array(items) = &p.value
                    {
                        for item in items {
                            if let PkgValue::Struct(sp) = item {
                                for f in &sp.props {
                                    if let PkgValue::Object(ref_idx) = f.value
                                        && let Some(cn) = pkg_obj_name(&pkg, ref_idx)
                                        && crate::cdo_compiler::name_has_any_token(&cn, &["supplycrate", "artifactcrate"])
                                    {
                                        crate_classes.push(cn);
                                    }
                                }
                            }
                        }
                    }
                }
                if saw_delay_min && !saw_delay_max {
                    delay_first_max = delay_first_min;
                }
                if saw_iv_min && !saw_iv_max {
                    interval_max = interval_min;
                }
                if spawn_points.is_empty()
                    && let Some(&loc) = actor_locs.get(&exp_idx)
                {
                    spawn_points.push(loc);
                }
                let lower_name = obj_name.to_ascii_lowercase();
                let is_artifact = crate::cdo_compiler::name_has_token(&lower_name, "artifact")
                    || crate_classes
                        .iter()
                        .any(|c| crate::cdo_compiler::name_has_token(c, "artifact"));
                let instantaneous = is_artifact
                    || delay_first_max <= 2.5
                    || crate::cdo_compiler::name_has_any_token(&lower_name, &["cave", "dungeon", "underwater"])
                    || crate_classes.iter().any(|c| {
                        crate::cdo_compiler::name_has_any_token(
                            c,
                            &["cave", "dungeon", "instant", "space", "chest", "dam", "ocean"],
                        )
                    });
                crate_volumes.push(SupplyCrateVolumeSpec {
                    volume_name: obj_name,
                    crate_classes,
                    max_num_crates,
                    delay_first_min,
                    delay_first_max,
                    interval_min,
                    interval_max,
                    instantaneous,
                    is_artifact,
                    spawn_points,
                });
            } else if crate::cdo_compiler::name_has_token(&cls_name, "HordeCrateManager") {
                // Extinction `AHordeCrateManager` (`HordeCrateManager_Extinction_C` in
                // `Ext_SupplyCrates.umap`): periodically deploys Orbital Supply Drops (OSDs)
                // descending from orbit (~800 km / 27,500 cm/s over ~29 s).
                let pt = actor_locs.get(&exp_idx).copied().unwrap_or([0.0, 0.0, -30_000.0]);
                crate_volumes.push(SupplyCrateVolumeSpec {
                    volume_name: obj_name,
                    crate_classes: vec![
                        "SupplyCrate_Base_Horde_Easy_C".into(),
                        "SupplyCrate_Base_Horde_Medium_C".into(),
                        "SupplyCrate_Base_Horde_Hard_C".into(),
                    ],
                    max_num_crates: 2,
                    delay_first_min: 115.0,
                    delay_first_max: 145.0,
                    interval_min: 120.0,
                    interval_max: 165.0,
                    instantaneous: false,
                    is_artifact: false,
                    spawn_points: vec![pt],
                });
            } else if crate::cdo_compiler::name_has_token(&cls_name, "NPCZoneManager") {
                let Ok(data) = pkg.export_data(&bytes, exp) else {
                    continue;
                };
                let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                    continue;
                };
                let Some(props) = body.props else {
                    continue;
                };
                let mut min_desired = -1i32;
                let mut max_num_npc = 2i32;
                let mut inc_min = 60.0f32;
                let mut inc_max = 120.0f32;
                let mut force_in_editor = false;
                let mut container_name = String::new();
                let mut zone_loc = actor_locs.get(&exp_idx).copied();

                for p in &props.props {
                    let pname = pkg.name(p.name);
                    if pname.eq_ignore_ascii_case("bForceInEditor") {
                        if let ark_package::props::Tag::Bool(b) = p.tag {
                            force_in_editor = b != 0;
                        }
                    } else if pname.eq_ignore_ascii_case("MinDesiredNumberOfNPC") {
                        if let PkgValue::I32(v) = p.value {
                            min_desired = v;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxNumberOfNPC") {
                        if let PkgValue::I32(v) = p.value {
                            max_num_npc = v;
                        }
                    } else if pname.eq_ignore_ascii_case("TheIncreaseNPCInterval") {
                        if let PkgValue::F32(b) = p.value {
                            inc_min = f32::from_bits(b);
                        }
                    } else if pname.eq_ignore_ascii_case("TheIncreaseNPCIntervalMax") {
                        if let PkgValue::F32(b) = p.value {
                            inc_max = f32::from_bits(b);
                        }
                    } else if pname.eq_ignore_ascii_case("NPCSpawnEntriesContainerObject") {
                        if let PkgValue::Object(ref_idx) = p.value
                            && let Some(cn) = pkg_obj_name(&pkg, ref_idx)
                        {
                            container_name = cn;
                        }
                    } else if zone_loc.is_none()
                        && (pname.eq_ignore_ascii_case("LinkedZoneVolumes")
                            || pname.eq_ignore_ascii_case("LinkedSpawnVolumes"))
                        && let PkgValue::Array(items) = &p.value
                    {
                        for item in items {
                            if let PkgValue::Object(ref_idx) = item
                                && let Some(&loc) = actor_locs.get(ref_idx)
                            {
                                zone_loc = Some(loc);
                                break;
                            }
                        }
                    }
                }

                let lower_name = obj_name.to_ascii_lowercase();
                let lower_cont = container_name.to_ascii_lowercase();
                let is_bee_zone = crate::cdo_compiler::name_has_token(&lower_name, "bee")
                    || crate::cdo_compiler::name_has_token(&lower_cont, "bee");
                let loc = zone_loc.unwrap_or_else(|| {
                    if is_bee_zone && !bee_points.is_empty() {
                        let p = bee_points[bee_zone_idx % bee_points.len()];
                        bee_zone_idx += 1;
                        p
                    } else {
                        [0.0, 0.0, 0.0]
                    }
                });
                let spawn_class = if is_bee_zone {
                    "Bee_Queen_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_any_token(&lower_cont, &["water", "ocean"]) {
                    "Coel_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_token(&lower_cont, "cave") {
                    "SpiderS_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_token(&lower_cont, "beaver") {
                    "Beaver_Character_BP_C".to_string()
                } else {
                    "Dodo_Character_BP_C".to_string()
                };
                // `ANPCZoneManager` C++ constructor (`0x003aafd2`) defaults `MinDesiredNumberOfNPC`
                // to `-1`, meaning use `MaxNumberOfNPC` (2 on small Bee zones, >=10 on BeeRedwood).
                let effective_desired = if min_desired > 0 {
                    if is_bee_zone && min_desired == 1 {
                        max_num_npc.clamp(2, 4) as u32
                    } else {
                        min_desired as u32
                    }
                } else if min_desired == 0 {
                    0
                } else if is_bee_zone {
                    max_num_npc.clamp(2, 4) as u32
                } else {
                    max_num_npc.clamp(1, 80) as u32
                };
                if effective_desired > 0 {
                    // Non-editor BeeZoneManagers (TheIsland) use fast 32.5 s initial-wave refill
                    // even when cooked `TheIncreaseNPCInterval` is 10000 s (post-cap interval);
                    // `bForceInEditor=true` BeeZoneManagers (Gen2) keep their 10000 s marker so
                    // empty-phase stays quiet.
                    let eff_inc_min = if is_bee_zone && !force_in_editor {
                        inc_min.min(60.0)
                    } else {
                        inc_min
                    };
                    npc_zones.push(CookedNpcZoneSpec {
                        zone_name: obj_name,
                        location: loc,
                        min_desired_npc: effective_desired,
                        increase_interval_min: eff_inc_min,
                        increase_interval_max: inc_max.max(eff_inc_min),
                        is_bee_zone,
                        spawn_class,
                    });
                }
            }
        }
    }

    (crate_volumes, npc_zones)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_structure_chain_and_unsaved_level_structure_dedup() {
        let vfs = VirtualFs::new();
        let stems = HashMap::new();
        let mut cache = HashMap::new();
        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "shootercharacter", None, &mut cache, 0).kind_override,
            Some(ObjectKind::Character)
        );

        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "primaldinocharacter", None, &mut cache, 0)
                .kind_override,
            Some(ObjectKind::Dino)
        );
        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "missiondispatcher", None, &mut cache, 0)
                .kind_override,
            Some(ObjectKind::Structure)
        );
        assert_eq!(
            resolve_cooked_class_chain(
                &vfs,
                &stems,
                "primalstructureitemcontainer",
                None,
                &mut cache,
                0
            )
            .kind_override,
            Some(ObjectKind::Structure)
        );
        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "primalstructuresettings", None, &mut cache, 0)
                .kind_override,
            None
        );

        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "actor", None, &mut cache, 0).kind_override,
            Some(ObjectKind::Object)
        );
        assert_eq!(
            resolve_cooked_class_chain(&vfs, &stems, "hordecratemanager", None, &mut cache, 0)
                .kind_override,
            Some(ObjectKind::Object)
        );
        assert!(package_has_safe_physx_headers(&[]));

        let mut world = World::new();
        let oil = world.spawn_actor("OilVein_Base_BP_C", [0.0; 6]);
        let _ = world.objects_mut().set_kind(oil, ObjectKind::Structure);
        let term = world.spawn_actor("TributeTerminal_Blue_C", [100.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let _ = world.objects_mut().set_kind(term, ObjectKind::Structure);

        let mut umap_counts = HashMap::new();
        umap_counts.insert("oilvein_base_bp_c".into(), 1);
        umap_counts.insert("tributeterminal_blue_c".into(), 1);
        umap_counts.insert("venusflytrap_bp_c".into(), 494);
        umap_counts.insert("missiondispatcher_gen2_c".into(), 28);
        assert_eq!(compute_unsaved_level_structures(&world, &umap_counts), 522);
    }
}
