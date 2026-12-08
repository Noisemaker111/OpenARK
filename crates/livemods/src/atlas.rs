//! Live server dino spawn-zone and resource-hotspot atlas generator writing `<state_dir>/map-atlas.json`.
use ark_contracts::kv::json_quote;
use std::collections::BTreeMap;
use std::time::Duration;

pub const MAP_ATLAS_REQ: &str = "map-atlas.req";
pub const MAP_ATLAS_JSON: &str = "map-atlas.json";
/// Wait after `liblivemods.so` loads before running the first lazy atlas scan so hot-reloads
/// and RCON checks never hit a world-walk stall.
pub const STARTUP_DEFER: Duration = Duration::from_secs(15);

pub const RESOURCE_CELL_CM: f32 = 12_000.0;
pub const ZONE_CELL_CM: f32 = 18_000.0;
pub const MAX_HOTSPOTS_PER_RESOURCE: usize = 96;
pub const MAX_ZONES_PER_SPECIES: usize = 48;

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
    Obelisk,
    Artifact,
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
            Self::Obelisk => "obelisk",
            Self::Artifact => "artifact",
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
            Self::Obelisk => "Obelisks",
            Self::Artifact => "Artifacts",
        }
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

/// Classifies standalone world actors (Beaver Dams, Oil Veins, Kairuku/Hesperornis, Obelisks, Artifacts, etc.).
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
    if c.contains("kairuku_character") || c.contains("hesperornis_character") {
        return Some(ResourceKind::OrganicPolymer);
    }
    if c.contains("character_bp") || c.contains("dino") {
        return None;
    }
    if c.contains("oilvein") || c.contains("oilrock") {
        Some(ResourceKind::Oil)
    } else if c.contains("blackpearl") {
        Some(ResourceKind::BlackPearls)
    } else if c.contains("silicapearl") || c.contains("clam") {
        Some(ResourceKind::SilicaPearls)
    } else if c.contains("elementvein") || c.contains("chargenode") {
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
}

/// Aggregates raw 3D node positions into compact spatial clusters on an O(N) grid.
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
    let mut cells: BTreeMap<(i32, i32), Acc> = BTreeMap::new();
    for &[x, y, z] in points {
        if !(x.is_finite() && y.is_finite() && z.is_finite()) || x.abs() > 1e7 || y.abs() > 1e7 {
            continue;
        }
        let gx = (x / cell_cm).floor() as i32;
        let gy = (y / cell_cm).floor() as i32;
        cells
            .entry((gx, gy))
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

impl AtlasData {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(32 * 1024);
        out.push_str("{\n");
        out.push_str("  \"version\": 1,\n");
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
                    format!(
                        "{{\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"radius\":{:.0},\"weight\":{:.4},\"count\":{}}}",
                        z.x, z.y, z.z, z.radius, z.weight, z.count
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "    {{\"species\":{},\"class_name\":{},\"wild_count\":{},\"max_level\":{},\"zones\":[{zones}]}}{comma}\n",
                json_quote(&d.species),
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
                    format!(
                        "{{\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"count\":{},\"radius\":{:.0}}}",
                        h.x, h.y, h.z, h.count, h.radius
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "    {{\"id\":\"{}\",\"label\":{},\"total_nodes\":{},\"hotspots\":[{spots}]}}{comma}\n",
                r.kind.id(),
                json_quote(r.kind.label()),
                r.total_nodes,
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }
}

#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use ark_contracts::kv::{atomic_write_logged, now_unix_s};
    use ark_server_abi::offsets::{CLASS_CDO, LEVEL_ACTORS, OBJ_CLASS, SCENE_COMP_LOC, WILD_TEAM_MAX};
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{fstring_non_empty, is_valid_uobj, read_tarray};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{actor_location_arr, game_world, persistent_world_settings, world_levels};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Instant;

    /// Verified Linux `USceneComponent::Bounds` (`FBoxSphereBounds`: Origin +0x00, BoxExtent +0x0c, SphereRadius +0x18).
    /// Confirmed via Linux `USceneComponent::UpdateBounds` (0x27dc230: `lea r14, [rbx+0x104]`).
    const SCENE_COMP_BOUNDS_OFF: usize = 0x104;
    /// Translation vector inside row-major 4x4 `FMatrix` (`FInstancedStaticMeshInstanceData::Transform`).
    const FMATRIX_TRANS_OFF: usize = 0x30;
    const DEFAULT_HISM_ELEM_SIZE: usize = 80;

    struct AtlasState {
        loaded_at: Instant,
        initial_done: bool,
        req_seen_during_defer: bool,
    }

    impl AtlasState {
        fn new() -> Self {
            Self { loaded_at: Instant::now(), initial_done: false, req_seen_during_defer: false }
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
                    dir.join(MAP_ATLAS_JSON).exists()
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
                        write_atlas(world, dir);
                        return;
                    }
                }
            }
            let req = dir.join(MAP_ATLAS_REQ);
            if ch.has(MAP_ATLAS_REQ) && std::fs::remove_file(&req).is_ok() {
                write_atlas(world, dir);
            }
        });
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

    fn scan_foliage_actor(
        actor: usize,
        harvest_cache: &mut HashMap<usize, Option<ResourceKind>>,
        res_points: &mut BTreeMap<ResourceKind, Vec<[f32; 3]>>,
    ) {
        let Some(comp_arr_off) = reflect::offset(actor, "InstancedStaticMeshComponent") else {
            return;
        };
        let (cdata_raw, cnum) = unsafe { read_tarray(actor + comp_arr_off) };
        if cdata_raw.is_null() {
            return;
        }
        let cdata = cdata_raw as *const usize;
        for ci in 0..cnum {
            let comp = unsafe { *cdata.add(ci) };
            if !unsafe { is_valid_uobj(comp) } {
                continue;
            }
            let Some(attached_cls) = reflect::get::<usize>(comp, "AttachedComponentClass").filter(|&c| c >= 0x10000)
            else {
                continue;
            };
            let hint = reflect::obj_name(comp);
            let kind = *harvest_cache
                .entry(attached_cls)
                .or_insert_with(|| classify_harvesting_component_class(attached_cls, &hint));
            let Some(kind) = kind else { continue };

            let (arr_off, elem_size) = match reflect::struct_array_info(comp, "PerInstanceSMData") {
                Some((off, sz, _)) => (off, sz),
                None => match reflect::offset(comp, "PerInstanceSMData") {
                    Some(off) => (off, DEFAULT_HISM_ELEM_SIZE),
                    None => continue,
                },
            };
            let (idata_raw, inum) = unsafe { read_tarray(comp + arr_off) };
            if idata_raw.is_null() || inum == 0 {
                continue;
            }
            let comp_origin = unsafe { *((comp + SCENE_COMP_LOC) as *const [f32; 3]) };
            let origin_ok = comp_origin.iter().all(|v| v.is_finite() && v.abs() < 1e7);
            let ox = if origin_ok { comp_origin[0] } else { 0.0 };
            let oy = if origin_ok { comp_origin[1] } else { 0.0 };
            let oz = if origin_ok { comp_origin[2] } else { 0.0 };
            let pts = res_points.entry(kind).or_default();
            for ii in 0..inum {
                let elem = idata_raw as usize + ii * elem_size;
                let loc = unsafe { *((elem + FMATRIX_TRANS_OFF) as *const [f32; 3]) };
                if loc.iter().all(|v| v.is_finite() && v.abs() < 1e7) && (loc[0] != 0.0 || loc[1] != 0.0) {
                    pts.push([loc[0] + ox, loc[1] + oy, loc[2] + oz]);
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

    fn write_atlas(world: usize, dir: &Path) {
        let t0 = Instant::now();
        let Some((levels, lnum)) = world_levels(world) else { return };
        let gps = read_gps_meta(world);

        let mut species_zones: HashMap<usize, Vec<([f32; 3], f32, f32)>> = HashMap::with_capacity(160);
        let mut wild_stats: HashMap<usize, (u32, i32)> = HashMap::with_capacity(160);
        let mut harvest_cache: HashMap<usize, Option<ResourceKind>> = HashMap::with_capacity(256);
        let mut res_points: BTreeMap<ResourceKind, Vec<[f32; 3]>> = BTreeMap::new();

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
                        // Organic Polymer creatures (Kairuku / Hesperornis) double as live resource hotspots.
                        if let Some(kind) = classify_world_actor(&reflect::class_name(actor))
                            && let Some(loc) = actor_location_arr(actor)
                        {
                            res_points.entry(kind).or_default().push(loc);
                        }
                    }
                } else {
                    let cls_name = reflect::class_name(actor);
                    if let Some(kind) = classify_world_actor(&cls_name)
                        && let Some(loc) = actor_location_arr(actor)
                    {
                        res_points.entry(kind).or_default().push(loc);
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
            let zones = species_zones
                .get(&cls)
                .map(|raw| cluster_spawn_zones(raw, ZONE_CELL_CM, MAX_ZONES_PER_SPECIES))
                .unwrap_or_default();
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
        let atlas = AtlasData { generated_at: now_unix_s(), scan_ms, gps, dinos, resources };
        let json = atlas.to_json();
        atomic_write_logged("livemods", &dir.join(MAP_ATLAS_JSON), &json);
        eprintln!(
            "livemods: atlas: wrote {} dinos, {} resource layers ({} bytes) in {:.2} ms",
            atlas.dinos.len(),
            atlas.resources.len(),
            json.len(),
            scan_ms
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
        assert_eq!(classify_world_actor("OilVein_Base_BP_C"), Some(ResourceKind::Oil));
        assert_eq!(classify_world_actor("TributeTerminal_Red_C"), Some(ResourceKind::Obelisk));
        assert_eq!(classify_world_actor("ArtifactCrate_1_C"), Some(ResourceKind::Artifact));
        // Must NOT misclassify unrelated dinos with resource names in their class.
        assert_eq!(classify_world_actor("CrystalWyvern_Character_BP_WS_C"), None);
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
        };
        let json = atlas.to_json();
        assert!(json.contains("\"version\": 1"));
        assert!(json.contains("\"species\":\"Rex\""));
        assert!(json.contains("\"wild_count\":24"));
        assert!(json.contains("\"id\":\"rich_metal\""));
        assert!(json.contains("\"label\":\"Rich Metal\""));
        assert!(json.contains("\"total_nodes\":42"));
        assert!(json.len() < 200_000);
    }
}
