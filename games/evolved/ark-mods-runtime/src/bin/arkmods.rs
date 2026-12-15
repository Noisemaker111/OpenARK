//! CLI tool for inspecting ASE INIs, mounting mod directories into the UE4/ARK VFS, stacking
//! cooked `PrimalGameData` overlays, round-tripping `.arkprofile`/`.arktribe`/cluster files, and
//! running the built-in latency + memory benchmark.

use ark_mods_runtime::ini::{EngramOverrideIndex, ServerConfig, parse_mod_id_list};
use ark_mods_runtime::pgd::{
    ClassRef, ClassRemap, PrimalGameDataLayer, PrimalGameDataStack, build_cooked_pgd_uasset,
};
use ark_mods_runtime::profiles::{
    ArkProfile, ArkTribe, ClusterDinoSummary, ClusterItemSummary, ClusterSurvivorSummary,
    ClusterTransferBlob,
};
use ark_mods_runtime::vfs::{DotMod, ModInfo, ModMeta, VirtualFs, VfsLayer, VfsSource};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;
use ue_archive::ArkStr;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }
    let res = match args[0].as_str() {
        "ini" => cmd_ini(&args[1..]),
        "mount" => cmd_mount(&args[1..]),
        "profile" => cmd_profile(&args[1..]),
        "tribe" => cmd_tribe(&args[1..]),
        "cluster" => cmd_cluster(&args[1..]),
        "bench" => cmd_bench(),
        other => Err(format!("unknown subcommand '{other}' (run `arkmods --help`)")),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arkmods error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "arkmods — Native Rust ASE mod, config, PrimalGameData & profile/tribe/cluster inspector\n\
         \n\
         Usage:\n\
         \x20 arkmods ini <GameUserSettings.ini> [Game.ini] [Engine.ini]\n\
         \x20 arkmods mount --mods-dir <dir> [--base-dir <dir>] [--active-mods <id1,id2,...>] [--resolve <vpath>] [--pgd]\n\
         \x20 arkmods profile <file.arkprofile> [--roundtrip]\n\
         \x20 arkmods tribe <file.arktribe> [--roundtrip]\n\
         \x20 arkmods cluster <cluster_file> [--roundtrip]\n\
         \x20 arkmods bench"
    );
}

fn cmd_ini(args: &[String]) -> Result<(), String> {
    let gus_path = args.first().ok_or("usage: arkmods ini <GameUserSettings.ini> [Game.ini] [Engine.ini]")?;
    let t0 = Instant::now();
    let gus_text = std::fs::read_to_string(gus_path).map_err(|e| format!("{gus_path}: {e}"))?;
    let game_text = match args.get(1) {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?,
        None => String::new(),
    };
    let engine_text = match args.get(2) {
        Some(p) => Some(std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?),
        None => None,
    };
    let cfg = ServerConfig::from_ini_texts(&gus_text, &game_text, engine_text.as_deref());
    let elapsed_us = t0.elapsed().as_micros();

    println!("Parsed INIs in {elapsed_us} us (est. heap: {} B)", cfg.estimated_heap_bytes());
    println!("SessionName: {}", cfg.user_settings.session_name);
    println!("ActiveMods ({}): {:?}", cfg.user_settings.active_mods.len(), cfg.user_settings.active_mods);
    println!(
        "Rates: XP={}x Taming={}x Harvest={}x DifficultyOffset={} OverrideDiff={:?} PvE={}",
        cfg.user_settings.xp_multiplier,
        cfg.user_settings.taming_speed_multiplier,
        cfg.user_settings.harvest_amount_multiplier,
        cfg.user_settings.difficulty_offset,
        cfg.user_settings.override_official_difficulty,
        cfg.user_settings.server_pve,
    );
    println!(
        "Cluster: id={:?} dir={:?} no_tribute_downloads={}",
        cfg.user_settings.cluster.cluster_id,
        cfg.user_settings.cluster.cluster_dir_override,
        cfg.user_settings.cluster.no_tribute_downloads,
    );
    println!(
        "EngineNet: initial_timeout={}s conn_timeout={}s max_tick_rate={} Hz",
        cfg.engine.initial_connect_timeout,
        cfg.engine.connection_timeout,
        cfg.engine.net_server_max_tick_rate,
    );
    println!(
        "Game.ini overrides: engrams={} auto_unlocks={} crafting={} npc_replacements={} spawn_weights={} harvest_mults={} max_qty={} warnings={}",
        cfg.game.override_engram_entries.len(),
        cfg.game.engram_entry_auto_unlocks.len(),
        cfg.game.crafting_cost_overrides.len(),
        cfg.game.npc_replacements.len(),
        cfg.game.dino_spawn_weight_multipliers.len(),
        cfg.game.harvest_resource_multipliers.len(),
        cfg.game.item_max_quantity_overrides.len(),
        cfg.game.parse_warnings.len(),
    );
    Ok(())
}

fn cmd_mount(args: &[String]) -> Result<(), String> {
    let mut mods_dir: Option<String> = None;
    let mut base_dir: Option<String> = None;
    let mut active_mods: Vec<u64> = Vec::new();
    let mut resolve_path: Option<String> = None;
    let mut load_pgd = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mods-dir" => {
                i += 1;
                mods_dir = Some(args.get(i).ok_or("--mods-dir requires a path")?.clone());
            }
            "--base-dir" => {
                i += 1;
                base_dir = Some(args.get(i).ok_or("--base-dir requires a path")?.clone());
            }
            "--active-mods" => {
                i += 1;
                let list = args.get(i).ok_or("--active-mods requires comma-separated IDs")?;
                active_mods = parse_mod_id_list(list);
            }
            "--resolve" => {
                i += 1;
                resolve_path = Some(args.get(i).ok_or("--resolve requires a virtual path")?.clone());
            }
            "--pgd" => load_pgd = true,
            other => return Err(format!("unknown mount flag '{other}'")),
        }
        i += 1;
    }

    let t0 = Instant::now();
    let mut vfs = VirtualFs::new();
    if let Some(ref base) = base_dir {
        let count = vfs.mount_base_dir(Path::new(base))?;
        println!("Mounted base Content ({count} files) from {base}");
    }
    if let Some(ref mdir) = mods_dir {
        if active_mods.is_empty() {
            // Auto-discover numeric mod directories when --active-mods is omitted.
            let mut discovered = Vec::new();
            for entry in std::fs::read_dir(mdir).map_err(|e| format!("{mdir}: {e}"))?.flatten() {
                if entry.path().is_dir()
                    && let Ok(id) = entry.file_name().to_string_lossy().parse::<u64>()
                {
                    discovered.push(id);
                }
            }
            discovered.sort_unstable();
            active_mods = discovered;
        }
        let mounted = vfs.mount_mods_dir(Path::new(mdir), &active_mods)?;
        for m in &mounted {
            let guid = m
                .identity
                .map_or_else(|| "<none>".into(), |id| format!("v{} {}", id.version, id.guid_hex()));
            println!(
                "  Mod #{} id={} folder={:?} files={} identity={} pgd={:?}",
                m.priority, m.mod_id, m.folder_name, m.file_count, guid, m.primal_game_data
            );
        }
    }
    let stats = vfs.stats();
    println!(
        "VFS ready in {} us: entries={} (base={}, mods={}) shadowed={} heap={} B",
        t0.elapsed().as_micros(),
        stats.total_entries,
        stats.base_entries,
        stats.mod_entries,
        stats.shadowed_paths,
        stats.estimated_heap_bytes,
    );

    if let Some(ref vpath) = resolve_path {
        match vfs.resolve(vpath) {
            Some(e) => println!("Resolve {vpath} -> {} (layer={:?}, size={} B)", e.virtual_path, e.layer, e.size_bytes),
            None => return Err(format!("virtual path not found: {vpath}")),
        }
    }

    if load_pgd {
        let pt0 = Instant::now();
        let stack = PrimalGameDataStack::load_from_vfs(
            &vfs,
            Some("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP"),
        )?;
        let ps = stack.stats();
        println!(
            "PGD stack in {} us: layers={} engrams={} removed={} extra_structures={} singletons={} remaps(items={}, npc={}, engrams={}, spawns={}) heap={} B",
            pt0.elapsed().as_micros(),
            ps.layers_loaded,
            ps.total_engrams,
            ps.removed_engrams,
            ps.extra_structures,
            ps.world_singletons,
            ps.item_remaps,
            ps.npc_remaps,
            ps.engram_remaps,
            ps.spawn_entry_remaps,
            ps.estimated_heap_bytes,
        );
    }
    Ok(())
}

fn cmd_profile(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: arkmods profile <file.arkprofile> [--roundtrip]")?;
    let roundtrip = args.iter().any(|a| a == "--roundtrip");
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t0 = Instant::now();
    let prof = ArkProfile::read(&raw)?;
    let read_us = t0.elapsed().as_micros();

    println!(
        "Profile {path} ({} B, read {read_us} us, version={}, objects={})",
        raw.len(),
        prof.container.version,
        prof.container.objects.len(),
    );
    println!(
        "  PlayerDataID={:?} SteamID={:?} PlayerName={:?} CharacterName={:?} TribeID={:?} Level={:?} XP={:?}",
        prof.player_data_id(),
        prof.unique_id().map(|u| u.id),
        prof.player_name(),
        prof.character_name(),
        prof.tribe_id(),
        prof.extra_character_level(),
        prof.experience_points(),
    );
    if roundtrip {
        let tw = Instant::now();
        let out = prof.write();
        let write_us = tw.elapsed().as_micros();
        if out != raw {
            let diff = out.iter().zip(&raw).position(|(a, b)| a != b).unwrap_or(out.len().min(raw.len()));
            return Err(format!("round-trip mismatch at byte {diff} (in={} B, out={} B)", raw.len(), out.len()));
        }
        println!("  Round-trip: BYTE-IDENTICAL ({} B, write {write_us} us)", out.len());
    }
    Ok(())
}

fn cmd_tribe(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: arkmods tribe <file.arktribe> [--roundtrip]")?;
    let roundtrip = args.iter().any(|a| a == "--roundtrip");
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t0 = Instant::now();
    let tribe = ArkTribe::read(&raw)?;
    let read_us = t0.elapsed().as_micros();

    println!(
        "Tribe {path} ({} B, read {read_us} us, version={}, objects={})",
        raw.len(),
        tribe.container.version,
        tribe.container.objects.len(),
    );
    println!(
        "  TribeId={:?} TribeName={:?} OwnerID={:?} Members={} Logs={} LogIndex={:?}",
        tribe.tribe_id(),
        tribe.tribe_name(),
        tribe.owner_player_data_id(),
        tribe.members_player_names().len(),
        tribe.tribe_log().len(),
        tribe.log_index(),
    );
    if roundtrip {
        let tw = Instant::now();
        let out = tribe.write();
        let write_us = tw.elapsed().as_micros();
        if out != raw {
            let diff = out.iter().zip(&raw).position(|(a, b)| a != b).unwrap_or(out.len().min(raw.len()));
            return Err(format!("round-trip mismatch at byte {diff} (in={} B, out={} B)", raw.len(), out.len()));
        }
        println!("  Round-trip: BYTE-IDENTICAL ({} B, write {write_us} us)", out.len());
    }
    Ok(())
}

fn cmd_cluster(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("usage: arkmods cluster <cluster_file> [--roundtrip]")?;
    let roundtrip = args.iter().any(|a| a == "--roundtrip");
    let raw = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t0 = Instant::now();
    let blob = ClusterTransferBlob::read(&raw)?;
    let read_us = t0.elapsed().as_micros();
    let (items, dinos, survivors) = blob.counts();

    println!(
        "Cluster blob {path} ({} B, read {read_us} us): items={items} dinos={dinos} survivors={survivors}",
        raw.len()
    );
    if roundtrip {
        let tw = Instant::now();
        let out = blob.write();
        let write_us = tw.elapsed().as_micros();
        if out != raw {
            let diff = out.iter().zip(&raw).position(|(a, b)| a != b).unwrap_or(out.len().min(raw.len()));
            return Err(format!("round-trip mismatch at byte {diff} (in={} B, out={} B)", raw.len(), out.len()));
        }
        println!("  Round-trip: BYTE-IDENTICAL ({} B, write {write_us} us)", out.len());
    }
    Ok(())
}

fn cmd_bench() -> Result<(), String> {
    // 1. Build a 295-entry Game.ini + full 8-mod GameUserSettings.ini + Engine.ini.
    let mut game_ini = String::from("[/Script/ShooterGame.ShooterGameMode]\n");
    for i in 0..295 {
        game_ini.push_str(&format!(
            "OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_Vanilla_{i:04}_C\",EngramHidden=true)\n"
        ));
    }
    game_ini.push_str(
        "ConfigOverrideItemCraftingCosts=(ItemClassString=\"PrimalItemResource_Gunpowder_C\",BaseCraftingResourceRequirements=((ResourceItemTypeString=\"PrimalItemResource_Sparkpowder_C\",BaseResourceRequirement=1.0,bCraftingRequireExactResourceType=false),(ResourceItemTypeString=\"PrimalItemResource_Charcoal_C\",BaseResourceRequirement=1.0,bCraftingRequireExactResourceType=false)))\n\
         NPCReplacements=(FromClassName=\"Ichthyornis_Character_BP_C\",ToClassName=\"\")\n\
         DinoSpawnWeightMultipliers=(DinoNameTag=\"Rex\",SpawnWeightMultiplier=2.0,OverrideSpawnLimitPercentage=true,SpawnLimitPercentage=0.5)\n\
         HarvestResourceItemAmountClassMultipliers=(ClassName=\"PrimalItemResource_Metal_C\",Multiplier=3.0)\n",
    );
    let gus_ini = "[ServerSettings]\n\
        ActiveMods=731604991,2016338122,1609138312,1404697612,1428596566,1967741708,569786012,761535755\n\
        ServerPVE=True\n\
        DifficultyOffset=1.0\n\
        OverrideOfficialDifficulty=5.0\n\
        TamingSpeedMultiplier=5.0\n\
        HarvestAmountMultiplier=3.0\n\
        ClusterId=openark_prod_01\n\
        [SessionSettings]\n\
        SessionName=OpenARK - TheIsland\n";
    let engine_ini = "[/Script/OnlineSubsystemUtils.IpNetDriver]\n\
        InitialConnectTimeout=1800.0\n\
        ConnectionTimeout=1800.0\n\
        NetServerMaxTickRate=120\n";

    let t_ini = Instant::now();
    let cfg = ServerConfig::from_ini_texts(gus_ini, &game_ini, Some(engine_ini));
    let ini_us = t_ini.elapsed().as_micros();

    // 2. Mount 1,200 base assets + 8 mods with cooked PrimalGameData uassets.
    let base_engrams: Vec<ClassRef> = (0..1200)
        .map(|i| ClassRef::from_path(format!("/Game/PrimalEarth/Engrams/EngramEntry_Vanilla_{i:04}.EngramEntry_Vanilla_{i:04}_C")))
        .collect();
    let base_pgd_bytes = build_cooked_pgd_uasset(&PrimalGameDataLayer {
        class_name: "PrimalGameData_BP_C".into(),
        engram_blueprint_classes: base_engrams,
        ..PrimalGameDataLayer::default()
    });

    let t_vfs = Instant::now();
    let mut vfs = VirtualFs::new();
    vfs.insert(
        "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
        VfsLayer::BaseContent,
        VfsSource::Memory(Arc::from(base_pgd_bytes.as_slice())),
        base_pgd_bytes.len() as u64,
    );
    let mod_specs = [
        (731604991u64, "StructuresPlusMod", "PrimalGameData_StructuresPlus", "SPlusGlobalActor_C"),
        (2016338122, "Shiny", "PrimalGameDataBP_Shiny", "ShinyCCA_C"),
        (1609138312, "DinoStorage2", "PrimalGameData_BP_DSv2", "DSv2GlobalActor_C"),
        (1404697612, "AwesomeSpyGlass", "PrimalGameData_BP_ASG", "ASG_Singleton_C"),
        (1428596566, "AutoEngrams", "PrimalGameData_BP_AutoEngrams", "AutoEngrams_Singleton_C"),
        (1967741708, "LethalsReusables", "PrimalGameData_BP_LR", "LR_Singleton_C"),
        (569786012, "MeatSpoiler", "PrimalGameData_BP_MS", "MS_Singleton_C"),
        (761535755, "UltraStacks", "PrimalGameData_BP_US", "US_Singleton_C"),
    ];
    for (idx, (id, folder, pgd_name, singleton)) in mod_specs.iter().enumerate() {
        let mut layer = PrimalGameDataLayer {
            class_name: format!("{pgd_name}_C"),
            mod_name: Some((*folder).into()),
            additional_engram_blueprint_classes: (0..40)
                .map(|j| ClassRef::from_path(format!("/Game/Mods/{folder}/Engrams/Engram_{idx}_{j}.Engram_{idx}_{j}_C")))
                .collect(),
            additional_structures_to_place: (0..25)
                .map(|j| ClassRef::from_path(format!("/Game/Mods/{folder}/Structures/Struct_{idx}_{j}.Struct_{idx}_{j}_C")))
                .collect(),
            server_extra_world_singleton_actor_classes: vec![ClassRef::from_path(format!(
                "/Game/Mods/{folder}/{singleton}.{singleton}"
            ))],
            remap_items: (0..15)
                .map(|j| ClassRemap {
                    from: ClassRef::from_path(format!("/Game/PrimalEarth/Items/Item_{idx}_{j}.Item_{idx}_{j}_C")),
                    to: ClassRef::from_path(format!("/Game/Mods/{folder}/Items/Item_{idx}_{j}_Mod.Item_{idx}_{j}_Mod_C")),
                })
                .collect(),
            ..PrimalGameDataLayer::default()
        };
        if idx == 1 {
            layer.remap_npc.push(ClassRemap {
                from: ClassRef::from_path("/Game/PrimalEarth/Dinos/Rex_Character_BP.Rex_Character_BP_C"),
                to: ClassRef::from_path("/Game/Mods/Shiny/Dinos/Rex_Shiny.Rex_Shiny_C"),
            });
        }
        let uasset = build_cooked_pgd_uasset(&layer);
        let pgd_vpath = format!("/Game/Mods/{folder}/{pgd_name}");
        let meta = ModMeta::new(vec![
            (ArkStr::new("ModType"), ArkStr::new("1")),
            (ArkStr::new("PrimalGameData"), ArkStr::new(&pgd_vpath)),
            (ArkStr::new("Version"), ArkStr::new("1")),
            (ArkStr::new("GUID"), ArkStr::new(&format!("{:032X}", *id as u128))),
        ]);
        let dm = DotMod::from_parts(*id, folder, &[(*folder).into()], Some(meta.clone()));
        let info = ModInfo { folder_name: ArkStr::new(folder), maps: vec![ArkStr::new(folder)], trailing: vec![] };
        vfs.mount_memory_mod(
            *id,
            Some(dm),
            Some(info),
            Some(meta),
            vec![(format!("{pgd_name}.uasset"), uasset)],
        );
    }
    let vfs_us = t_vfs.elapsed().as_micros();

    let t_pgd = Instant::now();
    let stack = PrimalGameDataStack::load_from_vfs(
        &vfs,
        Some("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP"),
    )?;
    let pgd_us = t_pgd.elapsed().as_micros();

    let entries: Vec<&str> = stack
        .engram_blueprint_entries()
        .iter()
        .map(|c| c.short_name.as_str())
        .collect();
    let t_idx = Instant::now();
    let engram_idx = EngramOverrideIndex::build(
        &entries,
        &[],
        &cfg.game.override_engram_entries,
        &cfg.game.engram_entry_auto_unlocks,
        cfg.game.only_allow_specified_engrams,
    );
    let idx_us = t_idx.elapsed().as_micros();

    // Benchmark 100,000 O(1) engram + remap lookups.
    let t_lookup = Instant::now();
    let mut hidden_hits = 0usize;
    let mut remap_hits = 0usize;
    for i in 0..100_000usize {
        let e = i % entries.len();
        if engram_idx.lookup_index(e as i32).is_some_and(|v| v.hidden) {
            hidden_hits += 1;
        }
        if stack.item_remaps().lookup("Item_0_5_C").is_some() {
            remap_hits += 1;
        }
    }
    let lookup_ns_each = t_lookup.elapsed().as_nanos() as f64 / 100_000.0;

    // 3. Round-trip benchmark for .arkprofile, .arktribe, and cluster blob.
    let prof_bytes = ArkProfile::new_minimal("76561198090749127", 39_543_804, "Jon", "Bob", Some(12345), "TheIsland").write();
    let tribe_bytes = ArkTribe::new_minimal(12345, "Tribe of Jon", 39_543_804, "Jon", "TheIsland").write();
    let cluster_bytes = ClusterTransferBlob::build_container(
        &[ClusterItemSummary {
            item_archetype: "Blueprint'/Game/PrimalEarth/Items/PrimalItem_Torch.PrimalItem_Torch'".into(),
            item_quantity: 1,
            is_blueprint: false,
            item_rating: 100.0,
            custom_name: None,
        }],
        &[ClusterDinoSummary {
            dino_class: "Rex_Character_BP_C".into(),
            dino_name: "Rexy".into(),
            dino_id1: 1,
            dino_id2: 2,
            data_bytes_len: 16_384,
            stats_text: vec!["HP: 10000".into()],
        }],
        &[ClusterSurvivorSummary {
            player_data_id: 39_543_804,
            player_name: "Jon".into(),
            character_name: "Bob".into(),
            level: 105,
            data_bytes_len: 4_096,
        }],
    )
    .write();

    let t_rt = Instant::now();
    for _ in 0..1000 {
        let p = ArkProfile::read(&prof_bytes)?;
        assert_eq!(p.write(), prof_bytes);
        let tr = ArkTribe::read(&tribe_bytes)?;
        assert_eq!(tr.write(), tribe_bytes);
        let cl = ClusterTransferBlob::read(&cluster_bytes)?;
        assert_eq!(cl.write(), cluster_bytes);
    }
    let rt_us_each = t_rt.elapsed().as_micros() as f64 / 1000.0;

    let ps = stack.stats();
    println!("=== ark-mods-runtime benchmark ===");
    println!("INI parse (295 engram overrides + GUS + Engine): {ini_us} us (heap {} KiB)", cfg.estimated_heap_bytes() / 1024);
    println!("VFS mount (8 mods + base): {vfs_us} us (entries={}, heap {} KiB)", vfs.len(), vfs.estimated_heap_bytes() / 1024);
    println!(
        "PGD decode+stack (9 cooked uassets -> {} engrams, {} structures, {} singletons, {} item remaps): {pgd_us} us (heap {} KiB)",
        ps.total_engrams, ps.extra_structures, ps.world_singletons, ps.item_remaps, ps.estimated_heap_bytes / 1024
    );
    println!("EngramOverrideIndex build: {idx_us} us ({} overrides)", engram_idx.override_count());
    println!("O(1) engram+remap lookup (100k iters): {lookup_ns_each:.1} ns/op (hidden_hits={hidden_hits}, remap_hits={remap_hits})");
    println!(
        "Profile ({} B) + Tribe ({} B) + Cluster ({} B) byte-identical round-trip (1k iters): {rt_us_each:.1} us/bundle",
        prof_bytes.len(), tribe_bytes.len(), cluster_bytes.len()
    );
    Ok(())
}
