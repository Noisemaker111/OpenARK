//! Canonical registry of all 13 official ARK: Survival Evolved (ASE) maps, DLCs,
//! Workshop mods, path classification, and read-only all-maps streaming linter.
//!
//! Verified against `UUI_HostSession::PopulateMods` and `UVictoryCore::OwnsDLC` in
//! `ShooterGame.exe` via `pdbscan`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::time::Instant;

use serde::Serialize;

use crate::normalize_virtual_path;

/// Measured ASE SM5 asset Zstd compression ratio (`docs/ASE_THIN_CLIENT_PROOF.md` / `STATE.md`: `2.56x`).
pub const ASE_MEASURED_ZSTD_RATIO: f64 = 2.56;

/// Canonical descriptor for one of the 13 official ASE maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseMapSpec {
    /// Canonical lowercase key used across prefetching, telemetry, and linting.
    pub key: &'static str,
    /// Human-readable display name.
    pub display_name: &'static str,
    /// UE4 map package name passed by `UWorld` / `open` (e.g. `Aberration_P`, `Gen2`).
    pub map_package: &'static str,
    /// Full UE4 package path from `UUI_HostSession::PopulateMods`.
    pub ue_map_path: &'static str,
    /// Steam DLC AppID from `UVictoryCore::OwnsDLC` (`None` for base game `TheIsland` in `346110`).
    pub steam_dlc_appid: Option<u32>,
    /// Lowercase virtual directory prefixes (relative to `shootergame/`) owned by this map.
    pub path_prefixes: &'static [&'static str],
    /// Accepted aliases (lowercased) for `canonical_map_key`.
    pub aliases: &'static [&'static str],
    /// True for official free custom maps under `Content/Mods/<Dir>`.
    pub is_mod_map: bool,
}

/// Complete, ordered registry of all 13 official ASE maps (7 story + 6 official custom DLC maps).
pub const ALL_13_MAPS: &[AseMapSpec] = &[
    AseMapSpec {
        key: "theisland",
        display_name: "The Island",
        map_package: "TheIsland",
        ue_map_path: "/Game/Maps/TheIslandSubMaps/TheIsland",
        steam_dlc_appid: None,
        path_prefixes: &[
            "content/maps/theislandsubmaps",
            "content/maps/theisland_sharedassets",
            "seekfreecontent/maps/theislandsubmaps",
        ],
        aliases: &["theisland", "theislandsubmaps", "theisland_sharedassets", "island"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "thecenter",
        display_name: "The Center",
        map_package: "TheCenter",
        ue_map_path: "/Game/Mods/TheCenter/TheCenter",
        steam_dlc_appid: Some(473_850),
        path_prefixes: &["content/mods/thecenter", "seekfreecontent/mods/thecenter"],
        aliases: &["thecenter", "center"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "scorchedearth",
        display_name: "Scorched Earth",
        map_package: "ScorchedEarth_P",
        ue_map_path: "/Game/Maps/ScorchedEarth/ScorchedEarth_P",
        steam_dlc_appid: Some(512_540),
        path_prefixes: &[
            "content/maps/scorchedearth",
            "seekfreecontent/maps/scorchedearth",
            "content/scorchedearth",
            "seekfreecontent/scorchedearth",
        ],
        aliases: &["scorchedearth", "scorchedearth_p", "scorched", "se"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "ragnarok",
        display_name: "Ragnarok",
        map_package: "Ragnarok",
        ue_map_path: "/Game/Mods/Ragnarok/Ragnarok",
        steam_dlc_appid: Some(642_250),
        path_prefixes: &["content/mods/ragnarok", "seekfreecontent/mods/ragnarok"],
        aliases: &["ragnarok", "rag"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "aberration",
        display_name: "Aberration",
        map_package: "Aberration_P",
        ue_map_path: "/Game/Maps/Aberration/Aberration_P",
        steam_dlc_appid: Some(708_770),
        path_prefixes: &[
            "content/maps/aberration",
            "seekfreecontent/maps/aberration",
            "content/aberration",
            "seekfreecontent/aberration",
        ],
        aliases: &["aberration", "aberration_p", "ab"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "extinction",
        display_name: "Extinction",
        map_package: "Extinction",
        ue_map_path: "/Game/Maps/Extinction/Extinction",
        steam_dlc_appid: Some(887_380),
        path_prefixes: &[
            "content/maps/extinction",
            "seekfreecontent/maps/extinction",
            "content/extinction",
            "seekfreecontent/extinction",
        ],
        aliases: &["extinction", "ext"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "valguero",
        display_name: "Valguero",
        map_package: "Valguero_P",
        ue_map_path: "/Game/Mods/Valguero/Valguero_P",
        steam_dlc_appid: Some(1_100_810),
        path_prefixes: &[
            "content/mods/valguero",
            "seekfreecontent/mods/valguero",
            "content/valguero",
            "seekfreecontent/valguero",
        ],
        aliases: &["valguero", "valguero_p", "val"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "genesis",
        display_name: "Genesis: Part 1",
        map_package: "Genesis",
        ue_map_path: "/Game/Maps/Genesis/Genesis",
        steam_dlc_appid: Some(1_112_810),
        path_prefixes: &[
            "content/maps/genesis",
            "seekfreecontent/maps/genesis",
            "content/genesis",
            "seekfreecontent/genesis",
        ],
        aliases: &["genesis", "genesis1", "gen1", "genesis_p"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "crystalisles",
        display_name: "Crystal Isles",
        map_package: "CrystalIsles",
        ue_map_path: "/Game/Mods/CrystalIsles/CrystalIsles",
        steam_dlc_appid: Some(1_270_830),
        path_prefixes: &[
            "content/mods/crystalisles",
            "seekfreecontent/mods/crystalisles",
            "content/crystalisles",
            "seekfreecontent/crystalisles",
        ],
        aliases: &["crystalisles", "crystal", "ci"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "gen2",
        display_name: "Genesis: Part 2",
        map_package: "Gen2",
        ue_map_path: "/Game/Maps/Genesis2/Gen2",
        steam_dlc_appid: Some(1_113_410),
        path_prefixes: &[
            "content/maps/genesis2",
            "seekfreecontent/maps/genesis2",
            "content/genesis2",
            "seekfreecontent/genesis2",
        ],
        aliases: &["gen2", "genesis2", "genesis_2", "genesispart2"],
        is_mod_map: false,
    },
    AseMapSpec {
        key: "lostisland",
        display_name: "Lost Island",
        map_package: "LostIsland",
        ue_map_path: "/Game/Mods/LostIsland/LostIsland",
        steam_dlc_appid: Some(1_691_800),
        path_prefixes: &[
            "content/mods/lostisland",
            "seekfreecontent/mods/lostisland",
            "content/lostisland",
            "seekfreecontent/lostisland",
        ],
        aliases: &["lostisland", "lost"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "fjordur",
        display_name: "Fjordur",
        map_package: "Fjordur",
        ue_map_path: "/Game/Mods/FjordurOfficial/Fjordur",
        steam_dlc_appid: Some(1_887_560),
        path_prefixes: &[
            "content/mods/fjordurofficial",
            "seekfreecontent/mods/fjordurofficial",
            "content/fjordur",
            "seekfreecontent/fjordur",
        ],
        aliases: &["fjordur", "fjordurofficial", "fjord"],
        is_mod_map: true,
    },
    AseMapSpec {
        key: "aquatica",
        display_name: "Aquatica (Abyss)",
        map_package: "Aquatica",
        ue_map_path: "/Game/Maps/Abyss/Aquatica",
        steam_dlc_appid: Some(3_537_070),
        path_prefixes: &[
            "content/maps/abyss",
            "seekfreecontent/maps/abyss",
            "content/abyss",
            "seekfreecontent/abyss",
        ],
        aliases: &["aquatica", "abyss", "aq"],
        is_mod_map: false,
    },
];

/// Resolves any UE4 map package name, directory name, or user alias to a canonical map key.
/// Returns `None` for non-official/unknown names (such as `MainMenu` or custom Workshop map mods).
pub fn canonical_map_key(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(".umap")
        .to_ascii_lowercase();
    for spec in ALL_13_MAPS {
        if spec.key == clean || spec.aliases.contains(&clean.as_str()) {
            return Some(spec.key);
        }
    }
    None
}

/// Finds the `AseMapSpec` matching a canonical key or alias.
pub fn find_map_spec(name: &str) -> Option<&'static AseMapSpec> {
    let key = canonical_map_key(name)?;
    ALL_13_MAPS.iter().find(|m| m.key == key)
}

#[inline]
fn path_has_dir_prefix(sub_after_shootergame: &str, prefix: &str) -> bool {
    sub_after_shootergame == prefix
        || sub_after_shootergame
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Exact bucket classification for every virtual file indexed by `ark-stream`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VirtualAssetBucket {
    Map(&'static str),
    PrimalEarth,
    WorkshopMod(u64),
    SharedContent,
    EngineAssets,
    Unmapped,
}

/// Classifies a normalized lowercase virtual path (`shootergame/...` or `engine/...`).
/// Uses exact path-segment boundaries so `maps/genesis/` never collides with `maps/genesis2/`.
pub fn classify_virtual_path(lower_path: &str) -> VirtualAssetBucket {
    if lower_path.is_empty()
        || lower_path.contains('\\')
        || lower_path.contains("/../")
        || lower_path.starts_with("../")
    {
        return VirtualAssetBucket::Unmapped;
    }
    if let Some(sub) = lower_path.strip_prefix("shootergame/") {
        for spec in ALL_13_MAPS {
            if spec.path_prefixes.iter().any(|p| path_has_dir_prefix(sub, p)) {
                return VirtualAssetBucket::Map(spec.key);
            }
        }
        if path_has_dir_prefix(sub, "content/primalearth")
            || path_has_dir_prefix(sub, "seekfreecontent/primalearth")
        {
            return VirtualAssetBucket::PrimalEarth;
        }
        // Numeric Workshop mods: `content/mods/<id>.mod`, `content/mods/<id>/...`, `seekfreecontent/mods/<id>/...`
        for mods_prefix in ["content/mods/", "seekfreecontent/mods/"] {
            if let Some(rest) = sub.strip_prefix(mods_prefix) {
                let first = rest.split('/').next().unwrap_or("");
                let id_str = first.strip_suffix(".mod").unwrap_or(first);
                if !id_str.is_empty() && id_str.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(mod_id) = id_str.parse::<u64>() {
                        return VirtualAssetBucket::WorkshopMod(mod_id);
                    }
                }
            }
        }
        if path_has_dir_prefix(sub, "content")
            || path_has_dir_prefix(sub, "seekfreecontent")
            || path_has_dir_prefix(sub, "plugins")
        {
            return VirtualAssetBucket::SharedContent;
        }
        return VirtualAssetBucket::Unmapped;
    }
    if let Some(sub) = lower_path.strip_prefix("engine/") {
        if path_has_dir_prefix(sub, "content")
            || path_has_dir_prefix(sub, "seekfreecontent")
            || path_has_dir_prefix(sub, "plugins")
        {
            return VirtualAssetBucket::EngineAssets;
        }
    }
    VirtualAssetBucket::Unmapped
}

/// Returns true if a normalized lowercase virtual path belongs to `map_filter`
/// (resolving UE4 map package names like `Gen2`, `Aberration_P`, `ScorchedEarth_P`,
/// `Valguero_P`, `Aquatica`, `Fjordur`, or Workshop mod IDs cleanly).
pub fn path_matches_map_filter(lower_path: &str, map_filter: &str) -> bool {
    let trimmed = map_filter.trim();
    if trimmed.is_empty() {
        return true;
    }
    if let Some(canon) = canonical_map_key(trimmed) {
        return matches!(classify_virtual_path(lower_path), VirtualAssetBucket::Map(k) if k == canon);
    }
    let needle = trimmed.to_ascii_lowercase();
    if needle.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(mod_id) = needle.parse::<u64>() {
            return matches!(classify_virtual_path(lower_path), VirtualAssetBucket::WorkshopMod(id) if id == mod_id);
        }
    }
    lower_path.contains(&needle)
}

/// Parses an ARK sublevel grid coordinate token like `a1`, `d4`, `g5`, `a10` (col `a..=l`, row `1..=16`).
fn parse_grid_token(tok: &str) -> Option<(i32, i32)> {
    let b = tok.as_bytes();
    if b.len() < 2 || b.len() > 3 {
        return None;
    }
    if !(b'a'..=b'l').contains(&b[0]) {
        return None;
    }
    let row_str = &tok[1..];
    if !row_str.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let row = row_str.parse::<i32>().ok()?;
    if !(1..=16).contains(&row) {
        return None;
    }
    let col = (b[0] - b'a') as i32;
    let x = -300_000 + col * 200_000;
    let y = -300_000 + (row - 1) * 200_000;
    Some((x, y))
}

/// Infers approximate world `(x_cm, y_cm)` coordinates for sublevel `.umap` tiles across ALL 13 maps:
/// - Bare grids: `A1_Near_WIP.umap`, `A10_Near_Eden_2.umap` (TheIsland, Extinction, Genesis, Gen2)
/// - Prefixed grids: `AB_A1_Near.umap` (Aberration), `AQ_A5_Far.umap` (Aquatica), `SE_B2_Near.umap` (ScorchedEarth),
///   `Ragnarok_G5_UW_Near_1.umap` (Ragnarok), `Valguero_C3_...`, `CI_A1_...`, `LI_B2_...`, `FJ_A3_...`
/// - UE4 WorldComposition tiles: `..._x<N>_y<M>...`
pub fn infer_all_maps_world_xy(lower_path: &str) -> Option<(i32, i32)> {
    if !lower_path.ends_with(".umap") {
        return None;
    }
    let leaf = lower_path.rsplit('/').next()?;
    let stem = leaf.strip_suffix(".umap")?;

    // Pattern 1: UE4 WorldComposition `_x<N>_y<M>` convention
    if let Some(x_pos) = stem.find("_x") {
        let rest = &stem[x_pos + 2..];
        if let Some(y_pos) = rest.find("_y") {
            let xs = &rest[..y_pos];
            let ys: String = rest[y_pos + 2..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let (Ok(gx), Ok(gy)) = (xs.parse::<i32>(), ys.parse::<i32>()) {
                return Some((gx.saturating_mul(100_000), gy.saturating_mul(100_000)));
            }
        }
    }

    // Pattern 2: Leading or prefix-delimited `<A-L><1-16>` tile token (e.g. `a1_near`, `ab_a1_far`,
    // `aq_a5_near`, `ragnarok_g5_uw_near_1`, `a10_near_eden_2`).
    for (idx, tok) in stem.split('_').enumerate() {
        // Check first 3 tokens only (`<Tile>`, `<Prefix>_<Tile>`, `<Map>_<Region>_<Tile>`)
        // to avoid false positives on trailing suffixes like `_v2`.
        if idx > 2 {
            break;
        }
        if let Some(xy) = parse_grid_token(tok) {
            return Some(xy);
        }
    }
    None
}

/// Per-bucket statistics collected by `lint_ark_root`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct BucketLintStats {
    pub key: String,
    pub display_name: String,
    pub steam_dlc_appid: Option<u32>,
    pub active_files: u64,
    pub active_raw_bytes: u64,
    pub est_zstd_wire_bytes: u64,
    pub umap_count: u64,
    pub spatial_umap_count: u64,
    pub has_main_umap: bool,
    pub sm4_files: u64,
    pub sm4_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct WorkshopModLintStats {
    pub mod_id: u64,
    pub has_mod_descriptor: bool,
    pub active_files: u64,
    pub active_raw_bytes: u64,
    pub sm4_files: u64,
    pub sm4_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct AllMapsLintReport {
    pub ark_root: String,
    pub scan_ms: f64,
    pub maps: Vec<BucketLintStats>,
    pub primal_earth: BucketLintStats,
    pub shared_content: BucketLintStats,
    pub engine_assets: BucketLintStats,
    pub workshop_mods: Vec<WorkshopModLintStats>,
    pub total_active_files: u64,
    pub total_active_raw_bytes: u64,
    pub total_est_zstd_wire_bytes: u64,
    pub total_sm4_files: u64,
    pub total_sm4_bytes: u64,
    pub unique_dirs: u64,
    pub unmapped_paths: Vec<String>,
    pub broken_norm_paths: Vec<String>,
}

/// Strictly READ-ONLY static all-maps linter across an ASE installation (`ark-stream lint`).
/// Verifies every file under `ShooterGame/{Content,SeekFreeContent,Plugins}` and
/// `Engine/{Content,SeekFreeContent,Plugins}` classifies cleanly across all 13 maps +
/// PrimalEarth + Workshop Mods + Shared/Engine, checks path normalization parity across
/// relative/absolute/`\\?\` Win32 forms, and tallies SM5 active vs `.sm4` dead weight.
pub fn lint_ark_root(ark_root: &Path) -> io::Result<AllMapsLintReport> {
    let t0 = Instant::now();
    let subtrees = [
        "ShooterGame/Content",
        "ShooterGame/SeekFreeContent",
        "ShooterGame/Plugins",
        "Engine/Content",
        "Engine/SeekFreeContent",
        "Engine/Plugins",
    ];

    let mut map_stats: Vec<BucketLintStats> = ALL_13_MAPS
        .iter()
        .map(|m| BucketLintStats {
            key: m.key.to_string(),
            display_name: m.display_name.to_string(),
            steam_dlc_appid: m.steam_dlc_appid,
            ..Default::default()
        })
        .collect();
    let map_idx_by_key: BTreeMap<&'static str, usize> = ALL_13_MAPS
        .iter()
        .enumerate()
        .map(|(i, m)| (m.key, i))
        .collect();

    let mut primal_earth = BucketLintStats {
        key: "primalearth".into(),
        display_name: "PrimalEarth (Shared)".into(),
        ..Default::default()
    };
    let mut shared_content = BucketLintStats {
        key: "shared_content".into(),
        display_name: "Shared Content / UI / Audio / Movies".into(),
        ..Default::default()
    };
    let mut engine_assets = BucketLintStats {
        key: "engine_assets".into(),
        display_name: "Engine Content / Plugins".into(),
        ..Default::default()
    };
    let mut mods: BTreeMap<u64, WorkshopModLintStats> = BTreeMap::new();
    let mut unique_dirs: HashSet<String> = HashSet::with_capacity(16_384);
    let mut unmapped_paths: Vec<String> = Vec::new();
    let mut broken_norm_paths: Vec<String> = Vec::new();

    let base_dir_str = format!(
        "{}\\ShooterGame\\Binaries\\Win64",
        ark_root.to_string_lossy().replace('/', "\\").trim_end_matches('\\')
    );
    let ark_root_win = ark_root
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string();

    let mut total_active_files = 0u64;
    let mut total_active_raw_bytes = 0u64;
    let mut total_sm4_files = 0u64;
    let mut total_sm4_bytes = 0u64;

    for sub in subtrees {
        let root = ark_root.join(sub);
        if !root.is_dir() {
            continue;
        }
        let mut stack: Vec<(std::path::PathBuf, String)> = vec![(root, sub.to_string())];
        while let Some((dir_path, rel_prefix)) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir_path) else { continue };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel_path = format!("{rel_prefix}/{name}");
                if ft.is_dir() {
                    stack.push((entry.path(), rel_path));
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let size = meta.len();
                let lower_path = rel_path.to_ascii_lowercase();
                let is_sm4 = lower_path.ends_with(".sm4");

                // Verify round-trip normalization parity for relative UE4 paths and Windows `\\?\C:\...` extended paths.
                let rel_ue4 = format!("../../../{rel_path}");
                let norm_rel = normalize_virtual_path(&rel_ue4, Some(&base_dir_str));
                let ext_prefix = if ark_root_win.len() >= 2 && ark_root_win.as_bytes()[1] == b':' {
                    ark_root_win.as_str()
                } else {
                    r"C:\ARK"
                };
                let ext_abs = format!("\\\\?\\{ext_prefix}\\{}", rel_path.replace('/', "\\"));
                let norm_ext = normalize_virtual_path(&ext_abs, Some(&base_dir_str));
                if norm_rel.as_deref() != Some(lower_path.as_str())
                    || norm_ext.as_deref() != Some(lower_path.as_str())
                {
                    if broken_norm_paths.len() < 32 {
                        broken_norm_paths.push(rel_path.clone());
                    }
                }

                // Track virtual parent directories for active files.
                if !is_sm4 {
                    let mut cur = lower_path.as_str();
                    while let Some(slash) = cur.rfind('/') {
                        let parent = &cur[..slash];
                        if !unique_dirs.insert(parent.to_string()) {
                            break;
                        }
                        cur = parent;
                    }
                    total_active_files += 1;
                    total_active_raw_bytes += size;
                } else {
                    total_sm4_files += 1;
                    total_sm4_bytes += size;
                }

                let is_umap = lower_path.ends_with(".umap");
                let has_xy = is_umap && infer_all_maps_world_xy(&lower_path).is_some();

                match classify_virtual_path(&lower_path) {
                    VirtualAssetBucket::Map(key) => {
                        let idx = map_idx_by_key[key];
                        let spec = &ALL_13_MAPS[idx];
                        let b = &mut map_stats[idx];
                        if is_sm4 {
                            b.sm4_files += 1;
                            b.sm4_bytes += size;
                        } else {
                            b.active_files += 1;
                            b.active_raw_bytes += size;
                            if is_umap {
                                b.umap_count += 1;
                                if has_xy {
                                    b.spatial_umap_count += 1;
                                }
                                let main_leaf = format!("{}.umap", spec.map_package.to_ascii_lowercase());
                                if lower_path.rsplit('/').next() == Some(main_leaf.as_str()) {
                                    b.has_main_umap = true;
                                }
                            }
                        }
                    }
                    VirtualAssetBucket::PrimalEarth => {
                        if is_sm4 {
                            primal_earth.sm4_files += 1;
                            primal_earth.sm4_bytes += size;
                        } else {
                            primal_earth.active_files += 1;
                            primal_earth.active_raw_bytes += size;
                        }
                    }
                    VirtualAssetBucket::WorkshopMod(mod_id) => {
                        let m = mods.entry(mod_id).or_insert_with(|| WorkshopModLintStats {
                            mod_id,
                            ..Default::default()
                        });
                        if lower_path == format!("shootergame/content/mods/{mod_id}.mod") {
                            m.has_mod_descriptor = true;
                        }
                        if is_sm4 {
                            m.sm4_files += 1;
                            m.sm4_bytes += size;
                        } else {
                            m.active_files += 1;
                            m.active_raw_bytes += size;
                        }
                    }
                    VirtualAssetBucket::SharedContent => {
                        if is_sm4 {
                            shared_content.sm4_files += 1;
                            shared_content.sm4_bytes += size;
                        } else {
                            shared_content.active_files += 1;
                            shared_content.active_raw_bytes += size;
                            if is_umap {
                                shared_content.umap_count += 1;
                            }
                        }
                    }
                    VirtualAssetBucket::EngineAssets => {
                        if is_sm4 {
                            engine_assets.sm4_files += 1;
                            engine_assets.sm4_bytes += size;
                        } else {
                            engine_assets.active_files += 1;
                            engine_assets.active_raw_bytes += size;
                        }
                    }
                    VirtualAssetBucket::Unmapped => {
                        if unmapped_paths.len() < 32 {
                            unmapped_paths.push(rel_path);
                        }
                    }
                }
            }
        }
    }

    let est = |raw: u64| ((raw as f64) / ASE_MEASURED_ZSTD_RATIO).round() as u64;
    for b in &mut map_stats {
        b.est_zstd_wire_bytes = est(b.active_raw_bytes);
    }
    primal_earth.est_zstd_wire_bytes = est(primal_earth.active_raw_bytes);
    shared_content.est_zstd_wire_bytes = est(shared_content.active_raw_bytes);
    engine_assets.est_zstd_wire_bytes = est(engine_assets.active_raw_bytes);

    Ok(AllMapsLintReport {
        ark_root: ark_root.to_string_lossy().into_owned(),
        scan_ms: t0.elapsed().as_secs_f64() * 1000.0,
        maps: map_stats,
        primal_earth,
        shared_content,
        engine_assets,
        workshop_mods: mods.into_values().collect(),
        total_active_files,
        total_active_raw_bytes,
        total_est_zstd_wire_bytes: est(total_active_raw_bytes),
        total_sm4_files,
        total_sm4_bytes,
        unique_dirs: unique_dirs.len() as u64,
        unmapped_paths,
        broken_norm_paths,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_13_maps_resolve_aliases_and_classify_without_collision() {
        assert_eq!(ALL_13_MAPS.len(), 13);

        let samples: &[(&str, &str, &str)] = &[
            ("TheIsland", "theisland", "shootergame/seekfreecontent/maps/theislandsubmaps/a1_near_wip.umap"),
            ("TheCenter", "thecenter", "shootergame/content/mods/thecenter/thecenter.umap"),
            ("ScorchedEarth_P", "scorchedearth", "shootergame/content/maps/scorchedearth/scorchedearth_p.umap"),
            ("ScorchedEarth", "scorchedearth", "shootergame/content/scorchedearth/dinos/wyvern.uasset"),
            ("Ragnarok", "ragnarok", "shootergame/seekfreecontent/mods/ragnarok/ragnarok_g5_uw_near_1.umap"),
            ("Aberration_P", "aberration", "shootergame/seekfreecontent/maps/aberration/ab_a1_near.umap"),
            ("Extinction", "extinction", "shootergame/content/maps/extinction/a3_far.umap"),
            ("Valguero_P", "valguero", "shootergame/content/mods/valguero/valguero_p.umap"),
            ("Genesis", "genesis", "shootergame/seekfreecontent/maps/genesis/a1_near_lunar.umap"),
            ("CrystalIsles", "crystalisles", "shootergame/content/mods/crystalisles/crystalisles.umap"),
            ("Gen2", "gen2", "shootergame/seekfreecontent/maps/genesis2/a10_near_eden_2.umap"),
            ("LostIsland", "lostisland", "shootergame/content/mods/lostisland/lostisland.umap"),
            ("Fjordur", "fjordur", "shootergame/seekfreecontent/mods/fjordurofficial/fjordur.umap"),
            ("Aquatica", "aquatica", "shootergame/seekfreecontent/maps/abyss/aq_a5_near.umap"),
        ];

        for &(alias, want_key, path) in samples {
            assert_eq!(canonical_map_key(alias), Some(want_key), "alias={alias}");
            assert_eq!(
                classify_virtual_path(path),
                VirtualAssetBucket::Map(want_key),
                "path={path}"
            );
            assert!(
                path_matches_map_filter(path, alias),
                "path={path} must match map_filter={alias}"
            );
        }

        // Genesis1 MUST NOT match Genesis2 and vice versa!
        let gen1 = "shootergame/seekfreecontent/maps/genesis/a1_near_lunar.umap";
        let gen2 = "shootergame/seekfreecontent/maps/genesis2/a10_near_eden_2.umap";
        assert!(!path_matches_map_filter(gen2, "Genesis"));
        assert!(!path_matches_map_filter(gen1, "Gen2"));

        // Workshop mods & .mod descriptors
        assert_eq!(
            classify_virtual_path("shootergame/content/mods/1404697612.mod"),
            VirtualAssetBucket::WorkshopMod(1_404_697_612)
        );
        assert_eq!(
            classify_virtual_path("shootergame/content/mods/1404697612/primalgamedata_bp.uasset"),
            VirtualAssetBucket::WorkshopMod(1_404_697_612)
        );
        assert!(path_matches_map_filter(
            "shootergame/content/mods/1404697612/data.uasset",
            "1404697612"
        ));
    }

    #[test]
    fn infer_world_xy_covers_all_map_tile_conventions() {
        assert_eq!(
            infer_all_maps_world_xy("shootergame/seekfreecontent/maps/theislandsubmaps/a1_near_wip.umap"),
            Some((-300_000, -300_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/seekfreecontent/maps/aberration/ab_b3_foliage1_far.umap"),
            Some((-100_000, 100_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/seekfreecontent/maps/abyss/aq_a5_near.umap"),
            Some((-300_000, 500_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/seekfreecontent/mods/ragnarok/ragnarok_g5_uw_near_1.umap"),
            Some((900_000, 500_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/seekfreecontent/maps/genesis2/a10_near_eden_2.umap"),
            Some((-300_000, 1_500_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/content/maps/scorchedearth/se_c2_far.umap"),
            Some((100_000, -100_000))
        );
        assert_eq!(
            infer_all_maps_world_xy("shootergame/content/mods/valguero/tile_x-2_y4_near.umap"),
            Some((-200_000, 400_000))
        );
        // Main map / non-grid files return None cleanly
        assert_eq!(
            infer_all_maps_world_xy("shootergame/content/maps/mainmenu.umap"),
            None
        );
    }

    #[test]
    fn lint_ark_root_verifies_synthetic_all_13_maps_and_mods_with_zero_unmapped() {
        let base = std::env::temp_dir().join(format!("ark-lint-all13-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let files = [
            "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap",
            "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap",
            "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap.sm4",
            "ShooterGame/Content/Mods/TheCenter/TheCenter.umap",
            "ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap",
            "ShooterGame/Content/Maps/ScorchedEarth/SE_A1_Near.umap",
            "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap",
            "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok_A1_Near_1_Final.umap",
            "ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap",
            "ShooterGame/SeekFreeContent/Maps/Aberration/AB_A1_Near.umap",
            "ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap",
            "ShooterGame/Content/Mods/Valguero/Valguero_P.umap",
            "ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap",
            "ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap",
            "ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap",
            "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap",
            "ShooterGame/Content/Mods/LostIsland/LostIsland.umap",
            "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap",
            "ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap",
            "ShooterGame/SeekFreeContent/Maps/Abyss/AQ_A5_Near.umap",
            "ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
            "ShooterGame/Content/Mods/1404697612.mod",
            "ShooterGame/Content/Mods/1404697612/mod.info",
            "ShooterGame/Content/Mods/1404697612/Data.uasset",
            "ShooterGame/Content/Cookinfo.bin",
            "Engine/Content/EngineMaterials/DefaultMaterial.uasset",
        ];
        for rel in files {
            let p = base.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, vec![0xABu8; 4096]).unwrap();
        }
        let report = lint_ark_root(&base).unwrap();
        assert!(report.unmapped_paths.is_empty(), "unmapped: {:?}", report.unmapped_paths);
        assert!(
            report.broken_norm_paths.is_empty(),
            "broken_norm: {:?}",
            report.broken_norm_paths
        );
        assert_eq!(report.maps.len(), 13);
        for m in &report.maps {
            assert!(m.active_files >= 1, "map {} missing active files", m.key);
            assert!(m.has_main_umap, "map {} missing main umap", m.key);
        }
        assert_eq!(report.total_sm4_files, 1);
        assert_eq!(report.total_sm4_bytes, 4096);
        assert_eq!(report.workshop_mods.len(), 1);
        assert!(report.workshop_mods[0].has_mod_descriptor);
        let _ = fs::remove_dir_all(&base);
    }
}
