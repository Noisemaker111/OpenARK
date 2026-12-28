//! Live server dino spawn-zone and resource-hotspot atlas generator writing `<state_dir>/map-atlas.json`.
use ark_contracts::kv::json_quote;
use ark_contracts::map_ground::Ground;
use std::collections::BTreeMap;
use std::time::Duration;

pub const MAP_ATLAS_REQ: &str = "map-atlas.req";
pub const MAP_ATLAS_JSON: &str = "map-atlas.json";
pub const ATLAS_VERSION: u32 = 3;
/// Wait after `liblivemods.so` loads before running the first lazy atlas scan so hot-reloads
/// and RCON checks never hit a world-walk stall.
pub const STARTUP_DEFER: Duration = Duration::from_secs(15);

pub const RESOURCE_CELL_CM: f32 = 4_000.0;
pub const ZONE_CELL_CM: f32 = 8_000.0;
pub const MAX_HOTSPOTS_PER_RESOURCE: usize = 2048;
pub const MAX_ZONES_PER_SPECIES: usize = 256;

/// Whether `raw` is a whole atlas of this version. The ground is traced after the rest is written, so
/// an atlas without it was cut short and is made again.
pub fn is_current_atlas_json(raw: &str) -> bool {
    let version = raw.split("\"version\":").nth(1).map(|v| v.trim_start().split(|c: char| !c.is_ascii_digit()).next().unwrap_or(""));
    version == Some(ATLAS_VERSION.to_string().as_str()) && raw.contains("\"ground\":")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtlasAction {
    Wait,
    Skip,
    Run,
}

/// Deferral policy matching `census`: explicit requests run immediately; lazy startup waits
/// `STARTUP_DEFER` and skips if `map-atlas.json` is already present on disk.
pub fn plan_startup(req_pending: bool, since_load: Duration, atlas_on_disk: impl FnOnce() -> bool) -> AtlasAction {
    if req_pending {
        AtlasAction::Run
    } else if since_load < STARTUP_DEFER {
        AtlasAction::Wait
    } else if atlas_on_disk() {
        AtlasAction::Skip
    } else {
        AtlasAction::Run
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceKind {
    RichMetal,
    Metal,
    Crystal,
    Obsidian,
    Oil,
    SilicaPearls,
    BlackPearls,
    OrganicPolymer,
    BeaverDam,
    Element,
    BlueGem,
    GreenGem,
    RedGem,
    Sulfur,
    Salt,
    Sap,
    WaterVein,
    GasVein,
    ChargeNode,
    Obelisk,
    Artifact,
    ExplorerNote,
    LootCrate,
}

impl ResourceKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::RichMetal => "rich_metal",
            Self::Metal => "metal",
            Self::Crystal => "crystal",
            Self::Obsidian => "obsidian",
            Self::Oil => "oil",
            Self::SilicaPearls => "silica_pearls",
            Self::BlackPearls => "black_pearls",
            Self::OrganicPolymer => "organic_polymer",
            Self::BeaverDam => "beaver_dam",
            Self::Element => "element",
            Self::BlueGem => "blue_gem",
            Self::GreenGem => "green_gem",
            Self::RedGem => "red_gem",
            Self::Sulfur => "sulfur",
            Self::Salt => "salt",
            Self::Sap => "sap",
            Self::WaterVein => "water_vein",
            Self::GasVein => "gas_vein",
            Self::ChargeNode => "charge_node",
            Self::Obelisk => "obelisk",
            Self::Artifact => "artifact",
            Self::ExplorerNote => "explorer_note",
            Self::LootCrate => "loot_crate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RichMetal => "Rich Metal",
            Self::Metal => "Metal",
            Self::Crystal => "Crystal",
            Self::Obsidian => "Obsidian",
            Self::Oil => "Oil",
            Self::SilicaPearls => "Silica Pearls",
            Self::BlackPearls => "Black Pearls",
            Self::OrganicPolymer => "Organic Polymer",
            Self::BeaverDam => "Beaver Dams",
            Self::Element => "Element",
            Self::BlueGem => "Blue Gems",
            Self::GreenGem => "Green Gems",
            Self::RedGem => "Red Gems",
            Self::Sulfur => "Sulfur",
            Self::Salt => "Raw Salt",
            Self::Sap => "Tree Sap",
            Self::WaterVein => "Water Veins",
            Self::GasVein => "Gas Veins",
            Self::ChargeNode => "Charge Nodes",
            Self::Obelisk => "Obelisks",
            Self::Artifact => "Artifacts",
            Self::ExplorerNote => "Explorer Notes",
            Self::LootCrate => "Loot Crates",
        }
    }

    pub fn color_hex(self) -> &'static str {
        match self {
            Self::RichMetal => "E0B44C",
            Self::Metal => "B89A62",
            Self::Crystal => "74C0FC",
            Self::Obsidian => "8B7EC8",
            Self::Oil => "7B8494",
            Self::SilicaPearls => "E2E8F0",
            Self::BlackPearls => "6B5CA5",
            Self::OrganicPolymer => "F4A261",
            Self::BeaverDam => "C08552",
            Self::Element => "C084FC",
            Self::BlueGem => "4DA6FF",
            Self::GreenGem => "4ADE80",
            Self::RedGem => "F87171",
            Self::Sulfur => "EAB308",
            Self::Salt => "CBD5E1",
            Self::Sap => "D97706",
            Self::WaterVein => "38BDF8",
            Self::GasVein => "A3E635",
            Self::ChargeNode => "22D3EE",
            Self::Obelisk => "5DA9E9",
            Self::Artifact => "FACC15",
            Self::ExplorerNote => "FDE68A",
            Self::LootCrate => "F97316",
        }
    }
}

/// Fallback classifier for `UInstancedStaticMeshComponent` / `UStaticMesh` names when
/// `AttachedComponentClass` is null or yields no harvest entry. Avoids false positives on generic
/// trees, bushes, grass, and plain stone rocks.
pub fn classify_foliage_mesh_name(mesh_name: &str) -> Option<ResourceKind> {
    let m = mesh_name.to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }
    if m.contains("blackpearl") || m.contains("black_pearl") {
        Some(ResourceKind::BlackPearls)
    } else if m.contains("silicapearl")
        || m.contains("silica_pearl")
        || m.contains("pearlclam")
        || m.contains("pearl_clam")
        || m.contains("clam")
    {
        Some(ResourceKind::SilicaPearls)
    } else if m.contains("richmetal")
        || m.contains("metal_rich")
        || m.contains("rich_metal")
        || m.contains("goldmetal")
        || (m.contains("metal") && m.contains("rich"))
    {
        Some(ResourceKind::RichMetal)
    } else if m.contains("metalrock")
        || m.contains("metal_rock")
        || m.contains("metalnode")
        || m.contains("metal_node")
        || m.contains("metal_ore")
        || m.contains("metalore")
    {
        Some(ResourceKind::Metal)
    } else if m.contains("obsidian") {
        Some(ResourceKind::Obsidian)
    } else if m.contains("crystal") {
        Some(ResourceKind::Crystal)
    } else if m.contains("oilrock")
        || m.contains("oil_rock")
        || m.contains("oilnode")
        || m.contains("oil_node")
        || m.contains("oil_deposit")
        || m.contains("oilvein")
    {
        Some(ResourceKind::Oil)
    } else if m.contains("bluegem") || m.contains("blue_gem") || m.contains("biolumgem") || m.contains("gem_biolum") {
        Some(ResourceKind::BlueGem)
    } else if m.contains("greengem") || m.contains("green_gem") || m.contains("fertilegem") || m.contains("gem_fertile") {
        Some(ResourceKind::GreenGem)
    } else if m.contains("redgem") || m.contains("red_gem") || m.contains("elementgem") || m.contains("gem_element") {
        Some(ResourceKind::RedGem)
    } else if m.contains("elementnode")
        || m.contains("element_node")
        || m.contains("elementshard")
        || m.contains("element_shard")
        || m.contains("elementvein")
    {
        Some(ResourceKind::Element)
    } else if m.contains("sulfur") {
        Some(ResourceKind::Sulfur)
    } else if m.contains("rawsalt") || m.contains("saltrock") || m.contains("salt_rock") || m.contains("saltnode") {
        Some(ResourceKind::Salt)
    } else if m.contains("sapnode") || m.contains("sap_node") || m.contains("saptree") || m.contains("resin") {
        Some(ResourceKind::Sap)
    } else {
        None
    }
}

/// Classifies a `UPrimalHarvestingComponent`'s `ResourceItem` class name into a target resource.
/// `hint` is the harvesting component / foliage / static mesh name used to distinguish Rich Metal.
pub fn classify_resource_item(item_class: &str, hint: &str) -> Option<ResourceKind> {
    let item = item_class.to_ascii_lowercase();
    let h = hint.to_ascii_lowercase();
    if item.contains("blackpearl") {
        Some(ResourceKind::BlackPearls)
    } else if item.contains("silicon") || item.contains("silicapearl") {
        Some(ResourceKind::SilicaPearls)
    } else if item.contains("polymer_organic") || item.contains("organicpolymer") {
        Some(ResourceKind::OrganicPolymer)
    } else if item.contains("gem_biolum") || item.contains("bluegem") {
        Some(ResourceKind::BlueGem)
    } else if item.contains("gem_fertile") || item.contains("greengem") {
        Some(ResourceKind::GreenGem)
    } else if item.contains("gem_element") || item.contains("redgem") {
        Some(ResourceKind::RedGem)
    } else if item.contains("element") {
        Some(ResourceKind::Element)
    } else if item.contains("obsidian") {
        Some(ResourceKind::Obsidian)
    } else if item.contains("crystal") {
        Some(ResourceKind::Crystal)
    } else if item.contains("metal") && !item.contains("scrap") {
        if h.contains("rich") || h.contains("gold") || h.contains("pure") {
            Some(ResourceKind::RichMetal)
        } else {
            Some(ResourceKind::Metal)
        }
    } else if item.contains("_oil") || item.ends_with("oil_c") {
        Some(ResourceKind::Oil)
    } else if item.contains("sulfur") {
        Some(ResourceKind::Sulfur)
    } else if item.contains("rawsalt") {
        Some(ResourceKind::Salt)
    } else if item.contains("_sap") || item.ends_with("sap_c") {
        Some(ResourceKind::Sap)
    } else {
        None
    }
}

/// Classifies standalone world actors (Beaver Dams, Oil/Water/Gas Veins, Charge Nodes,
/// Explorer Notes, Cave/Ocean Loot Crates, Kairuku/Hesperornis/Mantis/Karkinos, Obelisks, Artifacts, etc.).
pub fn classify_world_actor(class_name: &str) -> Option<ResourceKind> {
    let c = class_name.to_ascii_lowercase();
    if c.contains("beaverdam") {
        return Some(ResourceKind::BeaverDam);
    }
    if c.contains("tributeterminal") || c.contains("obelisk") {
        return Some(ResourceKind::Obelisk);
    }
    if c.contains("artifactcrate") {
        return Some(ResourceKind::Artifact);
    }
    if c.contains("explorerchest") || c.contains("explorernote") || c.contains("hlna_note") {
        return Some(ResourceKind::ExplorerNote);
    }
    if c.contains("supplycrate_cave")
        || c.contains("supplycrate_ocean")
        || c.contains("supplycrate_swamp")
        || c.contains("supplycrate_ice")
        || c.contains("supplycrate_underwater")
        || c.contains("lootcrate")
    {
        return Some(ResourceKind::LootCrate);
    }
    if c.contains("kairuku_character")
        || c.contains("hesperornis_character")
        || c.contains("mantis_character")
        || c.contains("karkinos_character")
    {
        return Some(ResourceKind::OrganicPolymer);
    }
    if c.contains("character_bp") || c.contains("dino") {
        return None;
    }
    if c.contains("watervein") {
        Some(ResourceKind::WaterVein)
    } else if c.contains("gasvein") {
        Some(ResourceKind::GasVein)
    } else if c.contains("chargenode") {
        Some(ResourceKind::ChargeNode)
    } else if c.contains("oilvein") || c.contains("oilrock") {
        Some(ResourceKind::Oil)
    } else if c.contains("blackpearl") {
        Some(ResourceKind::BlackPearls)
    } else if c.contains("silicapearl") || c.contains("clam") {
        Some(ResourceKind::SilicaPearls)
    } else if c.contains("elementvein") {
        Some(ResourceKind::Element)
    } else if c.contains("bluegem") {
        Some(ResourceKind::BlueGem)
    } else if c.contains("greengem") {
        Some(ResourceKind::GreenGem)
    } else if c.contains("redgem") {
        Some(ResourceKind::RedGem)
    } else if c.contains("richmetal") {
        Some(ResourceKind::RichMetal)
    } else if c.contains("metalrock") || c.contains("metalnode") {
        Some(ResourceKind::Metal)
    } else if c.contains("crystalnode") || c.contains("crystalrock") {
        Some(ResourceKind::Crystal)
    } else if c.contains("obsidian") {
        Some(ResourceKind::Obsidian)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpsMeta {
    pub lon_origin: f32,
    pub lat_origin: f32,
    pub lon_scale: f32,
    pub lat_scale: f32,
}

impl Default for GpsMeta {
    fn default() -> Self {
        Self { lon_origin: -400_000.0, lat_origin: -400_000.0, lon_scale: 800.0, lat_scale: 800.0 }
    }
}

impl GpsMeta {
    #[inline]
    pub fn world_to_lat_lon(&self, x: f32, y: f32) -> (f32, f32) {
        let lon_div = (self.lon_scale * 10.0).max(1.0);
        let lat_div = (self.lat_scale * 10.0).max(1.0);
        let lon = (x - self.lon_origin) / lon_div;
        let lat = (y - self.lat_origin) / lat_div;
        (lat, lon)
    }
}

pub fn weight_to_rarity(weight: f32) -> &'static str {
    if weight >= 0.20 {
        "common"
    } else if weight >= 0.08 {
        "uncommon"
    } else if weight >= 0.025 {
        "rare"
    } else {
        "very_rare"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hotspot {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub count: u32,
    pub radius: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpawnZone {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub radius: f32,
    pub weight: f32,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DinoAtlasEntry {
    pub species: String,
    pub class_name: String,
    pub wild_count: u32,
    pub max_level: i32,
    pub zones: Vec<SpawnZone>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceAtlasEntry {
    pub kind: ResourceKind,
    pub total_nodes: u32,
    pub hotspots: Vec<Hotspot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AtlasData {
    pub generated_at: u64,
    pub scan_ms: f64,
    pub gps: GpsMeta,
    pub dinos: Vec<DinoAtlasEntry>,
    pub resources: Vec<ResourceAtlasEntry>,
    /// Every explorer note chest: its `ExplorerNoteIndex` and where it stands.
    pub notes: Vec<(i32, [f32; 3])>,
    /// Where the ground is, once it has been traced.
    pub ground: Option<Ground>,
}

/// Aggregates raw 3D node positions into compact spatial clusters on an O(N) grid. Height is part of
/// the grid, so a cave and the hill above it stay two places.
pub fn cluster_points(points: &[[f32; 3]], cell_cm: f32, max_clusters: usize) -> Vec<Hotspot> {
    if points.is_empty() || !(cell_cm.is_finite() && cell_cm > 0.0) || max_clusters == 0 {
        return Vec::new();
    }
    struct Acc {
        sx: f64,
        sy: f64,
        sz: f64,
        min_x: f32,
        max_x: f32,
        min_y: f32,
        max_y: f32,
        count: u32,
    }
    let mut cells: BTreeMap<(i32, i32, i32), Acc> = BTreeMap::new();
    for &[x, y, z] in points {
        if !(x.is_finite() && y.is_finite() && z.is_finite()) || x.abs() > 1e7 || y.abs() > 1e7 {
            continue;
        }
        let gx = (x / cell_cm).floor() as i32;
        let gy = (y / cell_cm).floor() as i32;
        let gz = (z / cell_cm).floor() as i32;
        cells
            .entry((gx, gy, gz))
            .and_modify(|a| {
                a.sx += x as f64;
                a.sy += y as f64;
                a.sz += z as f64;
                a.min_x = a.min_x.min(x);
                a.max_x = a.max_x.max(x);
                a.min_y = a.min_y.min(y);
                a.max_y = a.max_y.max(y);
                a.count += 1;
            })
            .or_insert(Acc {
                sx: x as f64,
                sy: y as f64,
                sz: z as f64,
                min_x: x,
                max_x: x,
                min_y: y,
                max_y: y,
                count: 1,
            });
    }
    let mut out: Vec<Hotspot> = cells
        .into_values()
        .map(|a| {
            let n = a.count as f64;
            let dx = a.max_x - a.min_x;
            let dy = a.max_y - a.min_y;
            let spread = 0.5 * (dx * dx + dy * dy).sqrt();
            Hotspot {
                x: (a.sx / n) as f32,
                y: (a.sy / n) as f32,
                z: (a.sz / n) as f32,
                count: a.count,
                radius: spread.clamp(500.0, cell_cm),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.y.total_cmp(&b.y))
    });
    out.truncate(max_clusters);
    out
}

/// Aggregates raw per-volume spawn records `(center, radius, relative_weight)` for one species
/// into compact spatial zones.
pub fn cluster_spawn_zones(zones: &[([f32; 3], f32, f32)], cell_cm: f32, max_zones: usize) -> Vec<SpawnZone> {
    if zones.is_empty() || !(cell_cm.is_finite() && cell_cm > 0.0) || max_zones == 0 {
        return Vec::new();
    }
    struct Acc {
        sx: f64,
        sy: f64,
        sz: f64,
        max_r: f32,
        min_x: f32,
        max_x: f32,
        min_y: f32,
        max_y: f32,
        weight_sum: f64,
        count: u32,
    }
    let mut cells: BTreeMap<(i32, i32), Acc> = BTreeMap::new();
    for &([x, y, z], radius, weight) in zones {
        if !(x.is_finite() && y.is_finite() && z.is_finite() && radius.is_finite() && weight.is_finite())
            || weight <= 0.0
        {
            continue;
        }
        let gx = (x / cell_cm).floor() as i32;
        let gy = (y / cell_cm).floor() as i32;
        let r = radius.clamp(1_000.0, 200_000.0);
        cells
            .entry((gx, gy))
            .and_modify(|a| {
                a.sx += x as f64;
                a.sy += y as f64;
                a.sz += z as f64;
                a.max_r = a.max_r.max(r);
                a.min_x = a.min_x.min(x);
                a.max_x = a.max_x.max(x);
                a.min_y = a.min_y.min(y);
                a.max_y = a.max_y.max(y);
                a.weight_sum += weight as f64;
                a.count += 1;
            })
            .or_insert(Acc {
                sx: x as f64,
                sy: y as f64,
                sz: z as f64,
                max_r: r,
                min_x: x,
                max_x: x,
                min_y: y,
                max_y: y,
                weight_sum: weight as f64,
                count: 1,
            });
    }
    let mut out: Vec<SpawnZone> = cells
        .into_values()
        .map(|a| {
            let n = a.count as f64;
            let dx = a.max_x - a.min_x;
            let dy = a.max_y - a.min_y;
            let span = 0.5 * (dx * dx + dy * dy).sqrt();
            SpawnZone {
                x: (a.sx / n) as f32,
                y: (a.sy / n) as f32,
                z: (a.sz / n) as f32,
                radius: a.max_r.max(span),
                weight: (a.weight_sum / n) as f32,
                count: a.count,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.weight
            .total_cmp(&a.weight)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.x.total_cmp(&b.x))
    });
    out.truncate(max_zones);
    out
}

/// Merges live wild creature positions into a species's spawn zones:
/// - If `zones` is empty (Alphas, Carcha, Giga, Titanosaur, modded dinos), clusters all `wild_pts`
///   into `SpawnZone`s (`radius = 6_000.0`, `weight = 0.05`).
/// - If `zones` is non-empty, adds clustered zones only for wild points not already covered by an
///   existing `ANPCZoneManager` zone.
pub fn merge_wild_fallback_zones(
    mut zones: Vec<SpawnZone>,
    wild_pts: &[[f32; 3]],
    cell_cm: f32,
    max_zones: usize,
) -> Vec<SpawnZone> {
    if wild_pts.is_empty() || zones.len() >= max_zones {
        return zones;
    }
    let uncovered: Vec<([f32; 3], f32, f32)> = wild_pts
        .iter()
        .copied()
        .filter(|p| {
            p.iter().all(|v| v.is_finite() && v.abs() < 1e7)
                && !zones.iter().any(|z| {
                    let dx = p[0] - z.x;
                    let dy = p[1] - z.y;
                    let r = z.radius + cell_cm * 0.5;
                    dx * dx + dy * dy <= r * r
                })
        })
        .map(|p| (p, 6_000.0, 0.05))
        .collect();
    if uncovered.is_empty() {
        return zones;
    }
    let extra = cluster_spawn_zones(&uncovered, cell_cm, max_zones.saturating_sub(zones.len()));
    zones.extend(extra);
    zones.truncate(max_zones);
    zones
}

impl AtlasData {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(64 * 1024);
        let lon_div = (self.gps.lon_scale * 10.0).max(1.0);
        let lat_div = (self.gps.lat_scale * 10.0).max(1.0);
        out.push_str("{\n");
        out.push_str(&format!("  \"version\": {ATLAS_VERSION},\n"));
        out.push_str(&format!("  \"generated_at\": {},\n", self.generated_at));
        out.push_str(&format!("  \"scan_ms\": {:.2},\n", self.scan_ms));
        out.push_str(&format!(
            "  \"gps\": {{\"lon_origin\":{:.1},\"lat_origin\":{:.1},\"lon_scale\":{:.2},\"lat_scale\":{:.2}}},\n",
            self.gps.lon_origin, self.gps.lat_origin, self.gps.lon_scale, self.gps.lat_scale
        ));
        out.push_str("  \"dinos\": [\n");
        for (i, d) in self.dinos.iter().enumerate() {
            let comma = if i + 1 < self.dinos.len() { "," } else { "" };
            let zones: String = d
                .zones
                .iter()
                .map(|z| {
                    let (lat_c, lon_c) = self.gps.world_to_lat_lon(z.x, z.y);
                    let d_lat = (z.radius / lat_div).max(0.4);
                    let d_lon = (z.radius / lon_div).max(0.4);
                    let lat_min = (lat_c - d_lat).clamp(0.0, 100.0);
                    let lat_max = (lat_c + d_lat).clamp(0.0, 100.0);
                    let lon_min = (lon_c - d_lon).clamp(0.0, 100.0);
                    let lon_max = (lon_c + d_lon).clamp(0.0, 100.0);
                    let rarity = weight_to_rarity(z.weight);
                    format!(
                        "{{\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"radius\":{:.0},\"weight\":{:.4},\"count\":{},\"lat_min\":{:.2},\"lon_min\":{:.2},\"lat_max\":{:.2},\"lon_max\":{:.2},\"rarity\":\"{}\"}}",
                        z.x, z.y, z.z, z.radius, z.weight, z.count, lat_min, lon_min, lat_max, lon_max, rarity
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let q_species = json_quote(&d.species);
            out.push_str(&format!(
                "    {{\"species\":{q_species},\"name\":{q_species},\"class_name\":{},\"wild_count\":{},\"max_level\":{},\"zones\":[{zones}]}}{comma}\n",
                json_quote(&d.class_name),
                d.wild_count,
                d.max_level,
            ));
        }
        out.push_str("  ],\n  \"resources\": [\n");
        for (i, r) in self.resources.iter().enumerate() {
            let comma = if i + 1 < self.resources.len() { "," } else { "" };
            let spots: String = r
                .hotspots
                .iter()
                .map(|h| {
                    let (lat, lon) = self.gps.world_to_lat_lon(h.x, h.y);
                    format!(
                        "{{\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"lat\":{:.2},\"lon\":{:.2},\"count\":{},\"radius\":{:.0}}}",
                        h.x,
                        h.y,
                        h.z,
                        lat.clamp(0.0, 100.0),
                        lon.clamp(0.0, 100.0),
                        h.count,
                        h.radius
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let q_label = json_quote(r.kind.label());
            out.push_str(&format!(
                "    {{\"id\":\"{}\",\"label\":{q_label},\"name\":{q_label},\"color\":\"#{}\",\"total_nodes\":{},\"hotspots\":[{spots}]}}{comma}\n",
                r.kind.id(),
                r.kind.color_hex(),
                r.total_nodes,
            ));
        }
        let notes: Vec<String> = self.notes.iter().map(|(i, p)| format!("[{i},{:.0},{:.0},{:.0}]", p[0], p[1], p[2])).collect();
        out.push_str(&format!("  ],\n  \"notes\": [{}]", notes.join(",")));
        if let Some(ground) = &self.ground {
            out.push_str(&format!(",\n  \"ground\": {}", ground.to_json()));
        }
        out.push_str("\n}\n");
        out
    }
}

#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::map_social::hit_on;
    use ark_contracts::map_ground::GRID;
    use ark_contracts::kv::{atomic_write_logged, now_unix_s};
    use ark_server_abi::offsets::{
        ACTOR_OWNED_COMPONENTS, CLASS_CDO, LEVEL_ACTORS, OBJ_CLASS, SCENE_COMP_CUSTOM_LOC_BYTE,
        SCENE_COMP_BOUNDS_EXTENT, SCENE_COMP_BOUNDS_ORIGIN, SCENE_COMP_LOC, WILD_TEAM_MAX,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{fstring_non_empty, is_valid_uobj, read_tarray};
    use ark_server_abi::watch::Changed;
    use game_toolkit::ptr::GamePtr;
    use ark_server_abi::world::{actor_location_arr, for_each_actor_while, game_world, persistent_world_settings, world_levels};
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use std::time::Instant;

    /// Verified Linux `USceneComponent::Bounds` (`FBoxSphereBounds`: Origin +0x00, BoxExtent +0x0c, SphereRadius +0x18).
    /// Confirmed via Linux `USceneComponent::UpdateBounds` (0x27dc230: `lea r14, [rbx+0x104]`).
    const SCENE_COMP_BOUNDS_OFF: usize = 0x104;
    /// Translation vector inside row-major 4x4 `FMatrix` (`FInstancedStaticMeshInstanceData::Transform`).
    const FMATRIX_TRANS_OFF: usize = 0x30;
    const DEFAULT_HISM_ELEM_SIZE: usize = 80;

    /// How long the ground is traced for in one tick: a map takes a minute or two, and nobody waits.
    const GROUND_BUDGET: Duration = Duration::from_micros(800);
    /// Above the highest and below the lowest ground of ARK's maps.
    const SKY_CM: f32 = 200_000.0;
    const DEPTHS_CM: f32 = -120_000.0;
    /// Player buildings and creatures standing on one point that a trace looks past.
    const LOOKED_PAST: usize = 24;

    struct AtlasState {
        loaded_at: Instant,
        initial_done: bool,
        req_seen_during_defer: bool,
        /// The atlas as last scanned, waiting for its ground.
        atlas: Option<AtlasData>,
        ground: Ground,
    }

    impl AtlasState {
        fn new() -> Self {
            Self { loaded_at: Instant::now(), initial_done: false, req_seen_during_defer: false, atlas: None, ground: Ground::default() }
        }
    }

    thread_local! {
        static STATE: RefCell<Option<AtlasState>> = const { RefCell::new(None) };
    }

    pub fn tick(dir: &Path, ch: &Changed) {
        STATE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let st = guard.get_or_insert_with(AtlasState::new);
            let world = game_world();
            if world < 0x10000 {
                return;
            }
            let now = Instant::now();
            if !st.initial_done {
                if ch.has(MAP_ATLAS_REQ) && dir.join(MAP_ATLAS_REQ).exists() {
                    st.req_seen_during_defer = true;
                }
                match plan_startup(st.req_seen_during_defer, now.duration_since(st.loaded_at), || {
                    std::fs::read_to_string(dir.join(MAP_ATLAS_JSON))
                        .ok()
                        .is_some_and(|raw| is_current_atlas_json(&raw))
                }) {
                    AtlasAction::Wait => return,
                    AtlasAction::Skip => {
                        st.initial_done = true;
                        return;
                    }
                    AtlasAction::Run => {
                        let _ = std::fs::remove_file(dir.join(MAP_ATLAS_REQ));
                        st.initial_done = true;
                        st.req_seen_during_defer = false;
                        st.scan(world, dir);
                        return;
                    }
                }
            }
            let req = dir.join(MAP_ATLAS_REQ);
            if ch.has(MAP_ATLAS_REQ) && std::fs::remove_file(&req).is_ok() {
                st.scan(world, dir);
            } else if st.atlas.is_some() {
                st.trace_ground(world, dir);
            }
        });
    }

    impl AtlasState {
        /// Scans the world and writes what it found; the ground follows over the next ticks.
        fn scan(&mut self, world: usize, dir: &Path) {
            let Some(atlas) = scan_atlas(world) else { return };
            write_atlas(&atlas, dir);
            self.ground = ground_grid(&atlas.gps, world);
            self.atlas = Some(atlas);
        }

        fn trace_ground(&mut self, world: usize, dir: &Path) {
            let t0 = Instant::now();
            while self.ground.heights.len() < GRID * GRID && t0.elapsed() < GROUND_BUDGET {
                let i = self.ground.heights.len();
                let x = self.ground.origin[0] + (i % GRID) as f32 * self.ground.step[0];
                let y = self.ground.origin[1] + (i / GRID) as f32 * self.ground.step[1];
                self.ground.heights.push(natural_ground(world, x, y));
            }
            if self.ground.heights.len() == GRID * GRID
                && let Some(mut atlas) = self.atlas.take()
            {
                atlas.ground = Some(std::mem::take(&mut self.ground));
                write_atlas(&atlas, dir);
            }
        }
    }

    /// The grid over GPS 0..100, a point in the middle of each square, and ARK's indoor zones.
    fn ground_grid(gps: &GpsMeta, world: usize) -> Ground {
        let step = [gps.lon_scale * 1000.0 / GRID as f32, gps.lat_scale * 1000.0 / GRID as f32];
        let mut ground = Ground {
            origin: [gps.lon_origin + step[0] * 0.5, gps.lat_origin + step[1] * 0.5],
            step,
            cols: GRID,
            heights: Vec::with_capacity(GRID * GRID),
            ..Ground::default()
        };
        for_each_actor_while(world, |actor| {
            if reflect::is_a(actor, "BiomeZoneVolume")
                && reflect::get_bool(actor, "bIsOutside") == Some(false)
                && let Some(brush) = reflect::get::<usize>(actor, "BrushComponent").and_then(GamePtr::<u8>::new)
                && let Some(at) = brush.read_at::<[f32; 3]>(SCENE_COMP_BOUNDS_ORIGIN)
                && let Some(half) = brush.read_at::<[f32; 3]>(SCENE_COMP_BOUNDS_EXTENT)
            {
                if at.iter().chain(&half).all(|v| v.is_finite() && v.abs() < 1e7) {
                    ground.caves.push([at[0] - half[0], at[1] - half[1], at[2] - half[2], at[0] + half[0], at[1] + half[1], at[2] + half[2]]);
                }
            }
            true
        });
        ground
    }

    /// The top of the map's own ground at a point, past anything players built or rode there.
    fn natural_ground(world: usize, x: f32, y: f32) -> f32 {
        let mut top = SKY_CM;
        for _ in 0..LOOKED_PAST {
            let Some((at, actor)) = hit_on(world, [x, y, top], [x, y, DEPTHS_CM], 0) else { return f32::NAN };
            if actor == 0 || !(reflect::is_a(actor, "PrimalStructure") || reflect::is_a(actor, "Pawn")) {
                return at[2];
            }
            top = at[2] - 5.0;
        }
        f32::NAN
    }

    fn read_gps_meta(world: usize) -> GpsMeta {
        let mut gps = GpsMeta::default();
        let (ws, _) = unsafe { persistent_world_settings(world) };
        if ws < 0x10000 {
            return gps;
        }
        if reflect::get_bool(ws, "bOverrideLongitudeAndLatitude") == Some(true) {
            if let Some(v) = reflect::get::<f32>(ws, "LongitudeOrigin").filter(|v| v.is_finite()) {
                gps.lon_origin = v;
            }
            if let Some(v) = reflect::get::<f32>(ws, "LatitudeOrigin").filter(|v| v.is_finite()) {
                gps.lat_origin = v;
            }
            if let Some(v) = reflect::get::<f32>(ws, "LongitudeScale").filter(|v| v.is_finite() && *v > 0.0) {
                gps.lon_scale = v;
            }
            if let Some(v) = reflect::get::<f32>(ws, "LatitudeScale").filter(|v| v.is_finite() && *v > 0.0) {
                gps.lat_scale = v;
            }
        }
        gps
    }

    fn species_label_for_class(cls: usize) -> (String, String) {
        let class_name = reflect::obj_name(cls);
        let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
        if cdo >= 0x10000 {
            if let Some(desc) = reflect::get_fstring(cdo, "DescriptiveName")
                && !desc.trim().is_empty()
            {
                return (desc.trim().to_string(), class_name);
            }
            if let Some(tag) = reflect::get_fname(cdo, "DinoNameTag")
                && !tag.is_empty()
                && tag != "None"
            {
                return (tag, class_name);
            }
        }
        (class_name.clone(), class_name)
    }

    fn volume_center_radius(vol: usize) -> Option<([f32; 3], f32)> {
        let comp = reflect::get::<usize>(vol, "BrushComponent")
            .filter(|&c| c >= 0x10000)
            .or_else(|| reflect::get::<usize>(vol, "RootComponent").filter(|&c| c >= 0x10000));
        if let Some(c) = comp {
            let origin = unsafe { *((c + SCENE_COMP_BOUNDS_OFF) as *const [f32; 3]) };
            let extent = unsafe { *((c + SCENE_COMP_BOUNDS_OFF + 0x0c) as *const [f32; 3]) };
            let sphere_r = unsafe { *((c + SCENE_COMP_BOUNDS_OFF + 0x18) as *const f32) };
            let xy_r = (extent[0] * extent[0] + extent[1] * extent[1]).sqrt();
            let radius = if xy_r.is_finite() && xy_r > 100.0 {
                xy_r
            } else if sphere_r.is_finite() && sphere_r > 100.0 {
                sphere_r
            } else {
                0.0
            };
            if origin.iter().all(|v| v.is_finite() && v.abs() < 1e7) && radius > 100.0 {
                return Some((origin, radius));
            }
        }
        actor_location_arr(vol).map(|loc| (loc, 5_000.0))
    }

    fn scan_zone_manager(
        zone: usize,
        species_zones: &mut HashMap<usize, Vec<([f32; 3], f32, f32)>>,
    ) {
        if reflect::get_bool(zone, "bEnabled") == Some(false) {
            return;
        }
        let Some(container_cls) = reflect::get::<usize>(zone, "NPCSpawnEntriesContainerObject").filter(|&c| c >= 0x10000)
        else {
            return;
        };
        let cdo = unsafe { *((container_cls + CLASS_CDO) as *const usize) };
        if cdo < 0x10000 {
            return;
        }
        let Some((arr_off, elem_size, entry_struct)) = reflect::struct_array_info(cdo, "NPCSpawnEntries") else {
            return;
        };
        let npcs_off = reflect::struct_field_offset(entry_struct, "NPCsToSpawn").unwrap_or(0x10);
        let pct_off = reflect::struct_field_offset(entry_struct, "NPCsToSpawnPercentageChance").unwrap_or(0x50);
        let weight_off = reflect::struct_field_offset(entry_struct, "EntryWeight").unwrap_or(0xd0);

        let (edata_raw, enum_len) = unsafe { read_tarray(cdo + arr_off) };
        if edata_raw.is_null() || enum_len == 0 {
            return;
        }

        // Collect all valid volume centers/radii for this zone manager.
        let mut vols: Vec<([f32; 3], f32)> = Vec::new();
        if let Some(vol_off) = reflect::offset(zone, "LinkedZoneVolumes") {
            let (vdata_raw, vnum) = unsafe { read_tarray(zone + vol_off) };
            if !vdata_raw.is_null() {
                let vdata = vdata_raw as *const usize;
                for vi in 0..vnum {
                    let vol = unsafe { *vdata.add(vi) };
                    if vol >= 0x10000
                        && let Some(cr) = volume_center_radius(vol)
                    {
                        vols.push(cr);
                    }
                }
            }
        }
        if vols.is_empty()
            && let Some(loc) = actor_location_arr(zone)
        {
            vols.push((loc, 8_000.0));
        }
        if vols.is_empty() {
            return;
        }

        let mut total_weight = 0.0f32;
        for ei in 0..enum_len {
            let entry = edata_raw as usize + ei * elem_size;
            let w = unsafe { *((entry + weight_off) as *const f32) };
            if w.is_finite() && w > 0.0 {
                total_weight += w;
            }
        }
        if !(total_weight > 0.0) {
            return;
        }

        for ei in 0..enum_len {
            let entry = edata_raw as usize + ei * elem_size;
            let w = unsafe { *((entry + weight_off) as *const f32) };
            if !(w.is_finite() && w > 0.0) {
                continue;
            }
            let entry_rel = w / total_weight;
            let (cdata_raw, cnum) = unsafe { read_tarray(entry + npcs_off) };
            if cdata_raw.is_null() || cnum == 0 {
                continue;
            }
            let (pdata_raw, pnum) = unsafe { read_tarray(entry + pct_off) };
            let cdata = cdata_raw as *const usize;
            let pdata = pdata_raw as *const f32;
            for ci in 0..cnum {
                let dino_cls = unsafe { *cdata.add(ci) };
                if dino_cls < 0x10000 {
                    continue;
                }
                let pct = if !pdata.is_null() && ci < pnum {
                    let p = unsafe { *pdata.add(ci) };
                    if p.is_finite() && p > 0.0 { p.min(1.0) } else { 1.0 }
                } else {
                    1.0
                };
                let rel = entry_rel * pct;
                let list = species_zones.entry(dino_cls).or_default();
                for &(center, radius) in &vols {
                    list.push((center, radius, rel));
                }
            }
        }
    }

    fn classify_harvesting_component_class(comp_cls: usize, hint: &str) -> Option<ResourceKind> {
        if comp_cls < 0x10000 {
            return None;
        }
        let cdo = unsafe { *((comp_cls + CLASS_CDO) as *const usize) };
        if cdo < 0x10000 || !reflect::is_a(cdo, "PrimalHarvestingComponent") {
            return None;
        }
        let full_hint = format!("{} {}", hint, reflect::obj_name(comp_cls));
        for field in ["HarvestResourceEntries", "BaseHarvestResourceEntries"] {
            let Some((arr_off, elem_size, entry_struct)) = reflect::struct_array_info(cdo, field) else {
                continue;
            };
            let item_off = reflect::struct_field_offset(entry_struct, "ResourceItem").unwrap_or(0x18);
            let (edata_raw, enum_len) = unsafe { read_tarray(cdo + arr_off) };
            if edata_raw.is_null() {
                continue;
            }
            // Pick the highest-priority matched resource (RichMetal/BlackPearls/etc. checked first).
            let mut best: Option<ResourceKind> = None;
            for ei in 0..enum_len {
                let entry = edata_raw as usize + ei * elem_size;
                let item_cls = unsafe { *((entry + item_off) as *const usize) };
                if item_cls < 0x10000 {
                    continue;
                }
                let item_name = reflect::obj_name(item_cls);
                if let Some(kind) = classify_resource_item(&item_name, &full_hint) {
                    best = Some(match best {
                        Some(cur) if cur <= kind => cur,
                        _ => kind,
                    });
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }

    fn component_world_origin(comp: usize, actor: usize) -> [f32; 3] {
        if (unsafe { *((comp + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) } & 1) == 0 {
            let loc = unsafe { *((comp + SCENE_COMP_LOC) as *const [f32; 3]) };
            if loc.iter().all(|v| v.is_finite() && v.abs() < 1e7)
                && (loc[0] != 0.0 || loc[1] != 0.0 || loc[2] != 0.0)
            {
                return loc;
            }
        }
        if let Some(rel) = reflect::get::<[f32; 3]>(comp, "RelativeLocation")
            && rel.iter().all(|v| v.is_finite() && v.abs() < 1e7)
            && (rel[0] != 0.0 || rel[1] != 0.0 || rel[2] != 0.0)
        {
            return rel;
        }
        actor_location_arr(actor)
            .filter(|loc| loc.iter().all(|v| v.is_finite() && v.abs() < 1e7))
            .unwrap_or([0.0, 0.0, 0.0])
    }

    fn scan_foliage_actor(
        actor: usize,
        harvest_cache: &mut HashMap<(usize, usize), Option<ResourceKind>>,
        res_points: &mut BTreeMap<ResourceKind, Vec<[f32; 3]>>,
    ) {
        // Collect UInstancedStaticMeshComponent* candidates from BOTH Linux AActor::OwnedComponents
        // (+0x430) AND reflected InstancedStaticMeshComponent (if present), deduped by pointer.
        let mut comps: Vec<usize> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut push_from_tarray = |arr_addr: usize| {
            let (cdata_raw, cnum) = unsafe { read_tarray(arr_addr) };
            if cdata_raw.is_null() || cnum == 0 || cnum > 65_536 {
                return;
            }
            let cdata = cdata_raw as *const usize;
            for ci in 0..cnum {
                let comp = unsafe { *cdata.add(ci) };
                if comp >= 0x10000
                    && seen.insert(comp)
                    && unsafe { is_valid_uobj(comp) }
                    && reflect::is_a(comp, "InstancedStaticMeshComponent")
                {
                    comps.push(comp);
                }
            }
        };
        push_from_tarray(actor + ACTOR_OWNED_COMPONENTS);
        if let Some(comp_arr_off) = reflect::offset(actor, "InstancedStaticMeshComponent") {
            push_from_tarray(actor + comp_arr_off);
        }

        for comp in comps {
            let comp_name = reflect::obj_name(comp);
            let sm_ptr = reflect::get::<usize>(comp, "StaticMesh").filter(|&p| unsafe { is_valid_uobj(p) });
            let mesh_name = sm_ptr.map(reflect::obj_name).unwrap_or_default();
            let hint = if mesh_name.is_empty() {
                comp_name.clone()
            } else {
                format!("{comp_name} {mesh_name}")
            };

            let mut kind: Option<ResourceKind> = None;
            if let Some(attached_cls) = reflect::get::<usize>(comp, "AttachedComponentClass").filter(|&c| c >= 0x10000) {
                let cache_key = (attached_cls, sm_ptr.unwrap_or(0));
                kind = *harvest_cache
                    .entry(cache_key)
                    .or_insert_with(|| classify_harvesting_component_class(attached_cls, &hint));
            }
            if kind.is_none() {
                kind = classify_foliage_mesh_name(&mesh_name)
                    .or_else(|| classify_foliage_mesh_name(&comp_name));
            }
            let Some(kind) = kind else { continue };

            let (arr_off, elem_size) = match reflect::struct_array_info(comp, "PerInstanceSMData") {
                Some((off, sz, _)) => (off, sz),
                None => match reflect::offset(comp, "PerInstanceSMData") {
                    Some(off) => (off, DEFAULT_HISM_ELEM_SIZE),
                    None => continue,
                },
            };
            let (idata_raw, inum) = unsafe { read_tarray(comp + arr_off) };
            if idata_raw.is_null() || inum == 0 || inum > 500_000 {
                continue;
            }
            let [ox, oy, oz] = component_world_origin(comp, actor);
            let pts = res_points.entry(kind).or_default();
            for ii in 0..inum {
                let elem = idata_raw as usize + ii * elem_size;
                let loc = unsafe { *((elem + FMATRIX_TRANS_OFF) as *const [f32; 3]) };
                if loc.iter().all(|v| v.is_finite() && v.abs() < 1e7) {
                    let wx = loc[0] + ox;
                    let wy = loc[1] + oy;
                    let wz = loc[2] + oz;
                    if wx != 0.0 || wy != 0.0 {
                        pts.push([wx, wy, wz]);
                    }
                }
            }
        }
    }

    fn dino_level(actor: usize) -> i32 {
        let Some(sc) = reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&s| s >= 0x10000) else {
            return 1;
        };
        let base = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
        let extra = reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0) as i32;
        (base + extra).max(1)
    }

    fn scan_atlas(world: usize) -> Option<AtlasData> {
        let t0 = Instant::now();
        let (levels, lnum) = world_levels(world)?;
        let gps = read_gps_meta(world);

        let mut species_zones: HashMap<usize, Vec<([f32; 3], f32, f32)>> = HashMap::with_capacity(160);
        let mut wild_stats: HashMap<usize, (u32, i32)> = HashMap::with_capacity(160);
        let mut wild_points: HashMap<usize, Vec<[f32; 3]>> = HashMap::with_capacity(160);
        let mut harvest_cache: HashMap<(usize, usize), Option<ResourceKind>> = HashMap::with_capacity(512);
        let mut res_points: BTreeMap<ResourceKind, Vec<[f32; 3]>> = BTreeMap::new();
        let mut notes: Vec<(i32, [f32; 3])> = Vec::new();

        for li in 0..lnum {
            let level = unsafe { *levels.add(li) };
            if level < 0x10000 {
                continue;
            }
            let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
            if actors_raw.is_null() {
                continue;
            }
            let actors = actors_raw as *const usize;
            for ai in 0..anum {
                let actor = unsafe { *actors.add(ai) };
                if !unsafe { is_valid_uobj(actor) } {
                    continue;
                }
                if reflect::get_bool(actor, "bPendingKillPending") == Some(true) {
                    continue;
                }
                if reflect::is_a(actor, "NPCZoneManager") {
                    scan_zone_manager(actor, &mut species_zones);
                } else if reflect::is_a(actor, "InstancedFoliageActor") {
                    scan_foliage_actor(actor, &mut harvest_cache, &mut res_points);
                } else if reflect::is_a(actor, "PrimalDinoCharacter") {
                    if reflect::get_bool(actor, "bIsDead") == Some(true) {
                        continue;
                    }
                    let team = reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(0);
                    let tamed = team >= WILD_TEAM_MAX
                        || reflect::offset(actor, "TamerString").is_some_and(|o| unsafe { fstring_non_empty(actor + o) })
                        || reflect::offset(actor, "TribeName").is_some_and(|o| unsafe { fstring_non_empty(actor + o) });
                    if !tamed {
                        let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
                        let lvl = dino_level(actor);
                        wild_stats
                            .entry(cls)
                            .and_modify(|(c, mx)| {
                                *c += 1;
                                *mx = (*mx).max(lvl);
                            })
                            .or_insert((1, lvl));
                        if let Some(loc) = actor_location_arr(actor) {
                            wild_points.entry(cls).or_default().push(loc);
                            // Organic Polymer creatures (Kairuku / Hesperornis / Mantis / Karkinos) double as resource hotspots.
                            if let Some(kind) = classify_world_actor(&reflect::class_name(actor)) {
                                res_points.entry(kind).or_default().push(loc);
                            }
                        }
                    }
                } else {
                    let cls_name = reflect::class_name(actor);
                    if let Some(kind) = classify_world_actor(&cls_name)
                        && let Some(loc) = actor_location_arr(actor)
                    {
                        res_points.entry(kind).or_default().push(loc);
                        if kind == ResourceKind::ExplorerNote
                            && let Some(index) = reflect::get::<i32>(actor, "ExplorerNoteIndex").filter(|&i| i >= 0)
                        {
                            notes.push((index, loc));
                        }
                    }
                }
            }
        }

        // Merge species entries by (species_name, class_name) across spawn zones + live wild counts.
        let mut all_classes: Vec<usize> = species_zones.keys().copied().collect();
        for &cls in wild_stats.keys() {
            if !species_zones.contains_key(&cls) {
                all_classes.push(cls);
            }
        }
        let mut dinos: Vec<DinoAtlasEntry> = Vec::with_capacity(all_classes.len());
        for cls in all_classes {
            let (species, class_name) = species_label_for_class(cls);
            let (wild_count, max_level) = wild_stats.get(&cls).copied().unwrap_or((0, 0));
            let base_zones = species_zones
                .get(&cls)
                .map(|raw| cluster_spawn_zones(raw, ZONE_CELL_CM, MAX_ZONES_PER_SPECIES))
                .unwrap_or_default();
            let pts = wild_points.get(&cls).map(Vec::as_slice).unwrap_or(&[]);
            let zones = merge_wild_fallback_zones(base_zones, pts, ZONE_CELL_CM, MAX_ZONES_PER_SPECIES);
            if zones.is_empty() && wild_count == 0 {
                continue;
            }
            dinos.push(DinoAtlasEntry { species, class_name, wild_count, max_level, zones });
        }
        dinos.sort_by(|a, b| a.species.cmp(&b.species).then_with(|| a.class_name.cmp(&b.class_name)));

        let mut resources: Vec<ResourceAtlasEntry> = Vec::new();
        for (kind, pts) in res_points {
            let total_nodes = pts.len() as u32;
            let hotspots = cluster_points(&pts, RESOURCE_CELL_CM, MAX_HOTSPOTS_PER_RESOURCE);
            if !hotspots.is_empty() {
                resources.push(ResourceAtlasEntry { kind, total_nodes, hotspots });
            }
        }

        let scan_ms = t0.elapsed().as_secs_f64() * 1000.0;
        Some(AtlasData { generated_at: now_unix_s(), scan_ms, gps, dinos, resources, notes, ground: None })
    }

    fn write_atlas(atlas: &AtlasData, dir: &Path) {
        let json = atlas.to_json();
        atomic_write_logged("livemods", &dir.join(MAP_ATLAS_JSON), &json);
        eprintln!(
            "livemods: atlas v{ATLAS_VERSION} written after a {:.1} ms scan: {} dinos, {} resource kinds, {} explorer notes, ground {}, {} bytes",
            atlas.scan_ms,
            atlas.dinos.len(),
            atlas.resources.len(),
            atlas.notes.len(),
            atlas.ground.as_ref().map_or("to follow".to_string(), |g| format!("traced, {} indoor zones", g.caves.len())),
            json.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_defers_past_hot_reload_gate_and_respects_requests() {
        assert_eq!(plan_startup(false, Duration::from_secs(0), || panic!("must wait")), AtlasAction::Wait);
        assert_eq!(
            plan_startup(false, STARTUP_DEFER - Duration::from_millis(1), || panic!("must wait")),
            AtlasAction::Wait
        );
        assert_eq!(plan_startup(false, STARTUP_DEFER, || true), AtlasAction::Skip);
        assert_eq!(plan_startup(false, STARTUP_DEFER, || false), AtlasAction::Run);
        assert_eq!(plan_startup(true, Duration::ZERO, || panic!("req runs immediately")), AtlasAction::Run);
    }

    #[test]
    fn classifies_harvest_items_and_world_actors_accurately() {
        assert_eq!(
            classify_resource_item("PrimalItemResource_Metal_C", "HarvestComponent_MetalRock_C"),
            Some(ResourceKind::Metal)
        );
        assert_eq!(
            classify_resource_item("PrimalItemResource_Metal_C", "HarvestComponent_RichMetal_C"),
            Some(ResourceKind::RichMetal)
        );
        assert_eq!(classify_resource_item("PrimalItemResource_Crystal_C", ""), Some(ResourceKind::Crystal));
        assert_eq!(classify_resource_item("PrimalItemResource_Obsidian_C", ""), Some(ResourceKind::Obsidian));
        assert_eq!(classify_resource_item("PrimalItemResource_Oil_C", ""), Some(ResourceKind::Oil));
        assert_eq!(classify_resource_item("PrimalItemResource_Silicon_C", ""), Some(ResourceKind::SilicaPearls));
        assert_eq!(classify_resource_item("PrimalItemResource_BlackPearl_C", ""), Some(ResourceKind::BlackPearls));
        assert_eq!(
            classify_resource_item("PrimalItemResource_Polymer_Organic_C", ""),
            Some(ResourceKind::OrganicPolymer)
        );
        assert_eq!(classify_resource_item("PrimalItemResource_ElementShard_C", ""), Some(ResourceKind::Element));
        assert_eq!(classify_resource_item("PrimalItemResource_Gem_BioLum_C", ""), Some(ResourceKind::BlueGem));
        assert_eq!(classify_resource_item("PrimalItemResource_Stone_C", ""), None);

        assert_eq!(classify_world_actor("BeaverDam_C"), Some(ResourceKind::BeaverDam));
        assert_eq!(classify_world_actor("Kairuku_Character_BP_C"), Some(ResourceKind::OrganicPolymer));
        assert_eq!(classify_world_actor("Hesperornis_Character_BP_C"), Some(ResourceKind::OrganicPolymer));
        assert_eq!(classify_world_actor("Mantis_Character_BP_C"), Some(ResourceKind::OrganicPolymer));
        assert_eq!(classify_world_actor("OilVein_Base_BP_C"), Some(ResourceKind::Oil));
        assert_eq!(classify_world_actor("WaterVein_Base_BP_C"), Some(ResourceKind::WaterVein));
        assert_eq!(classify_world_actor("GasVein_Base_BP_C"), Some(ResourceKind::GasVein));
        assert_eq!(classify_world_actor("ChargeNode_Base_BP_C"), Some(ResourceKind::ChargeNode));
        assert_eq!(classify_world_actor("TributeTerminal_Red_C"), Some(ResourceKind::Obelisk));
        assert_eq!(classify_world_actor("ArtifactCrate_1_C"), Some(ResourceKind::Artifact));
        assert_eq!(classify_world_actor("ExplorerChest_Base_C"), Some(ResourceKind::ExplorerNote));
        assert_eq!(classify_world_actor("ExplorerNote_Helena_C"), Some(ResourceKind::ExplorerNote));
        assert_eq!(classify_world_actor("SupplyCrate_Cave_QualityTier2_C"), Some(ResourceKind::LootCrate));
        assert_eq!(classify_world_actor("SupplyCrate_OceanInstant_C"), Some(ResourceKind::LootCrate));
        // Must NOT misclassify unrelated dinos with resource names in their class.
        assert_eq!(classify_world_actor("CrystalWyvern_Character_BP_WS_C"), None);
    }

    #[test]
    fn classifies_foliage_mesh_names_without_false_positives() {
        assert_eq!(classify_foliage_mesh_name("SM_MetalRock_Rich_01"), Some(ResourceKind::RichMetal));
        assert_eq!(classify_foliage_mesh_name("RichMetal_02"), Some(ResourceKind::RichMetal));
        assert_eq!(classify_foliage_mesh_name("SM_MetalRock_01"), Some(ResourceKind::Metal));
        assert_eq!(classify_foliage_mesh_name("SM_Crystal_Cluster_02"), Some(ResourceKind::Crystal));
        assert_eq!(classify_foliage_mesh_name("SM_Obsidian_Rock_01"), Some(ResourceKind::Obsidian));
        assert_eq!(classify_foliage_mesh_name("SM_OilRock_Ocean_01"), Some(ResourceKind::Oil));
        assert_eq!(classify_foliage_mesh_name("SM_PearlClam_01"), Some(ResourceKind::SilicaPearls));
        assert_eq!(classify_foliage_mesh_name("SM_BlackPearl_Node_01"), Some(ResourceKind::BlackPearls));
        assert_eq!(classify_foliage_mesh_name("SM_BlueGem_01"), Some(ResourceKind::BlueGem));
        assert_eq!(classify_foliage_mesh_name("SM_GreenGem_01"), Some(ResourceKind::GreenGem));
        assert_eq!(classify_foliage_mesh_name("SM_RedGem_01"), Some(ResourceKind::RedGem));
        assert_eq!(classify_foliage_mesh_name("SM_ElementShard_01"), Some(ResourceKind::Element));
        assert_eq!(classify_foliage_mesh_name("SM_SulfurRock_01"), Some(ResourceKind::Sulfur));
        assert_eq!(classify_foliage_mesh_name("SM_SaltRock_01"), Some(ResourceKind::Salt));
        // Generic foliage / rocks must stay None.
        assert_eq!(classify_foliage_mesh_name("SM_Tree_Pine_01"), None);
        assert_eq!(classify_foliage_mesh_name("SM_Bush_Fern_02"), None);
        assert_eq!(classify_foliage_mesh_name("SM_Rock_Large_04"), None);
        assert_eq!(classify_foliage_mesh_name("SM_RiverRock_03"), None);
    }

    #[test]
    fn stale_v1_atlas_triggers_regen_and_wild_fallback_zones_cover_unlisted_dinos() {
        assert!(!is_current_atlas_json("{\n  \"version\": 1,\n}"));
        assert!(!is_current_atlas_json("{\n  \"version\": 2,\n  \"ground\": {}\n}"));
        assert!(!is_current_atlas_json("{\n  \"version\": 3,\n}"), "cut short before its ground was traced");
        assert!(is_current_atlas_json("{\n  \"version\": 3,\n  \"ground\": {}\n}"));
        assert_eq!(
            plan_startup(false, STARTUP_DEFER, || is_current_atlas_json("{\"version\": 1}")),
            AtlasAction::Run
        );
        assert_eq!(
            plan_startup(false, STARTUP_DEFER, || is_current_atlas_json("{\"version\": 3, \"ground\": {}}")),
            AtlasAction::Skip
        );

        let wild_only = merge_wild_fallback_zones(
            Vec::new(),
            &[[10_000.0, 20_000.0, 100.0], [11_000.0, 20_500.0, 120.0]],
            ZONE_CELL_CM,
            MAX_ZONES_PER_SPECIES,
        );
        assert_eq!(wild_only.len(), 1);
        assert_eq!(wild_only[0].count, 2);
        assert!((wild_only[0].weight - 0.05).abs() < 1e-4);
    }

    #[test]
    fn spatial_clustering_aggregates_nodes_and_caps_count() {
        let pts = vec![
            [1_000.0, 2_000.0, 100.0],
            [2_000.0, 2_000.0, 200.0],
            [3_000.0, 2_000.0, 300.0],
            [50_000.0, -40_000.0, 500.0],
            [f32::NAN, 0.0, 0.0],
        ];
        let clusters = cluster_points(&pts, 10_000.0, 10);
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].count, 3);
        assert!((clusters[0].x - 2_000.0).abs() < 1e-3);
        assert!((clusters[0].y - 2_000.0).abs() < 1e-3);
        assert!((clusters[0].z - 200.0).abs() < 1e-3);
        assert!((clusters[0].radius - 1_000.0).abs() < 1e-3);
        assert_eq!(clusters[1].count, 1);
        assert_eq!(clusters[1].radius, 500.0);

        // A cave under a hill is its own place.
        assert_eq!(cluster_points(&[[1_000.0, 2_000.0, 9_000.0], [1_000.0, 2_000.0, -9_000.0]], 10_000.0, 10).len(), 2);

        // Max cluster cap keeps dense cluster first.
        let top1 = cluster_points(&pts, 10_000.0, 1);
        assert_eq!(top1.len(), 1);
        assert_eq!(top1[0].count, 3);
    }

    #[test]
    fn spawn_zone_clustering_averages_weight_and_preserves_radius() {
        let raw = vec![
            ([10_000.0, 10_000.0, 0.0], 8_000.0, 0.2),
            ([14_000.0, 12_000.0, 100.0], 12_000.0, 0.4),
            ([-90_000.0, 80_000.0, 50.0], 6_000.0, 0.1),
        ];
        let zones = cluster_spawn_zones(&raw, 18_000.0, 8);
        assert_eq!(zones.len(), 2);
        assert_eq!(zones[0].count, 2);
        assert!((zones[0].weight - 0.3).abs() < 1e-4);
        assert!(zones[0].radius >= 12_000.0);
        assert_eq!(zones[1].count, 1);
    }

    #[test]
    fn atlas_json_serialization_is_compact_and_valid() {
        let atlas = AtlasData {
            generated_at: 1_796_601_600,
            scan_ms: 14.25,
            gps: GpsMeta::default(),
            dinos: vec![DinoAtlasEntry {
                species: "Rex".into(),
                class_name: "Rex_Character_BP_C".into(),
                wild_count: 24,
                max_level: 145,
                zones: vec![SpawnZone { x: 10000.0, y: -20000.0, z: 500.0, radius: 15000.0, weight: 0.125, count: 2 }],
            }],
            resources: vec![ResourceAtlasEntry {
                kind: ResourceKind::RichMetal,
                total_nodes: 42,
                hotspots: vec![Hotspot { x: 40000.0, y: -60000.0, z: 12000.0, count: 42, radius: 4500.0 }],
            }],
            notes: vec![(217, [1000.0, -2000.0, 300.0])],
            ground: Some(Ground { origin: [-396_875.0; 2], step: [3_125.0; 2], cols: 2, heights: vec![0.0, 400.0, -9_000.0, f32::NAN], caves: vec![[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]], roofed: false }),
        };
        let json = atlas.to_json();
        assert!(json.contains("\"version\": 3") && is_current_atlas_json(&json));
        assert!(json.contains("\"species\":\"Rex\""));
        assert!(json.contains("\"name\":\"Rex\""));
        assert!(json.contains("\"wild_count\":24"));
        assert!(json.contains("\"lat_min\":"));
        assert!(json.contains("\"rarity\":\"uncommon\""));
        assert!(json.contains("\"id\":\"rich_metal\""));
        assert!(json.contains("\"label\":\"Rich Metal\""));
        assert!(json.contains("\"name\":\"Rich Metal\""));
        assert!(json.contains("\"color\":\"#E0B44C\""));
        assert!(json.contains("\"total_nodes\":42"));
        assert!(json.contains("\"lat\":42.50"));
        assert!(json.contains("\"lon\":55.00"));
        // Verify JSON parses cleanly with serde_json!
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("atlas JSON must be valid JSON");
        assert_eq!(parsed["version"], 3);
        assert_eq!(parsed["notes"][0], serde_json::json!([217, 1000, -2000, 300]));
        assert_eq!(parsed["ground"]["heights"].as_str().map(str::len), Some(12));
        assert_eq!(parsed["ground"]["caves"][0][5], 5);
        assert_eq!(parsed["dinos"][0]["name"], "Rex");
        assert_eq!(parsed["resources"][0]["name"], "Rich Metal");
        assert!(json.len() < 200_000);
    }
}
