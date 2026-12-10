//! ASE Layer-1B offline World Atlas extractor (`pdbscan atlas`): scans ShooterGame/Content/Maps/,
//! official DLC map directories under Content/Mods/, and Content/WorldSettingsOverrides/ read-only
//! in < 2 s to emit `target/pdbscan-index/ase-world-atlas.json` with spatial grids & extreme regimes.

use crate::outln;
use crate::parity::{json_escape, resolve_ark_root};
use crate::scan::index_dir;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const DEFAULT_ATLAS_OUT_NAME: &str = "ase-world-atlas.json";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GridCounts {
    pub xy_grid_cells: usize,
    pub near: usize,
    pub far: usize,
    pub underworld: usize,
    pub cave: usize,
    pub lunar: usize,
    pub space: usize,
    pub ocean: usize,
    pub boss: usize,
    pub foliage: usize,
    pub sky_lighting: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldSettingsOverrideEntry {
    pub file: String,
    pub map_name: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MapAtlasEntry {
    pub map_name: String,
    pub installed: bool,
    pub source_dir: String,
    pub root_umap: Option<String>,
    pub world_settings_override: Option<String>,
    pub submaps: BTreeSet<String>,
    pub xy_cells: BTreeSet<String>,
    pub detected_grids: BTreeSet<String>,
    pub grid_counts: GridCounts,
    pub regimes: BTreeSet<String>,
    pub regime_evidence: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct RegimeCoverageEntry {
    pub regime: String,
    pub title: String,
    pub recommended_map: String,
    pub installed_maps: Vec<String>,
    pub evidence_submaps: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WorldAtlasSummary {
    pub maps_total: usize,
    pub maps_installed: usize,
    pub maps_uninstalled_declared: usize,
    pub maps_dir_umaps: usize,
    pub dlc_mods_umaps: usize,
    pub utility_umaps: usize,
    pub workshop_mod_umaps: usize,
    pub total_official_umaps: usize,
    pub world_settings_overrides: usize,
    pub regimes_covered: usize,
}

#[derive(Debug, Clone)]
pub struct AseWorldAtlasReport {
    pub ark_root: String,
    pub elapsed_ms: f64,
    pub summary: WorldAtlasSummary,
    pub world_settings_overrides: Vec<WorldSettingsOverrideEntry>,
    pub utility_umaps: Vec<String>,
    pub maps: BTreeMap<String, MapAtlasEntry>,
    pub regime_covering_set: Vec<RegimeCoverageEntry>,
}

/// Normalize ASE directory / override stem to a canonical map name so `Content/Maps/Genesis2`,
/// `Content/Maps/TheIslandSubMaps`, `Content/Maps/Abyss`, and `WorldSettingsEventOverrides_*` join cleanly.
pub fn canonicalize_map_name(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "theislandsubmaps" | "theisland" | "theisland_p" => "TheIsland".into(),
        "genesis2" | "gen2" => "Gen2".into(),
        "genesis" | "gen1" => "Genesis".into(),
        "aberration" | "aberration_p" => "Aberration".into(),
        "abyss" | "aquatica" | "aquatica_p" => "Aquatica".into(),
        "extinction" | "extinction_p" => "Extinction".into(),
        "ragnarok" | "ragnarok_p" => "Ragnarok".into(),
        "scorchedearth" | "scorchedearth_p" => "ScorchedEarth".into(),
        "thecenter" | "thecenter_p" => "TheCenter".into(),
        "valguero" | "valguero_p" => "Valguero".into(),
        "crystalisles" | "crystalisles_p" => "CrystalIsles".into(),
        "lostisland" | "lostisland_p" => "LostIsland".into(),
        "fjordur" | "fjordur_p" => "Fjordur".into(),
        _ => trimmed.to_string(),
    }
}

/// Split an ASE submap stem into lowercase tokens on `_`, `-`, and `/` plus camel-case transitions.
fn tokenize_stem(stem: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = stem.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '_' || ch == '-' || ch == '/' || ch == '\\' || ch == '.' || ch == ' ' {
            if !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            continue;
        }
        if !cur.is_empty() && ch.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
            if prev.is_ascii_lowercase() || (prev.is_ascii_uppercase() && next_lower) {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        tokens.push(cur.to_ascii_lowercase());
    }
    tokens
}

/// Extract an `XYGrid` coordinate like `A1`, `B4`, `H10` from a submap stem (e.g. `A1_Near`, `AB_A2_Foliage1_Far`, `AQ_B4_NearSUB`, `Ragnarok_A1_Far_Final`).
pub fn extract_xy_grid_cell(stem: &str) -> Option<String> {
    for raw_part in stem.split(|c: char| c == '_' || c == '-' || c == '/') {
        let b = raw_part.as_bytes();
        if (b.len() == 2 || b.len() == 3)
            && b[0].is_ascii_alphabetic()
            && b[1..].iter().all(|c| c.is_ascii_digit())
        {
            let col = b[0].to_ascii_uppercase() as char;
            if ('A'..='P').contains(&col) {
                let row: u32 = raw_part[1..].parse().ok()?;
                if (1..=20).contains(&row) {
                    return Some(format!("{col}{row}"));
                }
            }
        }
    }
    None
}

fn has_token(tokens: &[String], needles: &[&str]) -> bool {
    tokens.iter().any(|t| needles.iter().any(|n| t == n))
}

fn has_substr(lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| lower.contains(n))
}

fn push_evidence(entry: &mut MapAtlasEntry, regime: &str, stem: &str) {
    let list = entry.regime_evidence.entry(regime.to_string()).or_default();
    if list.len() < 5 && !list.iter().any(|s| s == stem) {
        list.push(stem.to_string());
    }
}

/// Analyze all discovered submaps of a map entry to populate `xy_cells`, `detected_grids`,
/// `grid_counts`, `regimes`, and `regime_evidence` purely from submap topology.
pub fn analyze_map_entry(entry: &mut MapAtlasEntry) {
    entry.xy_cells.clear();
    entry.detected_grids.clear();
    entry.grid_counts = GridCounts::default();
    entry.regimes.clear();
    entry.regime_evidence.clear();

    let submaps_snapshot: Vec<String> = entry.submaps.iter().cloned().collect();
    for stem in &submaps_snapshot {
        let lower = stem.to_ascii_lowercase();
        let tokens = tokenize_stem(stem);

        if let Some(cell) = extract_xy_grid_cell(stem) {
            entry.xy_cells.insert(cell);
        }
        if has_token(&tokens, &["near", "nearsub", "nearsub1", "nearsub2"])
            || lower.contains("_near")
            || lower.ends_with("near")
        {
            entry.grid_counts.near += 1;
        }
        if has_token(&tokens, &["far"]) || lower.contains("_far") || lower.ends_with("far") {
            entry.grid_counts.far += 1;
        }
        if has_substr(
            &lower,
            &[
                "underworld",
                "trench",
                "abyss",
                "depths",
                "subterranean",
                "crater",
                "biolum",
                "element_dungeon",
                "rad",
                "hazard",
            ],
        ) {
            entry.grid_counts.underworld += 1;
            entry.regimes.insert("underground_rad_cave".into());
            push_evidence(entry, "underground_rad_cave", stem);
        }
        if has_substr(&lower, &["cave", "cavern", "dungeon", "grotto"]) {
            entry.grid_counts.cave += 1;
            entry.regimes.insert("underground_rad_cave".into());
            push_evidence(entry, "underground_rad_cave", stem);
        }
        if has_substr(&lower, &["lunar"]) {
            entry.grid_counts.lunar += 1;
            entry.regimes.insert("zero_g_space".into());
            push_evidence(entry, "zero_g_space", stem);
        }
        if has_substr(
            &lower,
            &["space", "backdrop_ship", "tektrench", "asteroid", "vacuum", "rockwell"],
        ) {
            entry.grid_counts.space += 1;
            entry.regimes.insert("zero_g_space".into());
            push_evidence(entry, "zero_g_space", stem);
        }
        if has_substr(
            &lower,
            &[
                "ocean",
                "underwater",
                "deepsea",
                "shallows",
                "brineflood",
                "boilingsea",
                "abyss",
                "depths",
            ],
        ) {
            entry.grid_counts.ocean += 1;
            entry.regimes.insert("deep_ocean".into());
            push_evidence(entry, "deep_ocean", stem);
        }
        if has_substr(
            &lower,
            &["boss", "arena", "ascension", "finalbattle", "mission_"],
        ) {
            entry.grid_counts.boss += 1;
            entry.regimes.insert("boss_arena_instance".into());
            push_evidence(entry, "boss_arena_instance", stem);
        }
        if has_substr(
            &lower,
            &[
                "foliage",
                "clutter",
                "canopy",
                "forest",
                "jungle",
                "swamp",
                "bog",
                "gardens",
                "eden",
                "fertile",
                "plains",
            ],
        ) {
            entry.grid_counts.foliage += 1;
            entry.regimes.insert("dense_foliage_base".into());
            push_evidence(entry, "dense_foliage_base", stem);
        }
        if has_substr(
            &lower,
            &[
                "skybox",
                "skylight",
                "backdrop",
                "vista",
                "cloud",
                "weather",
                "landscape",
                "overworld",
            ],
        ) {
            entry.grid_counts.sky_lighting += 1;
            entry.regimes.insert("clouds_sky".into());
            push_evidence(entry, "clouds_sky", stem);
        }
        if has_substr(
            &lower,
            &[
                "sanctuary",
                "city",
                "tektrench",
                "backdrop_ship",
                "researchlab",
                "castle",
                "ruins",
            ],
        ) {
            entry.regimes.insert("urban_megastructure".into());
            push_evidence(entry, "urban_megastructure", stem);
        }
        if has_substr(
            &lower,
            &[
                "volcan",
                "lava",
                "magma",
                "desertdome",
                "desert",
                "sulfur",
                "boilingsea",
                "scorched",
            ],
        ) {
            entry.regimes.insert("extreme_heat_volcanic".into());
            push_evidence(entry, "extreme_heat_volcanic", stem);
        }
    }

    entry.grid_counts.xy_grid_cells = entry.xy_cells.len();

    if entry.grid_counts.xy_grid_cells > 0 {
        entry.detected_grids.insert("XYGrid".into());
    }
    if entry.grid_counts.near > 0 {
        entry.detected_grids.insert("Near".into());
    }
    if entry.grid_counts.far > 0 {
        entry.detected_grids.insert("Far".into());
    }
    if entry.grid_counts.underworld > 0 {
        entry.detected_grids.insert("Underworld".into());
    }
    if entry.grid_counts.cave > 0 {
        entry.detected_grids.insert("Cave".into());
    }
    if entry.grid_counts.lunar > 0 {
        entry.detected_grids.insert("Lunar".into());
    }
    if entry.grid_counts.space > 0 {
        entry.detected_grids.insert("Space".into());
    }
    if entry.grid_counts.ocean > 0 {
        entry.detected_grids.insert("Ocean".into());
    }
    if entry.grid_counts.boss > 0 {
        entry.detected_grids.insert("Boss".into());
    }

    // Any installed open-world XYGrid map with Near/Far streaming rings also exercises foliage/base & sky regimes.
    if entry.installed && entry.grid_counts.xy_grid_cells > 0 && entry.grid_counts.near > 0 {
        if !entry.regimes.contains("dense_foliage_base") {
            entry.regimes.insert("dense_foliage_base".into());
            if let Some(sample) = submaps_snapshot
                .iter()
                .find(|s| s.to_ascii_lowercase().contains("near"))
            {
                push_evidence(entry, "dense_foliage_base", sample);
            }
        }
        if entry.grid_counts.far > 0 && !entry.regimes.contains("clouds_sky") {
            entry.regimes.insert("clouds_sky".into());
            if let Some(sample) = submaps_snapshot
                .iter()
                .find(|s| s.to_ascii_lowercase().contains("far"))
            {
                push_evidence(entry, "clouds_sky", sample);
            }
        }
    }
}

fn regime_title(id: &str) -> &'static str {
    match id {
        "zero_g_space" => "Zero-G Space / Low-Gravity Lunar",
        "underground_rad_cave" => "Underground / Radiation Cave & Trench",
        "deep_ocean" => "Deep Ocean / Underwater Trench",
        "clouds_sky" => "Clouds / Skybox / High-Altitude Overworld",
        "dense_foliage_base" => "Dense Foliage / Canopy & Base Streaming",
        "urban_megastructure" => "Urban Sanctuary / Tek Megastructure",
        "extreme_heat_volcanic" => "Volcanic / Magma / Desert Dome",
        "boss_arena_instance" => "Boss Arena / Ascension Instance",
        _ => "General World Regime",
    }
}

/// Canonical order for the extreme-regime covering set.
const REGIME_ORDER: &[&str] = &[
    "zero_g_space",
    "underground_rad_cave",
    "deep_ocean",
    "clouds_sky",
    "dense_foliage_base",
    "urban_megastructure",
    "extreme_heat_volcanic",
    "boss_arena_instance",
];

/// Synthesize the global extreme-regime covering set strictly from installed maps' measured topology evidence.
pub fn synthesize_regime_covering_set(maps: &BTreeMap<String, MapAtlasEntry>) -> Vec<RegimeCoverageEntry> {
    let mut out = Vec::new();
    for &regime in REGIME_ORDER {
        let mut candidates: Vec<(&MapAtlasEntry, usize)> = Vec::new();
        for m in maps.values() {
            if !m.installed || !m.regimes.contains(regime) {
                continue;
            }
            // Score strictly by measured submap evidence count for this regime (zero hardcoded map names!).
            let score = match regime {
                "zero_g_space" => m.grid_counts.space * 3 + m.grid_counts.lunar * 2,
                "underground_rad_cave" => m.grid_counts.underworld * 2 + m.grid_counts.cave,
                "deep_ocean" => m.grid_counts.ocean * 2 + m.grid_counts.underworld,
                "clouds_sky" => m.grid_counts.sky_lighting * 2 + m.grid_counts.far,
                "dense_foliage_base" => m.grid_counts.foliage * 3 + m.grid_counts.near,
                "urban_megastructure" => {
                    m.regime_evidence
                        .get(regime)
                        .map_or(0, Vec::len)
                        * 10
                        + m.submaps.len()
                }
                "extreme_heat_volcanic" => {
                    m.regime_evidence
                        .get(regime)
                        .map_or(0, Vec::len)
                        * 10
                        + m.submaps.len()
                }
                "boss_arena_instance" => m.grid_counts.boss * 2,
                _ => m.submaps.len(),
            };
            candidates.push((m, score));
        }
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then(b.0.submaps.len().cmp(&a.0.submaps.len()))
                .then(a.0.map_name.cmp(&b.0.map_name))
        });
        let best = candidates[0].0;
        let installed_maps: Vec<String> = candidates.iter().map(|(m, _)| m.map_name.clone()).collect();
        let evidence_submaps = best
            .regime_evidence
            .get(regime)
            .cloned()
            .unwrap_or_default();
        out.push(RegimeCoverageEntry {
            regime: regime.to_string(),
            title: regime_title(regime).to_string(),
            recommended_map: best.map_name.clone(),
            installed_maps,
            evidence_submaps,
        });
    }
    out
}

fn walk_umaps_recursive(dir: &Path, root: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk_umaps_recursive(&p, root, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("umap"))
        {
            if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn is_utility_map_bucket(top_seg: &str) -> bool {
    let lower = top_seg.to_ascii_lowercase();
    lower == "pgark"
        || lower == "testmaps"
        || lower == "mainmenu.umap"
        || lower == "shooterentry.umap"
        || lower.ends_with("_sharedassets")
}

fn is_numeric_workshop_id(dir_name: &str) -> bool {
    !dir_name.is_empty() && dir_name.bytes().all(|b| b.is_ascii_digit())
}

/// Pure offline atlas builder from already-enumerated paths (enables millisecond offline unit tests).
pub fn build_world_atlas_from_inventory(
    ark_root: &str,
    maps_dir_umaps: &[String],
    dlc_mods_umaps: &[(String, Vec<String>)],
    workshop_mod_umaps: usize,
    overrides: &[WorldSettingsOverrideEntry],
    elapsed_ms: f64,
) -> AseWorldAtlasReport {
    let mut maps: BTreeMap<String, MapAtlasEntry> = BTreeMap::new();
    let mut utility_umaps: Vec<String> = Vec::new();

    // 1. Seed all official maps declared in Content/WorldSettingsOverrides/.
    for ov in overrides {
        let key = canonicalize_map_name(&ov.map_name);
        let entry = maps.entry(key.clone()).or_insert_with(|| MapAtlasEntry {
            map_name: key,
            ..Default::default()
        });
        entry.world_settings_override = Some(ov.file.clone());
    }

    // 2. Ingest ShooterGame/Content/Maps/ `.umap` files.
    let mut official_umap_count = 0usize;
    for rel in maps_dir_umaps {
        let norm = rel.replace('\\', "/");
        let Some(top_seg) = norm.split('/').next() else {
            continue;
        };
        if is_utility_map_bucket(top_seg) {
            utility_umaps.push(format!("Maps/{norm}"));
            continue;
        }
        let stem = Path::new(&norm)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if stem.is_empty() {
            continue;
        }
        official_umap_count += 1;
        let map_key = canonicalize_map_name(top_seg);
        let entry = maps.entry(map_key.clone()).or_insert_with(|| MapAtlasEntry {
            map_name: map_key.clone(),
            ..Default::default()
        });
        entry.installed = true;
        if entry.source_dir.is_empty() {
            entry.source_dir = format!("Maps/{top_seg}");
        }
        let stem_canon = canonicalize_map_name(&stem);
        if stem_canon.eq_ignore_ascii_case(&entry.map_name)
            || stem.eq_ignore_ascii_case(&format!("{}_P", entry.map_name))
        {
            entry.root_umap = Some(format!("ShooterGame/Content/Maps/{norm}"));
        }
        entry.submaps.insert(stem);
    }

    // 3. Ingest official non-numeric DLC map folders under ShooterGame/Content/Mods/<MapName>/.
    let mut dlc_umap_total = 0usize;
    for (mod_dir, rels) in dlc_mods_umaps {
        let map_key = canonicalize_map_name(mod_dir);
        let entry = maps.entry(map_key.clone()).or_insert_with(|| MapAtlasEntry {
            map_name: map_key.clone(),
            ..Default::default()
        });
        for rel in rels {
            let norm = rel.replace('\\', "/");
            let stem = Path::new(&norm)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if stem.is_empty() {
                continue;
            }
            dlc_umap_total += 1;
            official_umap_count += 1;
            entry.installed = true;
            if entry.source_dir.is_empty() {
                entry.source_dir = format!("Mods/{mod_dir}");
            }
            let stem_canon = canonicalize_map_name(&stem);
            if stem_canon.eq_ignore_ascii_case(&entry.map_name)
                || stem.eq_ignore_ascii_case(&format!("{}_P", entry.map_name))
            {
                entry.root_umap = Some(format!("ShooterGame/Content/Mods/{mod_dir}/{norm}"));
            }
            entry.submaps.insert(stem);
        }
    }

    utility_umaps.sort();
    for entry in maps.values_mut() {
        analyze_map_entry(entry);
    }

    let regime_covering_set = synthesize_regime_covering_set(&maps);
    let maps_installed = maps.values().filter(|m| m.installed).count();
    let maps_total = maps.len();

    AseWorldAtlasReport {
        ark_root: ark_root.to_string(),
        elapsed_ms,
        summary: WorldAtlasSummary {
            maps_total,
            maps_installed,
            maps_uninstalled_declared: maps_total.saturating_sub(maps_installed),
            maps_dir_umaps: maps_dir_umaps.len(),
            dlc_mods_umaps: dlc_umap_total,
            utility_umaps: utility_umaps.len(),
            workshop_mod_umaps,
            total_official_umaps: official_umap_count,
            world_settings_overrides: overrides.len(),
            regimes_covered: regime_covering_set.len(),
        },
        world_settings_overrides: overrides.to_vec(),
        utility_umaps,
        maps,
        regime_covering_set,
    }
}

/// Scan an ASE install root read-only on disk and build `AseWorldAtlasReport` in < 2 s.
pub fn scan_ase_world_atlas(ark_root: &Path) -> Result<AseWorldAtlasReport, String> {
    let t0 = Instant::now();
    let content_dir = ark_root.join("ShooterGame").join("Content");
    let maps_dir = content_dir.join("Maps");
    if !maps_dir.is_dir() {
        return Err(format!("Maps directory not found at {}", maps_dir.display()));
    }

    let mut maps_dir_umaps = Vec::new();
    walk_umaps_recursive(&maps_dir, &maps_dir, &mut maps_dir_umaps);
    maps_dir_umaps.sort();

    let mut dlc_mods_umaps: Vec<(String, Vec<String>)> = Vec::new();
    let mut workshop_mod_umaps = 0usize;
    let mods_dir = content_dir.join("Mods");
    if mods_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&mods_dir) {
            let mut dirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    p.is_dir().then(|| (e.file_name().to_string_lossy().into_owned(), p))
                })
                .collect();
            dirs.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, dir_path) in dirs {
                let mut found = Vec::new();
                walk_umaps_recursive(&dir_path, &dir_path, &mut found);
                if found.is_empty() {
                    continue;
                }
                if is_numeric_workshop_id(&name) {
                    workshop_mod_umaps += found.len();
                } else {
                    found.sort();
                    dlc_mods_umaps.push((name, found));
                }
            }
        }
    }

    let mut overrides = Vec::new();
    let ov_dir = content_dir.join("WorldSettingsOverrides");
    if ov_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&ov_dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if !p.is_file() {
                    continue;
                }
                let fname = ent.file_name().to_string_lossy().into_owned();
                if !fname.to_ascii_lowercase().ends_with(".uasset") {
                    continue;
                }
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let raw_map = stem
                    .strip_prefix("WorldSettingsEventOverrides_")
                    .or_else(|| stem.strip_prefix("WorldSettingsOverrides_"))
                    .unwrap_or(stem);
                let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                overrides.push(WorldSettingsOverrideEntry {
                    file: format!("ShooterGame/Content/WorldSettingsOverrides/{fname}"),
                    map_name: canonicalize_map_name(raw_map),
                    bytes,
                });
            }
        }
    }
    overrides.sort_by(|a, b| a.map_name.cmp(&b.map_name).then(a.file.cmp(&b.file)));

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok(build_world_atlas_from_inventory(
        &ark_root.to_string_lossy(),
        &maps_dir_umaps,
        &dlc_mods_umaps,
        workshop_mod_umaps,
        &overrides,
        elapsed_ms,
    ))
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

/// Format `AseWorldAtlasReport` to deterministic JSON (`target/pdbscan-index/ase-world-atlas.json`).
pub fn format_world_atlas_json(report: &AseWorldAtlasReport) -> String {
    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str("  \"schema\": 1,\n");
    out.push_str("  \"game\": \"ASE\",\n");
    out.push_str(&format!("  \"ark_root\": {},\n", json_escape(&report.ark_root)));
    out.push_str(&format!("  \"elapsed_ms\": {:.1},\n", report.elapsed_ms));
    out.push_str(&format!(
        "  \"summary\": {{\"maps_total\":{},\"maps_installed\":{},\"maps_uninstalled_declared\":{},\"maps_dir_umaps\":{},\"dlc_mods_umaps\":{},\"utility_umaps\":{},\"workshop_mod_umaps\":{},\"total_official_umaps\":{},\"world_settings_overrides\":{},\"regimes_covered\":{}}},\n",
        report.summary.maps_total,
        report.summary.maps_installed,
        report.summary.maps_uninstalled_declared,
        report.summary.maps_dir_umaps,
        report.summary.dlc_mods_umaps,
        report.summary.utility_umaps,
        report.summary.workshop_mod_umaps,
        report.summary.total_official_umaps,
        report.summary.world_settings_overrides,
        report.summary.regimes_covered
    ));
    out.push_str("  \"reflected_contracts\": {\n");
    out.push_str("    \"ue_version\": \"4.5-ASE\",\n");
    out.push_str("    \"tracked_actor_classes\": [\"ANPCZoneManager\",\"ABiomeZoneVolume\",\"APhysicsVolume\",\"APainCausingVolume\",\"ADayCycleManager\",\"UWorldComposition\",\"ULevelStreaming\"]\n");
    out.push_str("  },\n");

    out.push_str("  \"world_settings_overrides\": [\n");
    for (i, ov) in report.world_settings_overrides.iter().enumerate() {
        let comma = if i + 1 < report.world_settings_overrides.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"map_name\":{},\"file\":{},\"bytes\":{}}}{comma}\n",
            json_escape(&ov.map_name),
            json_escape(&ov.file),
            ov.bytes
        ));
    }
    out.push_str("  ],\n");

    out.push_str(&format!(
        "  \"utility_umaps\": {},\n",
        fmt_str_array(report.utility_umaps.iter().map(String::as_str))
    ));

    out.push_str("  \"regime_covering_set\": [\n");
    for (i, rc) in report.regime_covering_set.iter().enumerate() {
        let comma = if i + 1 < report.regime_covering_set.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"regime\":{},\"title\":{},\"recommended_map\":{},\"installed_maps\":{},\"evidence_submaps\":{}}}{comma}\n",
            json_escape(&rc.regime),
            json_escape(&rc.title),
            json_escape(&rc.recommended_map),
            fmt_str_array(rc.installed_maps.iter().map(String::as_str)),
            fmt_str_array(rc.evidence_submaps.iter().map(String::as_str))
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"maps\": [\n");
    let map_list: Vec<&MapAtlasEntry> = report.maps.values().collect();
    for (i, m) in map_list.iter().enumerate() {
        let comma = if i + 1 < map_list.len() { "," } else { "" };
        let root_umap = match &m.root_umap {
            Some(s) => json_escape(s),
            None => "null".to_string(),
        };
        let ws_ov = match &m.world_settings_override {
            Some(s) => json_escape(s),
            None => "null".to_string(),
        };
        let mut ev_pairs = Vec::new();
        for (rk, evs) in &m.regime_evidence {
            ev_pairs.push(format!(
                "{}:{}",
                json_escape(rk),
                fmt_str_array(evs.iter().map(String::as_str))
            ));
        }
        out.push_str(&format!(
            "    {{\"map_name\":{},\"installed\":{},\"source_dir\":{},\"root_umap\":{},\"world_settings_override\":{},\"submap_count\":{},\"detected_grids\":{},\"grid_counts\":{{\"xy_grid_cells\":{},\"near\":{},\"far\":{},\"underworld\":{},\"cave\":{},\"lunar\":{},\"space\":{},\"ocean\":{},\"boss\":{},\"foliage\":{},\"sky_lighting\":{}}},\"xy_cells\":{},\"regimes\":{},\"regime_evidence\":{{{}}},\"submaps\":{}}}{comma}\n",
            json_escape(&m.map_name),
            m.installed,
            json_escape(&m.source_dir),
            root_umap,
            ws_ov,
            m.submaps.len(),
            fmt_str_array(m.detected_grids.iter().map(String::as_str)),
            m.grid_counts.xy_grid_cells,
            m.grid_counts.near,
            m.grid_counts.far,
            m.grid_counts.underworld,
            m.grid_counts.cave,
            m.grid_counts.lunar,
            m.grid_counts.space,
            m.grid_counts.ocean,
            m.grid_counts.boss,
            m.grid_counts.foliage,
            m.grid_counts.sky_lighting,
            fmt_str_array(m.xy_cells.iter().map(String::as_str)),
            fmt_str_array(m.regimes.iter().map(String::as_str)),
            ev_pairs.join(","),
            fmt_str_array(m.submaps.iter().map(String::as_str))
        ));
    }
    out.push_str("  ]\n");
    out.push_str("}\n");
    out
}

/// CLI entrypoint for `pdbscan [client|server|<pdb>] atlas [--ark-dir <dir>] [--out <file>] [--json]`.
pub fn cmd_atlas(pdb_path: &Path, args: &[String]) {
    let mut ark_dir_override: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut emit_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ark-dir" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    ark_dir_override = Some(PathBuf::from(v));
                }
            }
            "--out" | "-o" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    out_path = Some(PathBuf::from(v));
                }
            }
            "--json" => emit_json = true,
            "--help" | "-h" => {
                outln!("usage: pdbscan [client|server|<pdb>] atlas [--ark-dir <dir>] [--out <file>] [--json]");
                return;
            }
            other => {
                eprintln!("atlas: unknown flag {other:?}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let ark_root = ark_dir_override
        .or_else(|| resolve_ark_root(pdb_path))
        .unwrap_or_else(|| {
            eprintln!("atlas: could not locate ASE install dir (set ARK_DIR or pass --ark-dir)");
            std::process::exit(1);
        });

    let report = scan_ase_world_atlas(&ark_root).unwrap_or_else(|e| {
        eprintln!("atlas failed: {e}");
        std::process::exit(1);
    });

    let dest = out_path.unwrap_or_else(|| index_dir().join(DEFAULT_ATLAS_OUT_NAME));
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let json = format_world_atlas_json(&report);
    if let Err(e) = fs::write(&dest, &json) {
        eprintln!("atlas: failed to write {}: {e}", dest.display());
        std::process::exit(1);
    }

    if emit_json {
        outln!("{json}");
        return;
    }

    outln!(
        "ASE Offline World Atlas ({:.1} ms) -> {}",
        report.elapsed_ms,
        dest.display()
    );
    outln!(
        "  Maps: {}/{} installed ({} WorldSettingsOverrides) | UMaps: {} in Content/Maps + {} in DLC Mods ({} official, {} utility, {} workshop)",
        report.summary.maps_installed,
        report.summary.maps_total,
        report.summary.world_settings_overrides,
        report.summary.maps_dir_umaps,
        report.summary.dlc_mods_umaps,
        report.summary.total_official_umaps,
        report.summary.utility_umaps,
        report.summary.workshop_mod_umaps
    );
    for m in report.maps.values() {
        let status = if m.installed { "INSTALLED" } else { "DECLARED " };
        let grids: Vec<&str> = m.detected_grids.iter().map(String::as_str).collect();
        let regimes: Vec<&str> = m.regimes.iter().map(String::as_str).collect();
        outln!(
            "  [{status}] {:14} {:>4} submaps | grids=[{}] | regimes=[{}]",
            m.map_name,
            m.submaps.len(),
            grids.join(","),
            regimes.join(",")
        );
    }
    outln!(
        "  Extreme-Regime Covering Set ({} regimes):",
        report.regime_covering_set.len()
    );
    for rc in &report.regime_covering_set {
        outln!(
            "    {:22} -> {:12} (covered by: {})",
            rc.regime,
            rc.recommended_map,
            rc.installed_maps.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_xy_grid_coordinates_across_all_ase_map_conventions() {
        assert_eq!(extract_xy_grid_cell("A1_Near_WIP"), Some("A1".into()));
        assert_eq!(extract_xy_grid_cell("A10_Far_Eden_2"), Some("A10".into()));
        assert_eq!(extract_xy_grid_cell("AB_A2_Foliage1_Far"), Some("A2".into()));
        assert_eq!(extract_xy_grid_cell("AQ_B4_NearSUB"), Some("B4".into()));
        assert_eq!(extract_xy_grid_cell("Ragnarok_C3_Underwater_Near"), Some("C3".into()));
        assert_eq!(extract_xy_grid_cell("BossArena_FinalBoss"), None);
        assert_eq!(extract_xy_grid_cell("Cave_Underwater_East"), None);
    }

    #[test]
    fn builds_world_atlas_and_synthesizes_covering_set_purely_from_topology() {
        let maps_dir_umaps = vec![
            "TheIslandSubMaps/TheIsland.umap".to_string(),
            "TheIslandSubMaps/A1_Near.umap".to_string(),
            "TheIslandSubMaps/A1_Far.umap".to_string(),
            "TheIslandSubMaps/Cave_Underwater_East.umap".to_string(),
            "TheIslandSubMaps/BossArena_Dragon.umap".to_string(),
            "Genesis2/Gen2.umap".to_string(),
            "Genesis2/A1_Near_Gardens_2.umap".to_string(),
            "Genesis2/Backdrop_Ship.umap".to_string(),
            "Genesis2/MasterIBL_TekTrench.umap".to_string(),
            "Genesis/Genesis.umap".to_string(),
            "Genesis/A1_Near_Lunar.umap".to_string(),
            "Genesis/A3_Near_Ocean.umap".to_string(),
            "Genesis/A5_Near_Volcanic.umap".to_string(),
            "Aberration/Aberration_P.umap".to_string(),
            "Aberration/AB_A2_Foliage1_Far.umap".to_string(),
            "Aberration/AB_Drake_Trench_Near.umap".to_string(),
            "Aberration/AB_BioLum_Dungeons.umap".to_string(),
            "Abyss/AQ_Landscape_Abyss.umap".to_string(),
            "Abyss/AQ_Landscape_Depths.umap".to_string(),
            "Abyss/AQ_Abyss_Foliage_Near.umap".to_string(),
            "Extinction/Extinction.umap".to_string(),
            "Extinction/MasterIBL_City.umap".to_string(),
            "Extinction/Ext_Skybox.umap".to_string(),
            "MainMenu.umap".to_string(),
            "PGARK/PGARK.umap".to_string(),
        ];
        let dlc_mods = vec![(
            "Ragnarok".to_string(),
            vec![
                "Ragnarok.umap".to_string(),
                "Ragnarok_A1_Cave.umap".to_string(),
                "Ragnarok_A1_Underwater.umap".to_string(),
            ],
        )];
        let overrides = vec![
            WorldSettingsOverrideEntry {
                file: "ShooterGame/Content/WorldSettingsOverrides/WorldSettingsEventOverrides_TheIsland.uasset".into(),
                map_name: "TheIsland".into(),
                bytes: 4698,
            },
            WorldSettingsOverrideEntry {
                file: "ShooterGame/Content/WorldSettingsOverrides/WorldSettingsEventOverrides_ScorchedEarth.uasset".into(),
                map_name: "ScorchedEarth".into(),
                bytes: 4718,
            },
            WorldSettingsOverrideEntry {
                file: "ShooterGame/Content/WorldSettingsOverrides/WorldSettingsEventOverrides_Gen2.uasset".into(),
                map_name: "Gen2".into(),
                bytes: 4673,
            },
            WorldSettingsOverrideEntry {
                file: "ShooterGame/Content/WorldSettingsOverrides/WorldSettingsEventOverrides_Aquatica.uasset".into(),
                map_name: "Aquatica".into(),
                bytes: 4693,
            },
        ];

        let report = build_world_atlas_from_inventory(
            "C:/Steam/ARK",
            &maps_dir_umaps,
            &dlc_mods,
            7,
            &overrides,
            12.3,
        );

        assert_eq!(report.summary.maps_installed, 7);
        assert_eq!(report.summary.maps_uninstalled_declared, 1); // ScorchedEarth
        assert_eq!(report.summary.utility_umaps, 2);
        assert_eq!(report.summary.workshop_mod_umaps, 7);
        assert_eq!(report.summary.world_settings_overrides, 4);

        let gen2 = report.maps.get("Gen2").expect("Gen2");
        assert!(gen2.installed);
        assert!(gen2.detected_grids.contains("Space"));
        assert!(gen2.detected_grids.contains("XYGrid"));
        assert!(gen2.regimes.contains("zero_g_space"));

        let gen1 = report.maps.get("Genesis").expect("Genesis");
        assert!(gen1.detected_grids.contains("Lunar"));
        assert!(gen1.detected_grids.contains("Ocean"));
        assert!(gen1.regimes.contains("zero_g_space"));
        assert!(gen1.regimes.contains("deep_ocean"));
        assert!(gen1.regimes.contains("extreme_heat_volcanic"));

        let ab = report.maps.get("Aberration").expect("Aberration");
        assert!(ab.detected_grids.contains("Underworld"));
        assert!(ab.detected_grids.contains("Cave"));
        assert!(ab.regimes.contains("underground_rad_cave"));
        assert!(ab.regimes.contains("dense_foliage_base"));

        let aq = report.maps.get("Aquatica").expect("Aquatica");
        assert_eq!(aq.source_dir, "Maps/Abyss");
        assert!(aq.regimes.contains("deep_ocean"));

        let se = report.maps.get("ScorchedEarth").expect("ScorchedEarth");
        assert!(!se.installed);
        assert_eq!(se.submaps.len(), 0);

        // Covering set covers all 8 regimes without any uninstalled map leaking in.
        assert_eq!(report.regime_covering_set.len(), 8);
        for rc in &report.regime_covering_set {
            assert!(!rc.installed_maps.contains(&"ScorchedEarth".to_string()));
        }

        let json = format_world_atlas_json(&report);
        assert!(json.contains("\"schema\": 1"));
        assert!(json.contains("\"regime_covering_set\""));
        assert!(json.contains("\"world_settings_overrides\""));
        assert!(json.contains("\"zero_g_space\""));
    }

    #[test]
    fn regime_detection_works_on_arbitrary_unseen_map_name() {
        let maps_dir_umaps = vec![
            "FutureCustomMap/Custom_A1_Near.umap".to_string(),
            "FutureCustomMap/Custom_Space_Station.umap".to_string(),
            "FutureCustomMap/Custom_Deep_Ocean.umap".to_string(),
        ];
        let report = build_world_atlas_from_inventory(
            "/mock",
            &maps_dir_umaps,
            &[],
            0,
            &[],
            1.0,
        );
        let m = report.maps.get("FutureCustomMap").expect("custom map");
        assert!(m.detected_grids.contains("XYGrid"));
        assert!(m.detected_grids.contains("Space"));
        assert!(m.detected_grids.contains("Ocean"));
        assert!(m.regimes.contains("zero_g_space"));
        assert!(m.regimes.contains("deep_ocean"));
    }
}
