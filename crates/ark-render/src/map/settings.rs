//! Persistent typed settings for pings, minimap, full map, HUD widgets, and independent
//! minimap vs full-map layer filters, stored atomically in `<exe_dir>/ark-map-settings.json`.

use crate::hud::esp::ClientPlayerMode;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const SETTINGS_FILE: &str = "ark-map-settings.json";

/// Win32 virtual-key constants used for configurable defaults.
pub const VK_MBUTTON: i32 = 0x04;
pub const VK_XBUTTON1: i32 = 0x05;
pub const VK_XBUTTON2: i32 = 0x06;
pub const VK_TAB: i32 = 0x09;
pub const VK_OEM_PLUS: i32 = 0xBB; // '=' / '+'
pub const VK_OEM_MINUS: i32 = 0xBD; // '-'
pub const VK_OEM_4: i32 = 0xDB; // '['
pub const VK_OEM_6: i32 = 0xDD; // ']'

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinimapShape {
    Square,
    Circle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinimapAnchor {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapImageryMode {
    Stylized,
    Terrain,
}

/// Independent layer visibility filter used separately for Minimap and Full Map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerFilter {
    pub players: bool,
    pub tribe: bool,
    pub tames: bool,
    pub beds: bool,
    pub pings: bool,
    pub waypoints: bool,
    pub drawings: bool,
    pub obelisks: bool,
    pub caves: bool,
    pub spawns: bool,
}

impl LayerFilter {
    /// Clean, uncluttered defaults for the compact minimap.
    pub const fn default_minimap() -> Self {
        Self {
            players: true,
            tribe: true,
            tames: false,
            beds: false,
            pings: true,
            waypoints: true,
            drawings: true,
            obelisks: true,
            caves: false,
            spawns: false,
        }
    }

    /// Rich defaults for the transparent full map.
    pub const fn default_fullmap() -> Self {
        Self {
            players: true,
            tribe: true,
            tames: true,
            beds: true,
            pings: true,
            waypoints: true,
            drawings: true,
            obelisks: true,
            caves: true,
            spawns: true,
        }
    }

    pub fn layer_names() -> [&'static str; 10] {
        [
            "Players",
            "Tribe",
            "Tames",
            "Beds",
            "Pings",
            "Waypoints",
            "Drawings",
            "Obelisks",
            "Caves",
            "Spawns",
        ]
    }

    pub fn get(&self, idx: usize) -> bool {
        match idx {
            0 => self.players,
            1 => self.tribe,
            2 => self.tames,
            3 => self.beds,
            4 => self.pings,
            5 => self.waypoints,
            6 => self.drawings,
            7 => self.obelisks,
            8 => self.caves,
            9 => self.spawns,
            _ => false,
        }
    }

    pub fn toggle(&mut self, idx: usize) {
        match idx {
            0 => self.players = !self.players,
            1 => self.tribe = !self.tribe,
            2 => self.tames = !self.tames,
            3 => self.beds = !self.beds,
            4 => self.pings = !self.pings,
            5 => self.waypoints = !self.waypoints,
            6 => self.drawings = !self.drawings,
            7 => self.obelisks = !self.obelisks,
            8 => self.caves = !self.caves,
            9 => self.spawns = !self.spawns,
            _ => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PingSettings {
    pub enabled: bool,
    pub key_vk: i32,
    pub color_hex: String,
    pub duration_s: u32,
    pub scale: f32,
    pub show_offscreen_edge: bool,
}

impl Default for PingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            key_vk: VK_MBUTTON,
            color_hex: "FFB020".into(),
            duration_s: 20,
            scale: 1.0,
            show_offscreen_edge: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MinimapSettings {
    pub enabled: bool,
    pub size_px: f32,
    pub opacity: f32,
    pub zoom: f32,
    pub shape: MinimapShape,
    pub anchor: MinimapAnchor,
    pub heading_up: bool,
    pub imagery: MapImageryMode,
    pub margin_px: f32,
}

impl Default for MinimapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            size_px: 210.0,
            opacity: 0.90,
            zoom: 3.0,
            shape: MinimapShape::Square,
            anchor: MinimapAnchor::TopRight,
            heading_up: false,
            imagery: MapImageryMode::Stylized,
            margin_px: 14.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FullMapSettings {
    /// Suppresses ARK's raise-hand paper map when pressing `M` and opens our transparent map.
    pub enabled: bool,
    pub screen_fraction: f32,
    pub opacity: f32,
    pub open_interactive: bool,
    pub imagery: MapImageryMode,
    pub zoom_in_vk: i32,
    pub zoom_out_vk: i32,
    pub alt_zoom_in_vk: i32,
    pub alt_zoom_out_vk: i32,
    pub interactive_toggle_vk: i32,
}

impl Default for FullMapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            screen_fraction: 0.68,
            opacity: 0.84,
            open_interactive: true,
            imagery: MapImageryMode::Stylized,
            zoom_in_vk: VK_OEM_6,     // ']'
            zoom_out_vk: VK_OEM_4,    // '['
            alt_zoom_in_vk: VK_OEM_PLUS,  // '='
            alt_zoom_out_vk: VK_OEM_MINUS, // '-'
            interactive_toggle_vk: VK_TAB,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WidgetSettings {
    pub show_coords: bool,
    pub show_clock: bool,
    pub show_biome: bool,
    pub show_temp: bool,
    pub use_fahrenheit: bool,
    pub show_quick_buttons: bool,
}

impl Default for WidgetSettings {
    fn default() -> Self {
        Self {
            show_coords: true,
            show_clock: true,
            show_biome: true,
            show_temp: true,
            use_fahrenheit: false,
            show_quick_buttons: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapSettings {
    pub version: u32,
    pub ping: PingSettings,
    pub minimap: MinimapSettings,
    pub fullmap: FullMapSettings,
    pub widgets: WidgetSettings,
    pub minimap_layers: LayerFilter,
    pub fullmap_layers: LayerFilter,
    pub player_overlay_mode: ClientPlayerMode,
}

impl Default for MapSettings {
    fn default() -> Self {
        Self {
            version: 1,
            ping: PingSettings::default(),
            minimap: MinimapSettings::default(),
            fullmap: FullMapSettings::default(),
            widgets: WidgetSettings::default(),
            minimap_layers: LayerFilter::default_minimap(),
            fullmap_layers: LayerFilter::default_fullmap(),
            player_overlay_mode: ClientPlayerMode::MapAndEsp,
        }
    }
}

/// Human-readable label for a Win32 virtual key code.
pub fn vk_label(vk: i32) -> String {
    match vk {
        VK_MBUTTON => "MMB".into(),
        VK_XBUTTON1 => "Mouse4".into(),
        VK_XBUTTON2 => "Mouse5".into(),
        VK_TAB => "Tab".into(),
        VK_OEM_4 => "[".into(),
        VK_OEM_6 => "]".into(),
        VK_OEM_MINUS => "-".into(),
        VK_OEM_PLUS => "=".into(),
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        other => format!("VK{other}"),
    }
}

/// Cycles common ping keybinds in the compact settings drawer.
pub fn next_ping_vk(cur: i32) -> i32 {
    const RING: [i32; 6] = [VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2, b'V' as i32, b'G' as i32, b'Z' as i32];
    let i = RING.iter().position(|&k| k == cur).map_or(0, |p| (p + 1) % RING.len());
    RING[i]
}

/// Cycles clean non-neon ping/drawing accent colors.
pub fn next_accent_hex(cur: &str) -> &'static str {
    const COLORS: [&str; 6] = ["FFB020", "3DA66B", "4C94D6", "D95848", "E8EEF5", "C084FC"];
    let i = COLORS
        .iter()
        .position(|c| c.eq_ignore_ascii_case(cur.trim_start_matches('#')))
        .map_or(0, |p| (p + 1) % COLORS.len());
    COLORS[i]
}

impl MapSettings {
    pub fn to_json(&self) -> String {
        let shape = match self.minimap.shape {
            MinimapShape::Square => "square",
            MinimapShape::Circle => "circle",
        };
        let anchor = match self.minimap.anchor {
            MinimapAnchor::TopRight => "top_right",
            MinimapAnchor::TopLeft => "top_left",
            MinimapAnchor::BottomRight => "bottom_right",
            MinimapAnchor::BottomLeft => "bottom_left",
        };
        let mm_img = match self.minimap.imagery {
            MapImageryMode::Stylized => "stylized",
            MapImageryMode::Terrain => "terrain",
        };
        let fm_img = match self.fullmap.imagery {
            MapImageryMode::Stylized => "stylized",
            MapImageryMode::Terrain => "terrain",
        };
        format!(
            concat!(
                "{{\n",
                "  \"version\": {},\n",
                "  \"ping_enabled\": {},\n",
                "  \"ping_key_vk\": {},\n",
                "  \"ping_color_hex\": \"{}\",\n",
                "  \"ping_duration_s\": {},\n",
                "  \"ping_scale\": {:.2},\n",
                "  \"ping_offscreen_edge\": {},\n",
                "  \"minimap_enabled\": {},\n",
                "  \"minimap_size_px\": {:.1},\n",
                "  \"minimap_opacity\": {:.2},\n",
                "  \"minimap_zoom\": {:.2},\n",
                "  \"minimap_shape\": \"{}\",\n",
                "  \"minimap_anchor\": \"{}\",\n",
                "  \"minimap_heading_up\": {},\n",
                "  \"minimap_imagery\": \"{}\",\n",
                "  \"minimap_margin_px\": {:.1},\n",
                "  \"fullmap_enabled\": {},\n",
                "  \"fullmap_screen_fraction\": {:.2},\n",
                "  \"fullmap_opacity\": {:.2},\n",
                "  \"fullmap_open_interactive\": {},\n",
                "  \"fullmap_imagery\": \"{}\",\n",
                "  \"fullmap_zoom_in_vk\": {},\n",
                "  \"fullmap_zoom_out_vk\": {},\n",
                "  \"fullmap_alt_zoom_in_vk\": {},\n",
                "  \"fullmap_alt_zoom_out_vk\": {},\n",
                "  \"fullmap_interactive_toggle_vk\": {},\n",
                "  \"widget_coords\": {},\n",
                "  \"widget_clock\": {},\n",
                "  \"widget_biome\": {},\n",
                "  \"widget_temp\": {},\n",
                "  \"widget_fahrenheit\": {},\n",
                "  \"widget_quick_buttons\": {},\n",
                "  \"minimap_layers\": {},\n",
                "  \"fullmap_layers\": {},\n",
                "  \"player_overlay_mode\": \"{}\"\n",
                "}}\n"
            ),
            self.version,
            self.ping.enabled,
            self.ping.key_vk,
            ark_loader_abi::shared::json_escape(&self.ping.color_hex),
            self.ping.duration_s,
            self.ping.scale,
            self.ping.show_offscreen_edge,
            self.minimap.enabled,
            self.minimap.size_px,
            self.minimap.opacity,
            self.minimap.zoom,
            shape,
            anchor,
            self.minimap.heading_up,
            mm_img,
            self.minimap.margin_px,
            self.fullmap.enabled,
            self.fullmap.screen_fraction,
            self.fullmap.opacity,
            self.fullmap.open_interactive,
            fm_img,
            self.fullmap.zoom_in_vk,
            self.fullmap.zoom_out_vk,
            self.fullmap.alt_zoom_in_vk,
            self.fullmap.alt_zoom_out_vk,
            self.fullmap.interactive_toggle_vk,
            self.widgets.show_coords,
            self.widgets.show_clock,
            self.widgets.show_biome,
            self.widgets.show_temp,
            self.widgets.use_fahrenheit,
            self.widgets.show_quick_buttons,
            layer_to_json(&self.minimap_layers),
            layer_to_json(&self.fullmap_layers),
            self.player_overlay_mode.wire(),
        )
    }

    pub fn from_json(raw: &str) -> Self {
        let mut s = Self::default();
        if let Some(v) = find_bool(raw, "ping_enabled") { s.ping.enabled = v; }
        if let Some(v) = find_i32(raw, "ping_key_vk") { s.ping.key_vk = v; }
        if let Some(v) = find_str(raw, "ping_color_hex") {
            let clean = v.trim().trim_start_matches('#');
            if clean.len() == 6 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
                s.ping.color_hex = clean.to_ascii_uppercase();
            }
        }
        if let Some(v) = find_u32(raw, "ping_duration_s") { s.ping.duration_s = v.clamp(5, 60); }
        if let Some(v) = find_f32(raw, "ping_scale") { s.ping.scale = v.clamp(0.6, 2.0); }
        if let Some(v) = find_bool(raw, "ping_offscreen_edge") { s.ping.show_offscreen_edge = v; }

        if let Some(v) = find_bool(raw, "minimap_enabled") { s.minimap.enabled = v; }
        if let Some(v) = find_f32(raw, "minimap_size_px") { s.minimap.size_px = v.clamp(140.0, 380.0); }
        if let Some(v) = find_f32(raw, "minimap_opacity") { s.minimap.opacity = v.clamp(0.25, 1.0); }
        if let Some(v) = find_f32(raw, "minimap_zoom") { s.minimap.zoom = v.clamp(1.0, 12.0); }
        if let Some(v) = find_str(raw, "minimap_shape") {
            s.minimap.shape = if v == "circle" { MinimapShape::Circle } else { MinimapShape::Square };
        }
        if let Some(v) = find_str(raw, "minimap_anchor") {
            s.minimap.anchor = match v.as_str() {
                "top_left" => MinimapAnchor::TopLeft,
                "bottom_right" => MinimapAnchor::BottomRight,
                "bottom_left" => MinimapAnchor::BottomLeft,
                _ => MinimapAnchor::TopRight,
            };
        }
        if let Some(v) = find_bool(raw, "minimap_heading_up") { s.minimap.heading_up = v; }
        if let Some(v) = find_str(raw, "minimap_imagery") {
            s.minimap.imagery = if v == "terrain" { MapImageryMode::Terrain } else { MapImageryMode::Stylized };
        }
        if let Some(v) = find_f32(raw, "minimap_margin_px") { s.minimap.margin_px = v.clamp(4.0, 80.0); }

        if let Some(v) = find_bool(raw, "fullmap_enabled") { s.fullmap.enabled = v; }
        if let Some(v) = find_f32(raw, "fullmap_screen_fraction") { s.fullmap.screen_fraction = v.clamp(0.45, 0.92); }
        if let Some(v) = find_f32(raw, "fullmap_opacity") { s.fullmap.opacity = v.clamp(0.25, 1.0); }
        if let Some(v) = find_bool(raw, "fullmap_open_interactive") { s.fullmap.open_interactive = v; }
        if let Some(v) = find_str(raw, "fullmap_imagery") {
            s.fullmap.imagery = if v == "terrain" { MapImageryMode::Terrain } else { MapImageryMode::Stylized };
        }
        if let Some(v) = find_i32(raw, "fullmap_zoom_in_vk") { s.fullmap.zoom_in_vk = v; }
        if let Some(v) = find_i32(raw, "fullmap_zoom_out_vk") { s.fullmap.zoom_out_vk = v; }
        if let Some(v) = find_i32(raw, "fullmap_alt_zoom_in_vk") { s.fullmap.alt_zoom_in_vk = v; }
        if let Some(v) = find_i32(raw, "fullmap_alt_zoom_out_vk") { s.fullmap.alt_zoom_out_vk = v; }
        if let Some(v) = find_i32(raw, "fullmap_interactive_toggle_vk") { s.fullmap.interactive_toggle_vk = v; }

        if let Some(v) = find_bool(raw, "widget_coords") { s.widgets.show_coords = v; }
        if let Some(v) = find_bool(raw, "widget_clock") { s.widgets.show_clock = v; }
        if let Some(v) = find_bool(raw, "widget_biome") { s.widgets.show_biome = v; }
        if let Some(v) = find_bool(raw, "widget_temp") { s.widgets.show_temp = v; }
        if let Some(v) = find_bool(raw, "widget_fahrenheit") { s.widgets.use_fahrenheit = v; }
        if let Some(v) = find_bool(raw, "widget_quick_buttons") { s.widgets.show_quick_buttons = v; }

        if let Some(obj) = find_object(raw, "minimap_layers") {
            s.minimap_layers = layer_from_json(obj, LayerFilter::default_minimap());
        }
        if let Some(obj) = find_object(raw, "fullmap_layers") {
            s.fullmap_layers = layer_from_json(obj, LayerFilter::default_fullmap());
        }
        if let Some(v) = find_str(raw, "player_overlay_mode") {
            s.player_overlay_mode = ClientPlayerMode::parse(&v);
        }
        s
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|raw| Self::from_json(&raw)).unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, self.to_json())?;
        std::fs::rename(&tmp, path)
    }
}

fn layer_to_json(l: &LayerFilter) -> String {
    format!(
        "{{\"players\":{},\"tribe\":{},\"tames\":{},\"beds\":{},\"pings\":{},\"waypoints\":{},\"drawings\":{},\"obelisks\":{},\"caves\":{},\"spawns\":{}}}",
        l.players, l.tribe, l.tames, l.beds, l.pings, l.waypoints, l.drawings, l.obelisks, l.caves, l.spawns
    )
}

fn layer_from_json(obj: &str, mut d: LayerFilter) -> LayerFilter {
    if let Some(v) = find_bool(obj, "players") { d.players = v; }
    if let Some(v) = find_bool(obj, "tribe") { d.tribe = v; }
    if let Some(v) = find_bool(obj, "tames") { d.tames = v; }
    if let Some(v) = find_bool(obj, "beds") { d.beds = v; }
    if let Some(v) = find_bool(obj, "pings") { d.pings = v; }
    if let Some(v) = find_bool(obj, "waypoints") { d.waypoints = v; }
    if let Some(v) = find_bool(obj, "drawings") { d.drawings = v; }
    if let Some(v) = find_bool(obj, "obelisks") { d.obelisks = v; }
    if let Some(v) = find_bool(obj, "caves") { d.caves = v; }
    if let Some(v) = find_bool(obj, "spawns") { d.spawns = v; }
    d
}

fn after_key<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let pos = s.find(&needle)?;
    let rest = &s[pos + needle.len()..];
    let colon = rest.find(':')?;
    Some(rest[colon + 1..].trim_start())
}

fn find_bool(s: &str, key: &str) -> Option<bool> {
    let v = after_key(s, key)?;
    if v.starts_with("true") {
        Some(true)
    } else if v.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn find_i32(s: &str, key: &str) -> Option<i32> {
    let v = after_key(s, key)?;
    let tok: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
    tok.parse().ok()
}

fn find_u32(s: &str, key: &str) -> Option<u32> {
    let v = after_key(s, key)?;
    let tok: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
    tok.parse().ok()
}

fn find_f32(s: &str, key: &str) -> Option<f32> {
    let v = after_key(s, key)?;
    let tok: String = v
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+'))
        .collect();
    tok.parse().ok()
}

fn find_str(s: &str, key: &str) -> Option<String> {
    let v = after_key(s, key)?;
    if !v.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for ch in v[1..].chars() {
        if esc {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn find_object<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let v = after_key(s, key)?;
    if !v.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in v.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&v[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

static SETTINGS: OnceLock<Mutex<MapSettings>> = OnceLock::new();

fn settings_path() -> PathBuf {
    crate::exe_dir().join(SETTINGS_FILE)
}

fn store() -> &'static Mutex<MapSettings> {
    SETTINGS.get_or_init(|| Mutex::new(MapSettings::load_from(&settings_path())))
}

pub fn snapshot() -> MapSettings {
    store().lock().map(|g| g.clone()).unwrap_or_default()
}

/// Mutates settings in memory and persists atomically to `<exe_dir>/ark-map-settings.json`.
pub fn update(f: impl FnOnce(&mut MapSettings)) {
    if let Ok(mut g) = store().lock() {
        f(&mut g);
        let _ = g.save_to(&settings_path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_json_roundtrip_preserves_all_fields_and_separate_layers() {
        let mut s = MapSettings::default();
        s.ping.key_vk = VK_XBUTTON1;
        s.ping.color_hex = "3DA66B".into();
        s.ping.duration_s = 35;
        s.ping.scale = 1.25;
        s.minimap.size_px = 230.0;
        s.minimap.shape = MinimapShape::Circle;
        s.minimap.heading_up = true;
        s.minimap.imagery = MapImageryMode::Terrain;
        s.fullmap.opacity = 0.72;
        s.fullmap.open_interactive = false;
        s.widgets.use_fahrenheit = true;
        // Independent minimap vs full-map filters!
        s.minimap_layers.caves = false;
        s.minimap_layers.tames = false;
        s.fullmap_layers.caves = true;
        s.fullmap_layers.tames = true;
        s.fullmap_layers.spawns = true;
        s.minimap_layers.spawns = false;

        let dir = std::env::temp_dir().join(format!("ark-map-settings-test-{}", std::process::id()));
        let path = dir.join("ark-map-settings.json");
        s.save_to(&path).unwrap();
        let loaded = MapSettings::load_from(&path);
        assert_eq!(loaded, s);
        assert!(!loaded.minimap_layers.caves && loaded.fullmap_layers.caves);
        assert!(!loaded.minimap_layers.spawns && loaded.fullmap_layers.spawns);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layer_filter_defaults_keep_minimap_clean_and_fullmap_complete() {
        let mm = LayerFilter::default_minimap();
        let fm = LayerFilter::default_fullmap();
        assert!(mm.pings && mm.waypoints && mm.tribe && !mm.caves && !mm.tames && !mm.spawns);
        assert!(fm.pings && fm.waypoints && fm.tribe && fm.caves && fm.tames && fm.spawns && fm.beds);
    }
}
