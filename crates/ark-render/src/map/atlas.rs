//! Built-in Dino & Resource Spawn Explorer atlas fetcher (`GET /api/map/<Map>/atlas.json`),
//! disk cache, zero-dependency JSON parser, offline landmark fallback, and live search.

use crate::hud::canvas::{Color, palette};
use crate::map::coords::GpsConfig;
use crate::map::tiles::{cache_dir_for, https_get, sanitize_map_slug};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_ATLAS_BYTES: usize = 8 * 1024 * 1024;
const FETCH_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnRarity {
    Common,
    Uncommon,
    Rare,
    VeryRare,
}

impl SpawnRarity {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "common" | "high" | "abundant" => Self::Common,
            "uncommon" | "medium" | "moderate" => Self::Uncommon,
            "rare" | "low" => Self::Rare,
            "very_rare" | "very rare" | "veryrare" | "ultra" => Self::VeryRare,
            _ => Self::Uncommon,
        }
    }

    pub fn from_weight(weight: f32) -> Self {
        if weight >= 0.20 {
            Self::Common
        } else if weight >= 0.08 {
            Self::Uncommon
        } else if weight >= 0.025 {
            Self::Rare
        } else {
            Self::VeryRare
        }
    }

    pub fn color(self, alpha: f32) -> Color {
        let base = match self {
            Self::Common => palette::RARITY_COMMON,
            Self::Uncommon => palette::RARITY_UNCOMMON,
            Self::Rare => palette::RARITY_RARE,
            Self::VeryRare => palette::RARITY_VERY_RARE,
        };
        base.with_alpha(alpha)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpawnZoneBox {
    pub lat_min: f32,
    pub lon_min: f32,
    pub lat_max: f32,
    pub lon_max: f32,
    pub rarity: SpawnRarity,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DinoSpawnEntry {
    pub name: String,
    pub class_name: String,
    pub wild_count: u32,
    pub max_level: u32,
    pub diet: String,
    pub rideable: bool,
    pub flyer: bool,
    pub head_mult: f32,
    pub traps: String,
    pub egg_temp: String,
    pub taming_method: String,
    pub zones: Vec<SpawnZoneBox>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceHotspot {
    pub lat: f32,
    pub lon: f32,
    pub count: u32,
    pub radius_deg: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceLayer {
    pub id: String,
    pub name: String,
    pub color_hex: String,
    pub total_nodes: u32,
    pub hotspots: Vec<ResourceHotspot>,
    /// `[lat_x2, lon_x2, density]` (`lat = cell[0] * 0.5`, `lon = cell[1] * 0.5`).
    pub cells: Vec<[u16; 3]>,
}

fn default_resource_color_hex(id: &str) -> &'static str {
    match id.trim().to_ascii_lowercase().as_str() {
        "rich_metal" => "E0B44C",
        "metal" => "B89A62",
        "crystal" => "74C0FC",
        "obsidian" => "8B7EC8",
        "oil" => "7B8494",
        "silica_pearls" | "silica" => "E2E8F0",
        "black_pearls" => "6B5CA5",
        "organic_polymer" => "F4A261",
        "beaver_dam" => "C08552",
        "element" => "C084FC",
        "blue_gem" => "4DA6FF",
        "green_gem" => "4ADE80",
        "red_gem" => "F87171",
        "sulfur" => "EAB308",
        "salt" => "CBD5E1",
        "sap" => "D97706",
        "water_vein" => "38BDF8",
        "gas_vein" => "A3E635",
        "charge_node" => "22D3EE",
        "obelisk" => "5DA9E9",
        "artifact" => "FACC15",
        "explorer_note" => "FDE68A",
        "loot_crate" => "F97316",
        _ => "C9A25B",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandmarkKind {
    Obelisk,
    Cave,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LandmarkPin {
    pub kind: LandmarkKind,
    pub name: String,
    pub lat: f32,
    pub lon: f32,
    pub color_hex: String,
}

#[derive(Clone, Debug, Default)]
pub struct MapAtlas {
    pub dinos: Vec<DinoSpawnEntry>,
    pub resources: Vec<ResourceLayer>,
    pub landmarks: Vec<LandmarkPin>,
    pub loaded_from_server: bool,
}

impl MapAtlas {
    /// Case-insensitive species search sorted by prefix match then wild count descending.
    pub fn search_dinos(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_ascii_lowercase();
        let mut hits: Vec<(bool, u32, usize)> = self
            .dinos
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let nl = d.name.to_ascii_lowercase();
                let cl = d.class_name.to_ascii_lowercase();
                if q.is_empty() || nl.contains(&q) || cl.contains(&q) {
                    let prefix = !q.is_empty() && nl.starts_with(&q);
                    Some((prefix, d.wild_count, i))
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| self.dinos[a.2].name.cmp(&self.dinos[b.2].name))
        });
        hits.into_iter().map(|(_, _, i)| i).collect()
    }

    /// Case-insensitive resource search.
    pub fn search_resources(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_ascii_lowercase();
        self.resources
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                if q.is_empty()
                    || r.name.to_ascii_lowercase().contains(&q)
                    || r.id.to_ascii_lowercase().contains(&q)
                {
                    Some(i)
                } else {
                    None
                }
            })
            .collect()
    }
}

struct AtlasStore {
    by_map: HashMap<String, Arc<MapAtlas>>,
    in_flight: HashSet<String>,
    last_attempt: HashMap<String, Instant>,
}

static STORE: OnceLock<Mutex<AtlasStore>> = OnceLock::new();

fn store() -> &'static Mutex<AtlasStore> {
    STORE.get_or_init(|| {
        Mutex::new(AtlasStore {
            by_map: HashMap::new(),
            in_flight: HashSet::new(),
            last_attempt: HashMap::new(),
        })
    })
}

fn should_start_fetch(
    loaded_from_server: bool,
    in_flight: bool,
    last_attempt: Option<Instant>,
    now: Instant,
) -> bool {
    if loaded_from_server || in_flight {
        return false;
    }
    if let Some(prev) = last_attempt {
        if now.saturating_duration_since(prev) < FETCH_RETRY_COOLDOWN {
            return false;
        }
    }
    true
}

/// Returns a zero-copy `Arc<MapAtlas>` handle for the map's atlas (creating offline fallback
/// landmarks immediately and triggering a background HTTPS fetch for `/api/map/<Map>/atlas.json`,
/// with 30s retry cooldown if a previous fetch failed). Returning `Arc` avoids deep-cloning the
/// ~1.85 MB atlas (hundreds of heap `Vec`/`String`s) on every single HUD frame (60-144 Hz).
pub fn get_or_fetch(map_name: &str) -> Arc<MapAtlas> {
    let slug = sanitize_map_slug(map_name);
    if !crate::hud::custom_map_ui_enabled() {
        return Arc::new(builtin_fallback_atlas(&slug));
    }
    let mut should_spawn = false;
    let now = Instant::now();
    let out = {
        let mut s = match store().lock() {
            Ok(g) => g,
            Err(_) => return Arc::new(builtin_fallback_atlas(&slug)),
        };
        let loaded = s.by_map.get(&slug).is_some_and(|a| a.loaded_from_server);
        let in_fl = s.in_flight.contains(&slug);
        let prev = s.last_attempt.get(&slug).copied();
        if should_start_fetch(loaded, in_fl, prev, now) {
            s.in_flight.insert(slug.clone());
            s.last_attempt.insert(slug.clone(), now);
            should_spawn = true;
        }
        Arc::clone(
            s.by_map
                .entry(slug.clone())
                .or_insert_with(|| Arc::new(builtin_fallback_atlas(&slug))),
        )
    };

    if should_spawn {
        let cache_path = atlas_cache_path(&slug);
        let slug_bg = slug.clone();
        let _ = std::thread::Builder::new()
            .name(format!("ark-atlas-{slug}"))
            .spawn(move || {
                // Load disk cache first so UI populates immediately even offline.
                if let Ok(raw) = std::fs::read_to_string(&cache_path) {
                    if let Some(parsed) = parse_atlas_json(&slug_bg, &raw, false) {
                        if let Ok(mut s) = store().lock() {
                            if !s.by_map.get(&slug_bg).is_some_and(|a| a.loaded_from_server) {
                                s.by_map.insert(slug_bg.clone(), Arc::new(parsed));
                            }
                        }
                    }
                }
                // Refresh from live panel API.
                let path = format!("/api/map/{slug_bg}/atlas.json");
                let live = https_get(&path, MAX_ATLAS_BYTES).ok().and_then(|bytes| {
                    let raw = String::from_utf8_lossy(&bytes);
                    parse_atlas_json(&slug_bg, &raw, true).map(|parsed| (bytes, parsed))
                });
                if let Some((bytes, parsed)) = live {
                    if let Some(parent) = cache_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(&cache_path, &bytes);
                    if let Ok(mut s) = store().lock() {
                        s.by_map.insert(slug_bg.clone(), Arc::new(parsed));
                        s.in_flight.remove(&slug_bg);
                    }
                } else if let Ok(mut s) = store().lock() {
                    s.in_flight.remove(&slug_bg);
                }
            });
    }
    out
}

fn atlas_cache_path(slug: &str) -> PathBuf {
    cache_dir_for(slug).join("atlas.json")
}

/// Built-in fallback landmarks & core species/resource presets so Obelisks, Caves, and the
/// Spawn Explorer drawer render cleanly even offline or before the live atlas API populates.
pub fn builtin_fallback_atlas(map_name: &str) -> MapAtlas {
    let lower = map_name.to_ascii_lowercase();
    let mut landmarks = Vec::new();
    let mut resources = Vec::new();
    let mut dinos = Vec::new();

    if lower.contains("island") {
        landmarks.extend([
            LandmarkPin { kind: LandmarkKind::Obelisk, name: "Red Obelisk".into(), lat: 79.8, lon: 17.4, color_hex: "D85555".into() },
            LandmarkPin { kind: LandmarkKind::Obelisk, name: "Green Obelisk".into(), lat: 59.0, lon: 72.3, color_hex: "52B788".into() },
            LandmarkPin { kind: LandmarkKind::Obelisk, name: "Blue Obelisk".into(), lat: 25.5, lon: 25.6, color_hex: "5DA9E9".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Lower South Cave".into(), lat: 80.3, lon: 53.5, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Central Cave".into(), lat: 41.5, lon: 46.9, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Lava Cave".into(), lat: 70.6, lon: 86.1, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Upper South Cave".into(), lat: 68.2, lon: 56.2, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "North West Cave".into(), lat: 19.3, lon: 19.0, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "North East Cave".into(), lat: 14.7, lon: 85.4, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Swamp Cave".into(), lat: 62.7, lon: 37.3, color_hex: "D9A05B".into() },
            LandmarkPin { kind: LandmarkKind::Cave, name: "Snow Cave".into(), lat: 29.1, lon: 31.8, color_hex: "D9A05B".into() },
        ]);
        resources.extend([
            ResourceLayer {
                id: "metal".into(),
                name: "Rich Metal".into(),
                color_hex: "C9A25B".into(),
                total_nodes: 0,
                hotspots: Vec::new(),
                cells: vec![[76, 84, 5], [82, 114, 5], [72, 134, 4], [148, 86, 3], [52, 52, 4]],
            },
            ResourceLayer {
                id: "obsidian".into(),
                name: "Obsidian".into(),
                color_hex: "7B6FA8".into(),
                total_nodes: 0,
                hotspots: Vec::new(),
                cells: vec![[76, 86, 5], [70, 118, 4], [62, 136, 4], [52, 54, 4]],
            },
            ResourceLayer {
                id: "crystal".into(),
                name: "Crystal".into(),
                color_hex: "74C0FC".into(),
                total_nodes: 0,
                hotspots: Vec::new(),
                cells: vec![[76, 82, 4], [52, 52, 5], [148, 86, 3], [70, 116, 4]],
            },
            ResourceLayer {
                id: "silica".into(),
                name: "Silica Pearls".into(),
                color_hex: "E2E8F0".into(),
                total_nodes: 0,
                hotspots: Vec::new(),
                cells: vec![[44, 18, 4], [62, 18, 4], [178, 128, 3], [22, 50, 4]],
            },
            ResourceLayer {
                id: "oil".into(),
                name: "Oil Rocks".into(),
                color_hex: "6B7280".into(),
                total_nodes: 0,
                hotspots: Vec::new(),
                cells: vec![[32, 22, 5], [22, 34, 5], [24, 56, 4], [180, 148, 3]],
            },
        ]);
        dinos.extend([
            DinoSpawnEntry {
                name: "Argentavis".into(),
                class_name: "Argent_Character_BP_C".into(),
                wild_count: 0,
                max_level: 150,
                diet: "Carnivore".into(),
                rideable: true,
                flyer: true,
                head_mult: 1.0,
                traps: "3 Dino Gates".into(),
                egg_temp: "12-13.5 C".into(),
                taming_method: "Knockout".into(),
                zones: vec![
                    SpawnZoneBox { lat_min: 14.0, lon_min: 18.0, lat_max: 42.0, lon_max: 78.0, rarity: SpawnRarity::Common },
                    SpawnZoneBox { lat_min: 52.0, lon_min: 70.0, lat_max: 66.0, lon_max: 86.0, rarity: SpawnRarity::Uncommon },
                ],
            },
            DinoSpawnEntry {
                name: "Rex".into(),
                class_name: "Rex_Character_BP_C".into(),
                wild_count: 0,
                max_level: 150,
                diet: "Carnivore".into(),
                rideable: true,
                flyer: false,
                head_mult: 1.0,
                traps: "Large Bear Trap + Gates".into(),
                egg_temp: "32-34 C".into(),
                taming_method: "Knockout".into(),
                zones: vec![
                    SpawnZoneBox { lat_min: 14.0, lon_min: 76.0, lat_max: 24.0, lon_max: 88.0, rarity: SpawnRarity::Common },
                    SpawnZoneBox { lat_min: 20.0, lon_min: 30.0, lat_max: 52.0, lon_max: 72.0, rarity: SpawnRarity::Uncommon },
                ],
            },
            DinoSpawnEntry {
                name: "Pteranodon".into(),
                class_name: "Ptero_Character_BP_C".into(),
                wild_count: 0,
                max_level: 150,
                diet: "Carnivore".into(),
                rideable: true,
                flyer: true,
                head_mult: 1.5,
                traps: "Bola".into(),
                egg_temp: "29-32 C".into(),
                taming_method: "Knockout".into(),
                zones: vec![SpawnZoneBox { lat_min: 60.0, lon_min: 16.0, lat_max: 88.0, lon_max: 86.0, rarity: SpawnRarity::Common }],
            },
            DinoSpawnEntry {
                name: "Giganotosaurus".into(),
                class_name: "Gigant_Character_BP_C".into(),
                wild_count: 0,
                max_level: 150,
                diet: "Carnivore".into(),
                rideable: true,
                flyer: false,
                head_mult: 1.0,
                traps: "Metal Dino Gates + Large Bear Trap".into(),
                egg_temp: "43-44 C".into(),
                taming_method: "Knockout".into(),
                zones: vec![
                    SpawnZoneBox { lat_min: 20.0, lon_min: 20.0, lat_max: 44.0, lon_max: 72.0, rarity: SpawnRarity::VeryRare },
                ],
            },
        ]);
    }

    MapAtlas {
        dinos,
        resources,
        landmarks,
        loaded_from_server: false,
    }
}

// ============================================================================
// Minimal zero-dependency JSON parser for `/api/map/<Map>/atlas.json`
// ============================================================================

#[derive(Clone, Debug)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        if let Self::Obj(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    fn as_str(&self) -> Option<&str> {
        if let Self::Str(s) = self { Some(s) } else { None }
    }

    fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Num(n) => Some(*n as f32),
            Self::Str(s) => s.parse().ok(),
            _ => None,
        }
    }

    fn as_u32(&self) -> Option<u32> {
        self.as_f32().map(|v| v.max(0.0).round() as u32)
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Num(n) => Some(*n != 0.0),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[JsonVal]> {
        if let Self::Arr(a) = self { Some(a) } else { None }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.b.get(self.i).copied()
    }

    fn parse_val(&mut self, depth: u8) -> Option<JsonVal> {
        if depth > 16 {
            return None;
        }
        match self.peek()? {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' => self.eat(b"true").then_some(JsonVal::Bool(true)),
            b'f' => self.eat(b"false").then_some(JsonVal::Bool(false)),
            b'n' => self.eat(b"null").then_some(JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            _ => None,
        }
    }

    fn eat(&mut self, lit: &[u8]) -> bool {
        self.skip_ws();
        if self.b[self.i..].starts_with(lit) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        self.skip_ws();
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.b.get(self.i)?;
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            if let Ok(cp) = u32::from_str_radix(hex, 16) {
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        }
                        other => out.push(other as char),
                    }
                }
                other => out.push(other as char),
            }
        }
        None
    }

    fn parse_num(&mut self) -> Option<f64> {
        self.skip_ws();
        let start = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.i += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok()
    }

    fn parse_arr(&mut self, depth: u8) -> Option<JsonVal> {
        self.i += 1;
        let mut out = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(JsonVal::Arr(out));
        }
        loop {
            out.push(self.parse_val(depth)?);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(JsonVal::Arr(out));
                }
                _ => return None,
            }
        }
    }

    fn parse_obj(&mut self, depth: u8) -> Option<JsonVal> {
        self.i += 1;
        let mut out = Vec::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(JsonVal::Obj(out));
        }
        loop {
            let k = self.parse_str()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.i += 1;
            let v = self.parse_val(depth)?;
            out.push((k, v));
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(JsonVal::Obj(out));
                }
                _ => return None,
            }
        }
    }
}

/// Parses `https://gameservers.noisemakerjon.com/api/map/<Map>/atlas.json`.
/// Supports both server v2 (`species`/`name`, `zones[{x,y,radius,weight,lat_min..lon_max,rarity}]`,
/// `resources[{id,label,name,color,total_nodes,hotspots}]`) and legacy cell-based formats.
pub fn parse_atlas_json(map_name: &str, raw: &str, from_server: bool) -> Option<MapAtlas> {
    let root = Parser::new(raw).parse_val(0)?;
    if root.get("error").is_some() {
        return None;
    }

    let mut gps = GpsConfig::default();
    if let Some(g) = root.get("gps") {
        if let Some(v) = g.get("lon_origin").and_then(JsonVal::as_f32).filter(|v| v.is_finite()) {
            gps.lon_origin = v;
        }
        if let Some(v) = g.get("lat_origin").and_then(JsonVal::as_f32).filter(|v| v.is_finite()) {
            gps.lat_origin = v;
        }
        if let Some(v) = g.get("lon_scale").and_then(JsonVal::as_f32).filter(|v| v.is_finite() && *v > 0.0) {
            gps.lon_scale = v;
        }
        if let Some(v) = g.get("lat_scale").and_then(JsonVal::as_f32).filter(|v| v.is_finite() && *v > 0.0) {
            gps.lat_scale = v;
        }
    }
    let lon_div = (gps.lon_scale * 10.0).max(1.0);
    let lat_div = (gps.lat_scale * 10.0).max(1.0);

    let mut atlas = builtin_fallback_atlas(map_name);
    atlas.loaded_from_server = from_server;
    let mut parsed_any = false;

    if let Some(dinos_arr) = root
        .get("dinos")
        .or_else(|| root.get("creatures"))
        .or_else(|| root.get("species"))
        .and_then(JsonVal::as_arr)
    {
        let mut parsed = Vec::with_capacity(dinos_arr.len());
        for d in dinos_arr {
            let name = d
                .get("name")
                .or_else(|| d.get("species"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let class_name = d
                .get("class")
                .or_else(|| d.get("class_name"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_string();
            let wild_count = d.get("wild_count").or_else(|| d.get("count")).and_then(JsonVal::as_u32).unwrap_or(0);
            let max_level = d.get("max_level").and_then(JsonVal::as_u32).unwrap_or(150);
            let diet = d.get("diet").and_then(JsonVal::as_str).unwrap_or("").to_string();
            let rideable = d.get("rideable").and_then(JsonVal::as_bool).unwrap_or(false);
            let flyer = d.get("flyer").and_then(JsonVal::as_bool).unwrap_or(false);
            let head_mult = d
                .get("head_mult")
                .or_else(|| d.get("headshot_mult"))
                .and_then(JsonVal::as_f32)
                .unwrap_or(1.0);
            let traps = d.get("traps").and_then(JsonVal::as_str).unwrap_or("").to_string();
            let egg_temp = d.get("egg_temp").and_then(JsonVal::as_str).unwrap_or("").to_string();
            let taming_method = d.get("taming_method").and_then(JsonVal::as_str).unwrap_or("").to_string();

            let mut zones = Vec::new();
            if let Some(zarr) = d.get("zones").or_else(|| d.get("spawns")).and_then(JsonVal::as_arr) {
                for z in zarr {
                    let rarity = z
                        .get("rarity")
                        .and_then(JsonVal::as_str)
                        .map(SpawnRarity::parse)
                        .or_else(|| z.get("weight").and_then(JsonVal::as_f32).map(SpawnRarity::from_weight))
                        .unwrap_or(SpawnRarity::Uncommon);
                    let lat_min = z.get("lat_min").or_else(|| z.get("y1")).and_then(JsonVal::as_f32);
                    let lon_min = z.get("lon_min").or_else(|| z.get("x1")).and_then(JsonVal::as_f32);
                    let lat_max = z.get("lat_max").or_else(|| z.get("y2")).and_then(JsonVal::as_f32);
                    let lon_max = z.get("lon_max").or_else(|| z.get("x2")).and_then(JsonVal::as_f32);
                    if let (Some(la1), Some(lo1), Some(la2), Some(lo2)) = (lat_min, lon_min, lat_max, lon_max) {
                        zones.push(SpawnZoneBox {
                            lat_min: la1.min(la2),
                            lon_min: lo1.min(lo2),
                            lat_max: la1.max(la2),
                            lon_max: lo1.max(lo2),
                            rarity,
                        });
                    } else if let (Some(wx), Some(wy)) =
                        (z.get("x").and_then(JsonVal::as_f32), z.get("y").and_then(JsonVal::as_f32))
                    {
                        let (lat_c, lon_c) = gps.world_to_lat_lon(wx, wy);
                        let radius = z.get("radius").and_then(JsonVal::as_f32).unwrap_or(8_000.0);
                        let d_lat = (radius / lat_div).max(0.4);
                        let d_lon = (radius / lon_div).max(0.4);
                        zones.push(SpawnZoneBox {
                            lat_min: (lat_c - d_lat).clamp(0.0, 100.0),
                            lon_min: (lon_c - d_lon).clamp(0.0, 100.0),
                            lat_max: (lat_c + d_lat).clamp(0.0, 100.0),
                            lon_max: (lon_c + d_lon).clamp(0.0, 100.0),
                            rarity,
                        });
                    }
                }
            }
            parsed.push(DinoSpawnEntry {
                name,
                class_name,
                wild_count,
                max_level,
                diet,
                rideable,
                flyer,
                head_mult,
                traps,
                egg_temp,
                taming_method,
                zones,
            });
        }
        if !parsed.is_empty() {
            atlas.dinos = parsed;
            parsed_any = true;
        }
    }

    if let Some(res_arr) = root.get("resources").and_then(JsonVal::as_arr) {
        let mut parsed = Vec::with_capacity(res_arr.len());
        for r in res_arr {
            let name = r
                .get("name")
                .or_else(|| r.get("label"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let id = r
                .get("id")
                .and_then(JsonVal::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| name.to_ascii_lowercase());
            let color_hex = r
                .get("color")
                .or_else(|| r.get("color_hex"))
                .and_then(JsonVal::as_str)
                .unwrap_or_else(|| default_resource_color_hex(&id))
                .trim_start_matches('#')
                .to_string();

            let mut hotspots = Vec::new();
            if let Some(harr) = r.get("hotspots").and_then(JsonVal::as_arr) {
                let min_div = lon_div.min(lat_div);
                for h in harr {
                    let coords = if let (Some(la), Some(lo)) =
                        (h.get("lat").and_then(JsonVal::as_f32), h.get("lon").and_then(JsonVal::as_f32))
                    {
                        Some((la, lo))
                    } else if let (Some(wx), Some(wy)) =
                        (h.get("x").and_then(JsonVal::as_f32), h.get("y").and_then(JsonVal::as_f32))
                    {
                        Some(gps.world_to_lat_lon(wx, wy))
                    } else {
                        None
                    };
                    if let Some((lat, lon)) = coords {
                        let count = h.get("count").and_then(JsonVal::as_u32).unwrap_or(1).max(1);
                        let radius_deg = h
                            .get("radius")
                            .and_then(JsonVal::as_f32)
                            .map(|rad| (rad / min_div).clamp(0.15, 4.0))
                            .unwrap_or(0.4);
                        hotspots.push(ResourceHotspot {
                            lat: lat.clamp(0.0, 100.0),
                            lon: lon.clamp(0.0, 100.0),
                            count,
                            radius_deg,
                        });
                    }
                }
            }

            let mut cells = Vec::new();
            if let Some(carr) = r.get("cells").and_then(JsonVal::as_arr) {
                for c in carr {
                    if let Some(triple) = c.as_arr() {
                        if triple.len() >= 2 {
                            let lat2 = triple[0].as_u32().unwrap_or(0).min(200) as u16;
                            let lon2 = triple[1].as_u32().unwrap_or(0).min(200) as u16;
                            let dens = triple.get(2).and_then(JsonVal::as_u32).unwrap_or(1).min(255) as u16;
                            cells.push([lat2, lon2, dens]);
                        }
                    }
                }
            }

            let total_nodes = r.get("total_nodes").and_then(JsonVal::as_u32).unwrap_or_else(|| {
                if !hotspots.is_empty() {
                    hotspots.iter().map(|h| h.count).sum()
                } else {
                    cells.iter().map(|c| c[2] as u32).sum()
                }
            });
            parsed.push(ResourceLayer { id, name, color_hex, total_nodes, hotspots, cells });
        }
        if !parsed.is_empty() {
            atlas.resources = parsed;
            parsed_any = true;
        }
    }

    if let Some(lm_arr) = root.get("landmarks").and_then(JsonVal::as_arr) {
        let mut parsed = Vec::with_capacity(lm_arr.len());
        for l in lm_arr {
            let name = l.get("name").and_then(JsonVal::as_str).unwrap_or("").trim().to_string();
            let lat = l.get("lat").and_then(JsonVal::as_f32);
            let lon = l.get("lon").and_then(JsonVal::as_f32);
            let kind = match l.get("kind").and_then(JsonVal::as_str).unwrap_or("cave").to_ascii_lowercase().as_str() {
                "obelisk" => LandmarkKind::Obelisk,
                _ => LandmarkKind::Cave,
            };
            let color_hex = l
                .get("color")
                .and_then(JsonVal::as_str)
                .unwrap_or(if kind == LandmarkKind::Obelisk { "5DA9E9" } else { "D9A05B" })
                .trim_start_matches('#')
                .to_string();
            if let (false, Some(la), Some(lo)) = (name.is_empty(), lat, lon) {
                parsed.push(LandmarkPin { kind, name, lat: la, lon: lo, color_hex });
            }
        }
        if !parsed.is_empty() {
            atlas.landmarks = parsed;
            parsed_any = true;
        }
    }

    if !parsed_any {
        return None;
    }
    Some(atlas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_atlas_json_dinos_resources_landmarks() {
        let json = r##"{
            "dinos": [
                {
                    "name": "Argentavis",
                    "class": "Argent_Character_BP_C",
                    "wild_count": 42,
                    "max_level": 150,
                    "diet": "Carnivore",
                    "rideable": true,
                    "flyer": true,
                    "head_mult": 1.0,
                    "traps": "3 Dino Gates",
                    "egg_temp": "12-13.5 C",
                    "taming_method": "Knockout",
                    "zones": [
                        {"lat_min": 20.0, "lon_min": 25.0, "lat_max": 35.0, "lon_max": 45.0, "rarity": "common"},
                        {"lat_min": 50.0, "lon_min": 60.0, "lat_max": 58.0, "lon_max": 70.0, "rarity": "very_rare"}
                    ]
                },
                {
                    "name": "Ankylosaurus",
                    "class": "Ankylo_Character_BP_C",
                    "wild_count": 18,
                    "max_level": 145,
                    "diet": "Herbivore",
                    "rideable": true,
                    "flyer": false,
                    "zones": []
                }
            ],
            "resources": [
                {"id": "metal", "name": "Metal", "color": "#C9A25B", "cells": [[76, 84, 5], [82, 114, 4]]}
            ],
            "landmarks": [
                {"kind": "obelisk", "name": "Red Obelisk", "lat": 79.8, "lon": 17.4, "color": "D85555"},
                {"kind": "cave", "name": "Central Cave", "lat": 41.5, "lon": 46.9}
            ]
        }"##;

        let atlas = parse_atlas_json("TheIsland", json, true).expect("valid atlas");
        assert!(atlas.loaded_from_server);
        assert_eq!(atlas.dinos.len(), 2);
        assert_eq!(atlas.dinos[0].name, "Argentavis");
        assert_eq!(atlas.dinos[0].wild_count, 42);
        assert_eq!(atlas.dinos[0].zones.len(), 2);
        assert_eq!(atlas.dinos[0].zones[1].rarity, SpawnRarity::VeryRare);
        assert_eq!(atlas.resources.len(), 1);
        assert_eq!(atlas.resources[0].cells, vec![[76, 84, 5], [82, 114, 4]]);
        assert_eq!(atlas.landmarks.len(), 2);
        assert_eq!(atlas.landmarks[0].kind, LandmarkKind::Obelisk);
        assert_eq!(atlas.landmarks[1].kind, LandmarkKind::Cave);

        let hits = atlas.search_dinos("arg");
        assert_eq!(hits, vec![0]);
        let all_a = atlas.search_dinos("a");
        // Both start with 'A'; Argentavis has higher wild_count (42 > 18) so comes first.
        assert_eq!(all_a, vec![0, 1]);
        assert_eq!(atlas.search_resources("met"), vec![0]);
    }

    #[test]
    fn builtin_fallback_populates_the_island_offline() {
        let a = builtin_fallback_atlas("TheIsland");
        assert!(!a.loaded_from_server);
        assert!(a.landmarks.iter().any(|l| l.kind == LandmarkKind::Obelisk));
        assert!(a.landmarks.iter().any(|l| l.kind == LandmarkKind::Cave));
        assert!(!a.resources.is_empty());
        assert!(!a.dinos.is_empty());
    }

    #[test]
    fn parses_server_v2_atlas_json_with_species_world_zones_and_hotspots() {
        let server_v2 = r##"{
            "version": 2,
            "generated_at": 1796601600,
            "gps": {"lon_origin": -400000.0, "lat_origin": -400000.0, "lon_scale": 800.0, "lat_scale": 800.0},
            "dinos": [
                {
                    "species": "Rex",
                    "class_name": "Rex_Character_BP_C",
                    "wild_count": 37,
                    "max_level": 150,
                    "diet": "carnivore",
                    "rideable": true,
                    "flyer": false,
                    "zones": [
                        {"x": 0.0, "y": -80000.0, "z": 500.0, "radius": 16000.0, "weight": 0.25, "count": 4},
                        {"x": 80000.0, "y": 80000.0, "z": 200.0, "radius": 8000.0, "weight": 0.01, "count": 1}
                    ]
                }
            ],
            "resources": [
                {
                    "id": "rich_metal",
                    "label": "Rich Metal",
                    "total_nodes": 1482,
                    "hotspots": [
                        {"x": 40000.0, "y": -60000.0, "z": 12000.0, "count": 42, "radius": 4000.0},
                        {"x": -40000.0, "y": -40000.0, "z": 9000.0, "lat": 45.0, "lon": 45.0, "count": 18, "radius": 3200.0}
                    ]
                }
            ]
        }"##;
        let atlas = parse_atlas_json("TheIsland", server_v2, true).expect("server v2 atlas must parse");
        assert!(atlas.loaded_from_server);
        assert_eq!(atlas.dinos.len(), 1);
        assert_eq!(atlas.dinos[0].name, "Rex");
        assert_eq!(atlas.dinos[0].wild_count, 37);
        assert_eq!(atlas.dinos[0].zones.len(), 2);
        // Zone 0: x=0 -> lon=50, y=-80000 -> lat=40, radius=16000 -> +-2 deg, weight=0.25 -> Common
        let z0 = &atlas.dinos[0].zones[0];
        assert_eq!(z0.rarity, SpawnRarity::Common);
        assert!((z0.lat_min - 38.0).abs() < 1e-2 && (z0.lat_max - 42.0).abs() < 1e-2);
        assert!((z0.lon_min - 48.0).abs() < 1e-2 && (z0.lon_max - 52.0).abs() < 1e-2);
        assert_eq!(atlas.dinos[0].zones[1].rarity, SpawnRarity::VeryRare);

        assert_eq!(atlas.resources.len(), 1);
        let r0 = &atlas.resources[0];
        assert_eq!(r0.id, "rich_metal");
        assert_eq!(r0.name, "Rich Metal");
        assert_eq!(r0.color_hex, "E0B44C");
        assert_eq!(r0.total_nodes, 1482);
        assert_eq!(r0.hotspots.len(), 2);
        assert!((r0.hotspots[0].lat - 42.5).abs() < 1e-2 && (r0.hotspots[0].lon - 55.0).abs() < 1e-2);
        assert_eq!(r0.hotspots[0].count, 42);
        assert!((r0.hotspots[1].lat - 45.0).abs() < 1e-2 && (r0.hotspots[1].lon - 45.0).abs() < 1e-2);

        // Error payloads (e.g. HTTP 401 JSON) must return None so retry cooldown triggers.
        assert!(parse_atlas_json("TheIsland", r#"{"error":"sign in first"}"#, true).is_none());

        // Retry cooldown policy allows retrying after cooldown if previous attempt did not load.
        let t0 = Instant::now();
        assert!(should_start_fetch(false, false, None, t0));
        assert!(!should_start_fetch(false, true, Some(t0), t0 + Duration::from_secs(60)));
        assert!(!should_start_fetch(false, false, Some(t0), t0 + Duration::from_secs(5)));
        assert!(should_start_fetch(false, false, Some(t0), t0 + FETCH_RETRY_COOLDOWN));
        assert!(!should_start_fetch(true, false, Some(t0), t0 + FETCH_RETRY_COOLDOWN));
    }
}
