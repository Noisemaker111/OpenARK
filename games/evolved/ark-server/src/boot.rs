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

mod bpvm_bind;
mod world_spawners;
use bpvm_bind::{bind_bpvm_from_runtime, is_non_script_asset_path, normalize_bp_vpath};
use world_spawners::{
    CookedClassInfo, collect_umap_level_structures, collect_umap_player_starts,
    compute_unsaved_level_structures, extract_cooked_world_spawners,
    resolve_cooked_world_classes_and_stasis,
};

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
            physics.apply_foliage_visibility(&resolved_foliage);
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
        && (env_truthy("OPENARK_STEAM_MASTER") || !launch.no_steam_auth)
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
    let mut inline_mesh_shapes: HashMap<String, ShapeId> = HashMap::new();
    let mut foliage_body_groups: Vec<crate::physics_bridge::FoliageBodyGroup> = Vec::new();
    let mut walkable_overrides: Vec<(u32, u32, f32, f32)> = Vec::new();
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
        let Ok((bytes, used_seek_free_override)) = read_umap_bytes_for_physics(vfs, vpath) else {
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
                if bs.owner_class == "StaticMesh" {
                    // Seek-free `.umap` packages inline `UStaticMesh` collision in mesh-local
                    // space. Cache by short mesh name so Static/Instanced components resolve it
                    // at their real world transforms instead of dumping it at world origin.
                    let has_geom = !bs.agg_geom.spheres.is_empty()
                        || !bs.agg_geom.boxes.is_empty()
                        || !bs.agg_geom.capsules.is_empty()
                        || bs.cooked_physx.as_ref().is_some_and(|c| {
                            c.tri_mesh.is_some() || c.convex_meshes.iter().any(Option::is_some)
                        });
                    if has_geom && !bs.owner_name.is_empty() {
                        let key = short_mesh_key(&bs.owner_name);
                        if !inline_mesh_shapes.contains_key(&key) {
                            let shape_id = builder.geometry_mut().add_body_setup(bs);
                            inline_mesh_shapes.insert(key, shape_id);
                        }
                    }
                    continue;
                }
                if bs.owner_class == "DestructibleMesh" {
                    continue;
                }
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
                let shape_opt = resolve_mesh_shape(
                    vfs,
                    &sm.mesh_path,
                    &mut builder,
                    &mut mesh_shape_cache,
                    &inline_mesh_shapes,
                );
                if let Some(shape_id) = shape_opt
                    && builder.add_body(shape_id, sm.transform, sm.filter, next_user_id)
                {
                    next_user_id = next_user_id.wrapping_add(1);
                    static_meshes_loaded += 1;
                }
            }
            let sublevel_lower = {
                let stem = vpath.rsplit('/').next().unwrap_or(vpath);
                let stem = stem
                    .strip_suffix(".umap")
                    .or_else(|| stem.strip_suffix(".UMAP"))
                    .unwrap_or(stem);
                stem.to_ascii_lowercase()
            };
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
                    resolve_mesh_shape(
                        vfs,
                        &ism.mesh_path,
                        &mut builder,
                        &mut mesh_shape_cache,
                        &inline_mesh_shapes,
                    )
                };
                let filter = ism.filter;
                let ov_wz = ism.override_walkable_floor_z;
                let pov_wz = ism.player_override_walkable_floor_z;
                let mut body_ranges: Vec<(u32, u32, u32)> = Vec::new();
                for (inst_idx, inst_xf) in ism.instances.into_iter().enumerate() {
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
                        let idx_u32 = inst_idx as u32;
                        if let Some(last) = body_ranges.last_mut()
                            && last.0.wrapping_add(last.2) == idx_u32
                            && last.1.wrapping_add(last.2) == next_user_id
                        {
                            last.2 += 1;
                        } else {
                            body_ranges.push((idx_u32, next_user_id, 1));
                        }
                        next_user_id = next_user_id.wrapping_add(1);
                        instanced_meshes_loaded += 1;
                    }
                }
                if !body_ranges.is_empty() && (ov_wz != 0.0 || pov_wz != 0.0) {
                    for &(_, first_uid, count) in &body_ranges {
                        if let Some(last) = walkable_overrides.last_mut()
                            && last.0.wrapping_add(last.1) == first_uid
                            && last.2 == ov_wz
                            && last.3 == pov_wz
                        {
                            last.1 += count;
                        } else {
                            walkable_overrides.push((first_uid, count, ov_wz, pov_wz));
                        }
                    }
                }
                if !body_ranges.is_empty() && !ism.export_name.is_empty() {
                    foliage_body_groups.push(crate::physics_bridge::FoliageBodyGroup {
                        sublevel_lower: sublevel_lower.clone(),
                        component_lower: ism.export_name.to_ascii_lowercase(),
                        ranges: body_ranges,
                    });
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
        // Seek-free submaps inline meshes past 128 MiB, so fall back to their compact
        // `BaseContent` copy when present instead of dropping metadata/foliage bindings.
        let meta_bytes_owned;
        let meta_bytes: Option<&[u8]> = if bytes.len() <= 128 * 1024 * 1024 {
            Some(&bytes)
        } else if used_seek_free_override {
            meta_bytes_owned = vfs.read_bytes(vpath).ok().filter(|b| b.len() <= 128 * 1024 * 1024);
            meta_bytes_owned.as_deref()
        } else {
            None
        };
        if let Some(meta_bytes) = meta_bytes
            && let Ok(pkg) = Package::read(meta_bytes)
        {
            collect_umap_level_structures(
                vfs,
                &pkg,
                stem_to_vpath,
                class_cache,
                level_struct_counts,
            );
            collect_umap_player_starts(&pkg, meta_bytes, player_starts);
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
                    meta_bytes,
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
    .with_navmesh_indexed(navmesh_tiles_indexed)
    .with_foliage_body_groups(foliage_body_groups)
    .with_walkable_overrides(walkable_overrides);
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

/// Reads a `.umap` package for physics/navmesh extraction, preferring self-contained
/// `SeekFreeContent` over un-inlined `BaseContent` (while still letting mods win).
/// Returns `(bytes, used_seek_free_override)`.
fn read_umap_bytes_for_physics(vfs: &VirtualFs, virtual_path: &str) -> Result<(Vec<u8>, bool), String> {
    let entry = vfs
        .resolve(virtual_path)
        .ok_or_else(|| format!("VFS path not found: {virtual_path}"))?;
    if matches!(entry.layer, VfsLayer::BaseContent)
        && let Some(seek_free) = vfs
            .shadowed_entries(virtual_path)
            .iter()
            .find(|e| matches!(e.layer, VfsLayer::SeekFreeContent))
    {
        return seek_free.read_bytes().map(|b| (b, true));
    }
    entry.read_bytes().map(|b| (b, false))
}

fn short_mesh_key(mesh_path: &str) -> String {
    mesh_path
        .rsplit(['.', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(mesh_path)
        .to_ascii_lowercase()
}

fn resolve_mesh_shape(
    vfs: &VirtualFs,
    mesh_path: &str,
    builder: &mut StaticSceneBuilder,
    cache: &mut HashMap<String, Option<ShapeId>>,
    inline_mesh_shapes: &HashMap<String, ShapeId>,
) -> Option<ShapeId> {
    if mesh_path.is_empty() {
        return None;
    }
    let key = mesh_path.to_ascii_lowercase();
    if let Some(&Some(cached)) = cache.get(&key) {
        return Some(cached);
    }
    let short_key = short_mesh_key(mesh_path);
    if let Some(&shape_id) = inline_mesh_shapes.get(&short_key) {
        cache.insert(key, Some(shape_id));
        return Some(shape_id);
    }
    if cache.contains_key(&key) {
        return None;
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


#[cfg(test)]
mod tests {
    use super::world_spawners::resolve_cooked_class_chain;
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

