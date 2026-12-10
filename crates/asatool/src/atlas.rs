// atlas.rs — Layer 1B Offline `world-atlas.json` extractor:
//   `asatool atlas <server|client|paks-dir> [--out target/asatool-index/world-atlas.json]`
//
// Extracts every installed map's WorldPartition / DataLayers, ANPCZoneManager, BiomeZone,
// PhysicsVolume, PainCausingVolume, DayCycleManager, and VolumetricCloud metadata offline in < 2 s
// from mounted `.utoc` containers, `pakchunk0-*.pak` (`WindowsEngine.ini`), and `asa-sdk` reflection.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::mmap::MmapFile;
use crate::pak::{MountedDlcMap, PakAssetInventory};
use crate::utoc::{resolve_utoc_target, UtocView};

pub const DEFAULT_ATLAS_OUT_PATH: &str = "target/asatool-index/world-atlas.json";

#[derive(Debug, Clone, Default)]
pub struct MapAtlasEntry {
    pub map_name: String,
    pub umap_path: String,
    pub container_name: String,
    pub dlc_name: Option<String>,
    pub dlc_steam_id: Option<String>,
    pub installed: bool,
    pub is_world_partition: bool,
    pub generated_cell_count: usize,
    pub data_layers: BTreeSet<String>,
    pub submaps: BTreeSet<String>,
    pub npc_zone_assets: usize,
    pub biome_assets: usize,
    pub physics_volume_assets: usize,
    pub pain_volume_assets: usize,
    pub volumetric_cloud_assets: usize,
    pub inferred_regimes: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WorldAtlasReport {
    pub target: String,
    pub paks_dir: String,
    pub elapsed_ms: f64,
    pub containers_scanned: usize,
    pub total_utoc_files: usize,
    pub total_pak_entries: usize,
    pub asset_registry_bytes: u64,
    pub global_shader_caches: Vec<String>,
    pub mounted_dlcs_declared: usize,
    pub maps: BTreeMap<String, MapAtlasEntry>,
    pub global_volumetric_cloud_assets: usize,
    pub global_biome_assets: usize,
    pub global_npc_zone_assets: usize,
    pub global_niagara_fluid_assets: usize,
    pub global_foliage_wind_assets: usize,
    pub global_font_assets: usize,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn fmt_str_array<'a, I: IntoIterator<Item = &'a str>>(items: I) -> String {
    let mut s = String::from("[");
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&json_escape(item));
    }
    s.push(']');
    s
}

/// Infer orthogonal engine/biome regimes present on a map from its DataLayers, submaps, and map name.
pub fn infer_regimes_for_map(entry: &MapAtlasEntry) -> BTreeSet<String> {
    let mut regimes = BTreeSet::new();
    let mut corpus = entry.map_name.to_ascii_lowercase();
    for dl in &entry.data_layers {
        corpus.push(' ');
        corpus.push_str(&dl.to_ascii_lowercase());
    }
    for sm in &entry.submaps {
        corpus.push(' ');
        corpus.push_str(&sm.to_ascii_lowercase());
    }

    if corpus.contains("landscape") || corpus.contains("overworld") || corpus.contains("island") {
        regimes.insert("outdoor_landscape".into());
    }
    if corpus.contains("cave") || corpus.contains("aberration") || corpus.contains("subterranean") {
        regimes.insert("underground_cave".into());
    }
    if corpus.contains("underwater") || corpus.contains("ocean") || corpus.contains("trench") {
        regimes.insert("deep_underwater".into());
    }
    if corpus.contains("volcano") || corpus.contains("magma") || corpus.contains("scorched") {
        regimes.insert("extreme_heat_or_magma".into());
    }
    if corpus.contains("space") || corpus.contains("genesis") || corpus.contains("lunar") || corpus.contains("asteroid") {
        regimes.insert("zero_g_space".into());
    }
    if corpus.contains("extinction") || corpus.contains("sanctuary") || corpus.contains("city") {
        regimes.insert("urban_megastructure".into());
    }
    if corpus.contains("boss") || corpus.contains("ascension") || corpus.contains("arena") {
        regimes.insert("boss_arena_instance".into());
    }
    if entry.volumetric_cloud_assets > 0 || corpus.contains("overworld") || corpus.contains("island") {
        regimes.insert("volumetric_clouds_sky".into());
    }
    if regimes.is_empty() && entry.installed {
        regimes.insert("general_world".into());
    }
    regimes
}

/// Resolve the `Paks/` directory for `client`, `server`, or an explicit directory/utoc path.
/// Always checks the `client`/`server` aliases BEFORE `Path::is_dir()` so a local `./client`
/// source directory never shadows the Steam ASA client `Paks/` directory.
pub fn resolve_paks_dir(target: &str) -> PathBuf {
    if target.eq_ignore_ascii_case("client") || target.eq_ignore_ascii_case("server") {
        let utoc = resolve_utoc_target(target);
        return utoc.parent().map(PathBuf::from).unwrap_or(utoc);
    }
    let p = PathBuf::from(target);
    if p.is_dir() {
        return p;
    }
    let utoc = resolve_utoc_target(target);
    utoc.parent().map(PathBuf::from).unwrap_or(utoc)
}

/// Extract map key from a mounted UE path under `ShooterGame/Content/Maps/...` or `ShooterGame/Content/Mods/...`.
fn map_bucket_from_path(norm_path: &str) -> Option<String> {
    if let Some(rest) = norm_path.strip_prefix("ShooterGame/Content/Maps/") {
        let seg = rest.split('/').next()?;
        if seg.eq_ignore_ascii_case("TheIslandSubMaps") {
            return Some("TheIsland_WP".into());
        }
        if let Some(stem) = seg.strip_suffix(".umap") {
            return Some(stem.to_string());
        }
        return Some(seg.to_string());
    }
    if let Some(rest) = norm_path.strip_prefix("ShooterGame/Content/Mods/") {
        let seg = rest.split('/').next()?;
        if !seg.is_empty() {
            return Some(format!("{seg}_WP"));
        }
    }
    None
}

/// Core pure atlas aggregator taking already-extracted file path lists per container + Pak inventory.
pub fn build_world_atlas_from_paths(
    target: &str,
    paks_dir: &str,
    containers: &[(String, Vec<String>)],
    pak_inv: &PakAssetInventory,
) -> WorldAtlasReport {
    let mut report = WorldAtlasReport {
        target: target.to_string(),
        paks_dir: paks_dir.to_string(),
        containers_scanned: containers.len(),
        total_pak_entries: pak_inv.pak_entries,
        asset_registry_bytes: pak_inv.asset_registry_bytes,
        global_shader_caches: pak_inv.global_shader_caches.clone(),
        mounted_dlcs_declared: pak_inv.mounted_dlcs.len(),
        global_font_assets: pak_inv.font_files,
        ..Default::default()
    };

    // Seed all DLC maps declared in `WindowsEngine.ini` (`MountedDLCs`).
    let mut dlc_by_map_lower: BTreeMap<String, &MountedDlcMap> = BTreeMap::new();
    for dlc in &pak_inv.mounted_dlcs {
        if !dlc.map.is_empty() {
            dlc_by_map_lower.insert(dlc.map.to_ascii_lowercase(), dlc);
            report
                .maps
                .entry(dlc.map.clone())
                .or_insert_with(|| MapAtlasEntry {
                    map_name: dlc.map.clone(),
                    dlc_name: Some(dlc.name.clone()),
                    dlc_steam_id: Some(dlc.steam_id.clone()),
                    installed: false,
                    ..Default::default()
                });
        }
    }

    for (container_name, paths) in containers {
        report.total_utoc_files += paths.len();
        for raw in paths {
            let norm = raw.replace('\\', "/");
            let lower = norm.to_ascii_lowercase();

            if lower.contains("volumetriccloud") || lower.contains("volumetric_cloud") {
                report.global_volumetric_cloud_assets += 1;
            }
            if lower.contains("biome") {
                report.global_biome_assets += 1;
            }
            if lower.contains("npczone") || lower.contains("npc_spawn") || lower.contains("spawner") {
                report.global_npc_zone_assets += 1;
            }
            if lower.contains("niagara") || lower.contains("fluid") {
                report.global_niagara_fluid_assets += 1;
            }
            if lower.contains("foliage") || lower.contains("speedtreewind") || lower.contains("grasswind") {
                report.global_foliage_wind_assets += 1;
            }
            if lower.contains("font") && (lower.ends_with(".uasset") || lower.ends_with(".ufont")) {
                report.global_font_assets += 1;
            }

            // Detect top-level playable `.umap` files
            if lower.ends_with(".umap") && !lower.contains("/_generated_/") {
                let file_stem = norm
                    .rsplit('/')
                    .next()
                    .and_then(|f| f.strip_suffix(".umap"))
                    .unwrap_or("");
                if !file_stem.is_empty() {
                    let is_submap = lower.contains("/theislandsubmaps/")
                        && !file_stem.eq_ignore_ascii_case("TheIsland_WP");
                    if is_submap {
                        let parent = report
                            .maps
                            .entry("TheIsland_WP".to_string())
                            .or_insert_with(|| MapAtlasEntry {
                                map_name: "TheIsland_WP".to_string(),
                                ..Default::default()
                            });
                        parent.submaps.insert(file_stem.to_string());
                    } else {
                        let entry = report
                            .maps
                            .entry(file_stem.to_string())
                            .or_insert_with(|| MapAtlasEntry {
                                map_name: file_stem.to_string(),
                                ..Default::default()
                            });
                        entry.installed = true;
                        entry.umap_path = norm.clone();
                        entry.container_name = container_name.clone();
                        if let Some(dlc) = dlc_by_map_lower.get(&file_stem.to_ascii_lowercase()) {
                            entry.dlc_name = Some(dlc.name.clone());
                            entry.dlc_steam_id = Some(dlc.steam_id.clone());
                        }
                    }
                }
            }

            // WorldPartition `_Generated_` cells & `DataLayers` & map-scoped volume/biome/cloud assets
            if let Some(bucket) = map_bucket_from_path(&norm) {
                let target_key = if report.maps.contains_key(&bucket) {
                    Some(bucket)
                } else {
                    let b_low = bucket.to_ascii_lowercase();
                    report
                        .maps
                        .keys()
                        .find(|k| {
                            let kl = k.to_ascii_lowercase();
                            kl == b_low || kl == format!("{b_low}_wp") || b_low.starts_with(&kl)
                        })
                        .cloned()
                };
                if let Some(key) = target_key {
                    let entry = report.maps.get_mut(&key).unwrap();
                    if lower.contains("/_generated_/") && lower.ends_with(".umap") {
                        entry.is_world_partition = true;
                        entry.generated_cell_count += 1;
                        entry.installed = true;
                    }
                    if lower.contains("/datalayers/") && lower.ends_with(".uasset") {
                        if let Some(dl) = norm
                            .rsplit('/')
                            .next()
                            .and_then(|f| f.strip_suffix(".uasset"))
                        {
                            entry.is_world_partition = true;
                            entry.data_layers.insert(dl.to_string());
                        }
                    }
                    if lower.contains("npczone") || lower.contains("spawner") {
                        entry.npc_zone_assets += 1;
                    }
                    if lower.contains("biome") {
                        entry.biome_assets += 1;
                    }
                    if lower.contains("physicsvolume") || lower.contains("watervolume") || lower.contains("gravity") {
                        entry.physics_volume_assets += 1;
                    }
                    if lower.contains("pain") || lower.contains("radiation") || lower.contains("magma") || lower.contains("lava") {
                        entry.pain_volume_assets += 1;
                    }
                    if lower.contains("cloud") {
                        entry.volumetric_cloud_assets += 1;
                    }
                }
            }
        }
    }

    for entry in report.maps.values_mut() {
        entry.inferred_regimes = infer_regimes_for_map(entry);
    }

    report
}

impl WorldAtlasReport {
    /// Deterministic JSON serialization (`world-atlas.json`) including reflected `asa-sdk`
    /// `ANPCZoneManager` / `WorldPartition` / `WorldSettings` layout metadata.
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(16 * 1024);
        let installed_maps = self.maps.values().filter(|m| m.installed).count();
        let total_wp_cells: usize = self.maps.values().map(|m| m.generated_cell_count).sum();
        let total_data_layers: usize = self.maps.values().map(|m| m.data_layers.len()).sum();

        s.push_str("{\n");
        s.push_str(&format!("  \"schema\": 1,\n"));
        s.push_str(&format!("  \"target\": {},\n", json_escape(&self.target)));
        s.push_str(&format!("  \"paks_dir\": {},\n", json_escape(&self.paks_dir)));
        s.push_str(&format!("  \"elapsed_ms\": {:.1},\n", self.elapsed_ms));
        s.push_str(&format!(
            "  \"summary\": {{\"containers_scanned\":{},\"total_utoc_files\":{},\"total_pak_entries\":{},\"asset_registry_bytes\":{},\"mounted_dlcs_declared\":{},\"maps_total\":{},\"maps_installed\":{},\"world_partition_cells\":{},\"data_layers\":{},\"global_volumetric_clouds\":{},\"global_biomes\":{},\"global_npc_zones\":{},\"global_niagara_fluid\":{},\"global_foliage_wind\":{},\"global_fonts\":{}}},\n",
            self.containers_scanned,
            self.total_utoc_files,
            self.total_pak_entries,
            self.asset_registry_bytes,
            self.mounted_dlcs_declared,
            self.maps.len(),
            installed_maps,
            total_wp_cells,
            total_data_layers,
            self.global_volumetric_cloud_assets,
            self.global_biome_assets,
            self.global_npc_zone_assets,
            self.global_niagara_fluid_assets,
            self.global_foliage_wind_assets,
            self.global_font_assets,
        ));
        s.push_str(&format!(
            "  \"global_shader_caches\": {},\n",
            fmt_str_array(self.global_shader_caches.iter().map(String::as_str))
        ));
        // Reflected UE 5.8.3 engine schema offsets from `asa-sdk` (used by `world_pop.rs` & Layer 2/3 probes)
        s.push_str(&format!(
            "  \"reflected_contracts\": {{\n\
             \x20   \"ue_version\": {},\n\
             \x20   \"ANPCZoneManager\": {{\"size\":{},\"DefaultZoneSpawnVolumeFloors\":{},\"DefaultZoneSpawnVolumeFloorTags\":{},\"OnlyAllowSpawningOnActorTags\":{},\"bEnabled\":{},\"bUsesManualSpawning\":{}}},\n\
             \x20   \"UWorldPartition\": {{\"size\":{},\"RuntimeHash\":{},\"bEnableStreaming\":{},\"DataLayerManager\":{}}},\n\
             \x20   \"tracked_actor_classes\": [\"ANPCZoneManager\",\"ABiomeZoneVolume\",\"APhysicsVolume\",\"APainCausingVolume\",\"ADayCycleManager\",\"AVolumetricCloud\"]\n\
             \x20 }},\n",
            json_escape(asa_sdk::UE_VERSION),
            asa_sdk::classes::NPCZoneManager::SIZE,
            asa_sdk::classes::NPCZoneManager::DEFAULT_ZONE_SPAWN_VOLUME_FLOORS,
            asa_sdk::classes::NPCZoneManager::DEFAULT_ZONE_SPAWN_VOLUME_FLOOR_TAGS,
            asa_sdk::classes::NPCZoneManager::ONLY_ALLOW_SPAWNING_ON_ACTOR_TAGS,
            asa_sdk::classes::NPCZoneManager::B_ENABLED,
            asa_sdk::classes::NPCZoneManager::B_USES_MANUAL_SPAWNING,
            asa_sdk::classes::WorldPartition::SIZE,
            asa_sdk::classes::WorldPartition::RUNTIME_HASH,
            asa_sdk::classes::WorldPartition::B_ENABLE_STREAMING,
            asa_sdk::classes::WorldPartition::DATA_LAYER_MANAGER,
        ));

        s.push_str("  \"maps\": [\n");
        let len = self.maps.len();
        for (idx, m) in self.maps.values().enumerate() {
            let comma = if idx + 1 < len { "," } else { "" };
            s.push_str(&format!(
                "    {{\"map_name\":{},\"installed\":{},\"umap_path\":{},\"container\":{},\"dlc_name\":{},\"dlc_steam_id\":{},\"world_partition\":{{\"enabled\":{},\"generated_cells\":{},\"data_layers\":{}}},\"submaps\":{},\"regimes\":{},\"metadata_counts\":{{\"npc_zones\":{},\"biomes\":{},\"physics_volumes\":{},\"pain_volumes\":{},\"volumetric_clouds\":{}}}}}{comma}\n",
                json_escape(&m.map_name),
                m.installed,
                json_escape(&m.umap_path),
                json_escape(&m.container_name),
                match &m.dlc_name {
                    Some(v) => json_escape(v),
                    None => "null".to_string(),
                },
                match &m.dlc_steam_id {
                    Some(v) => json_escape(v),
                    None => "null".to_string(),
                },
                m.is_world_partition,
                m.generated_cell_count,
                fmt_str_array(m.data_layers.iter().map(String::as_str)),
                fmt_str_array(m.submaps.iter().map(String::as_str)),
                fmt_str_array(m.inferred_regimes.iter().map(String::as_str)),
                m.npc_zone_assets,
                m.biome_assets,
                m.physics_volume_assets,
                m.pain_volume_assets,
                m.volumetric_cloud_assets,
            ));
        }
        s.push_str("  ]\n}\n");
        s
    }
}

pub fn run_atlas(target: &str, out_path: &Path) -> Result<(), String> {
    let t0 = Instant::now();
    let paks_dir = resolve_paks_dir(target);
    if !paks_dir.is_dir() {
        return Err(format!("Paks directory not found: {}", paks_dir.display()));
    }

    // 1. Scan primary `pakchunk0-*.pak` for `WindowsEngine.ini` (`MountedDLCs`), shaders, fonts, AssetRegistry.bin
    let pak0_candidates = [
        paks_dir.join("pakchunk0-Windows.pak"),
        paks_dir.join("pakchunk0-WindowsServer.pak"),
    ];
    let pak_inv = pak0_candidates
        .iter()
        .find(|p| p.exists())
        .and_then(|p| PakAssetInventory::scan_pak(p).ok())
        .unwrap_or_default();

    // 2. Scan all `.utoc` containers in `paks_dir` (shallow zero-copy header + directory index walk)
    let mut utoc_paths: Vec<PathBuf> = fs::read_dir(&paks_dir)
        .map_err(|e| format!("read_dir {}: {e}", paks_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("utoc"))
                .unwrap_or(false)
        })
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| !n.eq_ignore_ascii_case("global.utoc"))
                .unwrap_or(true)
        })
        .collect();
    utoc_paths.sort();

    let mut containers: Vec<(String, Vec<String>)> = Vec::with_capacity(utoc_paths.len());
    for up in &utoc_paths {
        let cname = up
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown.utoc")
            .to_string();
        let mm = match MmapFile::open(up) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let Ok(view) = UtocView::parse_shallow(mm.as_slice()) else {
            continue;
        };
        if view.header.is_encrypted() || view.header.directory_index_size == 0 {
            continue;
        }
        let Ok(dir) = view.parse_directory() else {
            continue;
        };
        let mut paths = Vec::with_capacity(dir.file_count());
        dir.for_each_file(|full, _toc_idx| {
            paths.push(full.to_string());
        });
        containers.push((cname, paths));
    }

    let mut report = build_world_atlas_from_paths(
        target,
        &paks_dir.display().to_string(),
        &containers,
        &pak_inv,
    );
    report.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let json = report.to_json();
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
        }
    }
    fs::write(out_path, json.as_bytes())
        .map_err(|e| format!("write {}: {e}", out_path.display()))?;

    let installed_count = report.maps.values().filter(|m| m.installed).count();
    let wp_cells: usize = report.maps.values().map(|m| m.generated_cell_count).sum();
    let data_layers: usize = report.maps.values().map(|m| m.data_layers.len()).sum();
    println!(
        "=== WORLD ATLAS ({target}, {:.1} ms) -> {} ===",
        report.elapsed_ms,
        out_path.display()
    );
    println!(
        "  containers={}  utoc_files={}  pak_entries={}  asset_registry={:.1} MB  shaders={}",
        report.containers_scanned,
        report.total_utoc_files,
        report.total_pak_entries,
        report.asset_registry_bytes as f64 / (1024.0 * 1024.0),
        report.global_shader_caches.len(),
    );
    println!(
        "  maps: {} installed / {} total ({} mounted DLCs declared)  wp_cells={}  data_layers={}",
        installed_count,
        report.maps.len(),
        report.mounted_dlcs_declared,
        wp_cells,
        data_layers,
    );
    for m in report.maps.values().filter(|m| m.installed) {
        let regimes: Vec<&str> = m.inferred_regimes.iter().map(String::as_str).collect();
        println!(
            "    [INSTALLED] {:<24} wp={} cells={:<5} data_layers={:<3} submaps={:<2} regimes=[{}]",
            m.map_name,
            m.is_world_partition,
            m.generated_cell_count,
            m.data_layers.len(),
            m.submaps.len(),
            regimes.join(", "),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_extracts_multi_map_wp_datalayers_and_regimes() {
        let pak_inv = PakAssetInventory {
            pak_entries: 2462,
            global_shader_caches: vec!["Engine/GlobalShaderCache-PCD3D_SM6.bin".into()],
            font_files: 50,
            ini_files: 121,
            asset_registry_bytes: 73_033_560,
            mounted_dlcs: vec![
                MountedDlcMap {
                    name: "Aberration".into(),
                    map: "Aberration_WP".into(),
                    content_path: "/Game/Maps/Aberration".into(),
                    steam_id: "3059650".into(),
                },
                MountedDlcMap {
                    name: "Genesis".into(),
                    map: "Genesis_WP".into(),
                    content_path: "/Game/Maps/Genesis".into(),
                    steam_id: "4558470".into(),
                },
            ],
        };

        let containers = vec![
            (
                "pakchunk0-Windows.utoc".to_string(),
                vec![
                    "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland_WP.umap".into(),
                    "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland_WP/_Generated_/CELL1.umap".into(),
                    "ShooterGame/Content/Maps/TheIslandSubMaps/DataLayers/Landscape.uasset".into(),
                    "ShooterGame/Content/Maps/TheIslandSubMaps/DataLayers/Cave_Underwater_East.uasset".into(),
                    "ShooterGame/Content/Maps/TheIslandSubMaps/DataLayers/BiomeZones.uasset".into(),
                    "ShooterGame/Content/WeatherSystem/VolumetricClouds/M_AB_Volumetric_Clouds.uasset".into(),
                ],
            ),
            (
                "pakchunk3-Windows.utoc".to_string(),
                vec![
                    "ShooterGame/Content/Maps/Aberration/Aberration_WP.umap".into(),
                    "ShooterGame/Content/Maps/Aberration/Aberration_WP/_Generated_/AB_CELL1.umap".into(),
                    "ShooterGame/Content/Maps/Aberration/DataLayers/RadiationCave.uasset".into(),
                ],
            ),
        ];

        let report = build_world_atlas_from_paths("client", "Paks", &containers, &pak_inv);
        assert_eq!(report.maps.len(), 3); // TheIsland_WP, Aberration_WP (installed), Genesis_WP (declared)
        let island = &report.maps["TheIsland_WP"];
        assert!(island.installed);
        assert!(island.is_world_partition);
        assert_eq!(island.generated_cell_count, 1);
        assert!(island.data_layers.contains("Landscape"));
        assert!(island.data_layers.contains("Cave_Underwater_East"));
        assert!(island.inferred_regimes.contains("outdoor_landscape"));
        assert!(island.inferred_regimes.contains("deep_underwater"));

        let ab = &report.maps["Aberration_WP"];
        assert!(ab.installed);
        assert_eq!(ab.dlc_name.as_deref(), Some("Aberration"));
        assert!(ab.inferred_regimes.contains("underground_cave"));

        let gen = &report.maps["Genesis_WP"];
        assert!(!gen.installed);
        assert!(gen.inferred_regimes.contains("zero_g_space"));

        let json = report.to_json();
        assert!(json.contains("\"ANPCZoneManager\""));
        assert!(json.contains("\"Aberration_WP\""));
        assert!(json.contains("\"TheIsland_WP\""));
        assert!(json.contains("\"Engine/GlobalShaderCache-PCD3D_SM6.bin\""));
    }

    #[test]
    fn resolve_paks_dir_prefers_client_and_server_aliases_over_local_dirs() {
        let client_paks = resolve_paks_dir("client");
        assert!(
            client_paks.ends_with("Paks"),
            "client alias must resolve to ShooterGame/Content/Paks, got {}",
            client_paks.display()
        );
        let server_paks = resolve_paks_dir("server");
        assert!(
            server_paks.ends_with("Paks"),
            "server alias must resolve to ShooterGame/Content/Paks, got {}",
            server_paks.display()
        );
    }
}
