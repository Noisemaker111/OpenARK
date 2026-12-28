//! Persistent typed settings for pings, minimap, full map, HUD widgets, and independent
//! minimap vs full-map layer filters, stored atomically in `<exe_dir>/ark-map-settings.json`.

use crate::hud::esp::ClientPlayerMode;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const SETTINGS_FILE: &str = "ark-map-settings.json";
pub const SETTINGS_INI_FILE: &str = "ark-map-settings.ini";
pub const SETTINGS_VERSION: u32 = 3;

pub const MINIMAP_MIN_SIZE: f32 = 140.0;
pub const MINIMAP_MAX_SIZE: f32 = 420.0;
pub const MINIMAP_DEFAULT_SIZE: f32 = 210.0;
pub const MINIMAP_HUD_LINE_H: f32 = 24.0;

pub const FPS_CAP_MIN: u32 = 30;
pub const FPS_CAP_MAX: u32 = 360;
/// Slider fraction `[0.0, 0.95]` maps linearly across `30..=360` FPS; `[0.975, 1.0]` snaps to `Unlimited (0)`.
pub const FPS_SLIDER_CAP_MAX_FRAC: f32 = 0.95;
pub const FPS_SLIDER_UNLIMITED_THRESHOLD: f32 = 0.975;
pub const FPS_CAP_PRESETS: [(u32, &str); 6] = [
    (60, "60"),
    (120, "120"),
    (144, "144"),
    (165, "165"),
    (240, "240"),
    (0, "Unl"),
];

/// Clamps an explicit FPS cap (`0` = Unlimited, otherwise `30..=360`).
#[inline]
pub fn sanitize_fps_cap(v: u32) -> u32 {
    if v == 0 {
        0
    } else {
        v.clamp(FPS_CAP_MIN, FPS_CAP_MAX)
    }
}

/// Converts `fps_cap` (`None` = Default, `Some(0)` = Unlimited, `Some(30..=360)`) into normalized
/// slider fraction `0.0..=1.0`, with `Unlimited`/`Default` at the top right (`1.0`).
#[inline]
pub fn fps_cap_to_slider_frac(cap: Option<u32>) -> f32 {
    match cap.map(sanitize_fps_cap) {
        None | Some(0) => 1.0,
        Some(v) => {
            let span = (FPS_CAP_MAX - FPS_CAP_MIN) as f32;
            (((v - FPS_CAP_MIN) as f32 / span) * FPS_SLIDER_CAP_MAX_FRAC).clamp(0.0, FPS_SLIDER_CAP_MAX_FRAC)
        }
    }
}

/// Converts a slider pixel fraction `0.0..=1.0` back into an explicit FPS cap (`0` = Unlimited,
/// or `30..=360` in 1 FPS steps so standard refresh rates like `144` and `165` round-trip exactly).
#[inline]
pub fn slider_frac_to_fps_cap(frac: f32) -> u32 {
    let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 1.0 };
    if f >= FPS_SLIDER_UNLIMITED_THRESHOLD {
        return 0;
    }
    let u = (f / FPS_SLIDER_CAP_MAX_FRAC).clamp(0.0, 1.0);
    let span = (FPS_CAP_MAX - FPS_CAP_MIN) as f32;
    (FPS_CAP_MIN + (u * span).round() as u32).clamp(FPS_CAP_MIN, FPS_CAP_MAX)
}

/// Plain-English live value readout shown next to "Frame Rate Cap".
pub fn fps_cap_label(cap: Option<u32>) -> String {
    match cap.map(sanitize_fps_cap) {
        None => "Default".into(),
        Some(0) => "Unlimited".into(),
        Some(v) => format!("{v} FPS"),
    }
}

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

impl MinimapAnchor {
    pub const fn default_fracs(self) -> (f32, f32) {
        match self {
            Self::TopRight => (1.0, 0.0),
            Self::TopLeft => (0.0, 0.0),
            Self::BottomRight => (1.0, 1.0),
            Self::BottomLeft => (0.0, 1.0),
        }
    }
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
    pub death_bags: bool,
    pub drawings: bool,
    pub obelisks: bool,
    pub caves: bool,
    pub spawns: bool,
    pub resources: bool,
    pub show_regions: bool,
    pub show_grid: bool,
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
            death_bags: true,
            drawings: true,
            obelisks: true,
            caves: false,
            spawns: false,
            resources: true,
            show_regions: false,
            show_grid: false,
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
            death_bags: true,
            drawings: true,
            obelisks: true,
            caves: true,
            spawns: true,
            resources: true,
            show_regions: true,
            show_grid: true,
        }
    }

    pub fn layer_names() -> [&'static str; 14] {
        [
            "Friends / Players",
            "Tribe",
            "Tames",
            "Beds",
            "Pings",
            "Waypoints",
            "Death Bags",
            "Drawings",
            "Obelisks",
            "Caves",
            "Dino Heatmap",
            "Resources",
            "Regions",
            "Grid",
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
            6 => self.death_bags,
            7 => self.drawings,
            8 => self.obelisks,
            9 => self.caves,
            10 => self.spawns,
            11 => self.resources,
            12 => self.show_regions,
            13 => self.show_grid,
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
            6 => self.death_bags = !self.death_bags,
            7 => self.drawings = !self.drawings,
            8 => self.obelisks = !self.obelisks,
            9 => self.caves = !self.caves,
            10 => self.spawns = !self.spawns,
            11 => self.resources = !self.resources,
            12 => self.show_regions = !self.show_regions,
            13 => self.show_grid = !self.show_grid,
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
    /// Normalized `0.0..=1.0` horizontal anchor fraction within the clamped viewport travel box.
    pub x_frac: f32,
    /// Normalized `0.0..=1.0` vertical anchor fraction within the clamped viewport travel box.
    pub y_frac: f32,
    pub heading_up: bool,
    pub imagery: MapImageryMode,
    pub margin_px: f32,
    pub show_edge_pins: bool,
    pub show_player_names: bool,
}

impl Default for MinimapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            size_px: MINIMAP_DEFAULT_SIZE,
            opacity: 1.0,
            zoom: 3.0,
            shape: MinimapShape::Square,
            anchor: MinimapAnchor::TopRight,
            x_frac: 1.0,
            y_frac: 0.0,
            heading_up: false,
            imagery: MapImageryMode::Stylized,
            margin_px: 14.0,
            show_edge_pins: true,
            show_player_names: true,
        }
    }
}

impl MinimapSettings {
    /// Resets minimap position and size back to the default top-right `210 px` layout.
    pub fn reset_layout(&mut self) {
        self.size_px = MINIMAP_DEFAULT_SIZE;
        self.anchor = MinimapAnchor::TopRight;
        self.x_frac = 1.0;
        self.y_frac = 0.0;
        self.margin_px = 14.0;
    }
}

/// Computes the clamped screen-space `(x, y, size)` minimap rectangle for any viewport so the
/// minimap and its HUD telemetry line beneath it can never be pushed off-screen.
pub fn minimap_bounds_for_viewport(
    screen_w: f32,
    screen_h: f32,
    size_px: f32,
    margin_px: f32,
    x_frac: f32,
    y_frac: f32,
) -> (f32, f32, f32) {
    let margin = margin_px.clamp(4.0, 64.0);
    let max_fit = (screen_w - 2.0 * margin)
        .min(screen_h - MINIMAP_HUD_LINE_H - 2.0 * margin)
        .max(MINIMAP_MIN_SIZE);
    let size = size_px.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE).min(max_fit);
    let min_x = margin;
    let max_x = (screen_w - size - margin).max(min_x);
    let min_y = margin;
    let max_y = (screen_h - size - MINIMAP_HUD_LINE_H - margin).max(min_y);
    let x = (min_x + x_frac.clamp(0.0, 1.0) * (max_x - min_x)).clamp(min_x, max_x);
    let y = (min_y + y_frac.clamp(0.0, 1.0) * (max_y - min_y)).clamp(min_y, max_y);
    (x, y, size)
}

/// Clamps a raw dragged/resized minimap top-left `(raw_x, raw_y)` into the viewport travel bounds
/// `(margin..screen_w - size - margin, margin..screen_h - size - hud_line_h - margin)` and
/// returns `(clamped_x, clamped_y, x_frac, y_frac)`.
pub fn clamp_minimap_pos_to_fracs(
    screen_w: f32,
    screen_h: f32,
    size_px: f32,
    margin_px: f32,
    raw_x: f32,
    raw_y: f32,
) -> (f32, f32, f32, f32) {
    let margin = margin_px.clamp(4.0, 64.0);
    let max_fit = (screen_w - 2.0 * margin)
        .min(screen_h - MINIMAP_HUD_LINE_H - 2.0 * margin)
        .max(MINIMAP_MIN_SIZE);
    let size = size_px.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE).min(max_fit);
    let min_x = margin;
    let max_x = (screen_w - size - margin).max(min_x);
    let min_y = margin;
    let max_y = (screen_h - size - MINIMAP_HUD_LINE_H - margin).max(min_y);
    let cx = raw_x.clamp(min_x, max_x);
    let cy = raw_y.clamp(min_y, max_y);
    let fx = if max_x > min_x { ((cx - min_x) / (max_x - min_x)).clamp(0.0, 1.0) } else { 0.0 };
    let fy = if max_y > min_y { ((cy - min_y) / (max_y - min_y)).clamp(0.0, 1.0) } else { 0.0 };
    (cx, cy, fx, fy)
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
            screen_fraction: 0.74,
            opacity: 1.0,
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
    /// Durable in-game frame rate cap: `None` = untouched (leave game default alone),
    /// `Some(0)` = explicit Unlimited (`t.MaxFPS 0`), `Some(30..=360)` = explicit cap.
    pub fps_cap: Option<u32>,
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
            version: SETTINGS_VERSION,
            fps_cap: None,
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
        let fps_cap_json = match self.fps_cap.map(sanitize_fps_cap) {
            Some(v) => v.to_string(),
            None => "null".to_string(),
        };
        format!(
            concat!(
                "{{\n",
                "  \"version\": {},\n",
                "  \"fps_cap\": {},\n",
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
                "  \"minimap_x\": {:.4},\n",
                "  \"minimap_y\": {:.4},\n",
                "  \"minimap_heading_up\": {},\n",
                "  \"minimap_imagery\": \"{}\",\n",
                "  \"minimap_margin_px\": {:.1},\n",
                "  \"minimap_show_edge_pins\": {},\n",
                "  \"minimap_show_player_names\": {},\n",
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
            fps_cap_json,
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
            self.minimap.x_frac.clamp(0.0, 1.0),
            self.minimap.y_frac.clamp(0.0, 1.0),
            self.minimap.heading_up,
            mm_img,
            self.minimap.margin_px,
            self.minimap.show_edge_pins,
            self.minimap.show_player_names,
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
        let loaded_version = find_u32(raw, "version").unwrap_or(1);
        if let Some(v) = find_u32(raw, "fps_cap") {
            s.fps_cap = Some(sanitize_fps_cap(v));
        }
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
        if let Some(v) = find_f32(raw, "minimap_size_px") {
            s.minimap.size_px = v.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
        }
        if let Some(v) = find_f32(raw, "minimap_opacity") { s.minimap.opacity = v.clamp(0.25, 1.0); }
        if let Some(v) = find_f32(raw, "minimap_zoom") { s.minimap.zoom = v.clamp(1.0, 12.0); }
        if let Some(v) = find_str(raw, "minimap_shape") {
            s.minimap.shape = if v.eq_ignore_ascii_case("circle") {
                MinimapShape::Circle
            } else {
                MinimapShape::Square
            };
        }
        if let Some(v) = find_str(raw, "minimap_anchor") {
            s.minimap.anchor = match v.as_str() {
                "top_left" => MinimapAnchor::TopLeft,
                "bottom_right" => MinimapAnchor::BottomRight,
                "bottom_left" => MinimapAnchor::BottomLeft,
                _ => MinimapAnchor::TopRight,
            };
            let (fx, fy) = s.minimap.anchor.default_fracs();
            s.minimap.x_frac = fx;
            s.minimap.y_frac = fy;
        }
        if let Some(v) = find_f32(raw, "minimap_x") {
            if v.is_finite() {
                s.minimap.x_frac = v.clamp(0.0, 1.0);
            }
        }
        if let Some(v) = find_f32(raw, "minimap_y") {
            if v.is_finite() {
                s.minimap.y_frac = v.clamp(0.0, 1.0);
            }
        }
        if let Some(v) = find_bool(raw, "minimap_heading_up") { s.minimap.heading_up = v; }
        if let Some(v) = find_str(raw, "minimap_imagery") {
            s.minimap.imagery = if v == "stylized" { MapImageryMode::Stylized } else { MapImageryMode::Terrain };
        }
        if let Some(v) = find_f32(raw, "minimap_margin_px") { s.minimap.margin_px = v.clamp(4.0, 80.0); }
        if let Some(v) = find_bool(raw, "minimap_show_edge_pins") { s.minimap.show_edge_pins = v; }
        if let Some(v) = find_bool(raw, "minimap_show_player_names") { s.minimap.show_player_names = v; }

        if let Some(v) = find_bool(raw, "fullmap_enabled") { s.fullmap.enabled = v; }
        if let Some(v) = find_f32(raw, "fullmap_screen_fraction") { s.fullmap.screen_fraction = v.clamp(0.45, 0.92); }
        if let Some(v) = find_f32(raw, "fullmap_opacity") { s.fullmap.opacity = v.clamp(0.25, 1.0); }
        if let Some(v) = find_bool(raw, "fullmap_open_interactive") { s.fullmap.open_interactive = v; }
        if let Some(v) = find_str(raw, "fullmap_imagery") {
            s.fullmap.imagery = if v == "stylized" { MapImageryMode::Stylized } else { MapImageryMode::Terrain };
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
        // v1 -> v2 auto-migration: in v1, clicking the top bar's "Players: Map + ESP" button once
        // cycled directly into `player_overlay_mode: "off"`, which silently wiped friends off both
        // the minimap and full map even when `minimap_layers.players` / `fullmap_layers.players`
        // were enabled. Auto-heal stale v1 files back to `MapAndEsp` and upgrade schema to v2.
        if loaded_version < 2
            && s.player_overlay_mode == ClientPlayerMode::Off
            && (s.minimap_layers.players || s.fullmap_layers.players)
        {
            s.player_overlay_mode = ClientPlayerMode::MapAndEsp;
        }
        // Before v3 the map was glass over a photographed map. Paper needs ARK's drawn map and full
        // strength ink; what the player picks from here on is kept.
        if loaded_version < 3 {
            let (minimap, fullmap) = (MinimapSettings::default(), FullMapSettings::default());
            (s.minimap.imagery, s.minimap.opacity) = (minimap.imagery, minimap.opacity);
            (s.fullmap.imagery, s.fullmap.opacity, s.fullmap.screen_fraction) = (fullmap.imagery, fullmap.opacity, fullmap.screen_fraction);
        }
        s.version = SETTINGS_VERSION;
        s
    }

    #[allow(dead_code)]
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|raw| Self::from_json(&raw)).unwrap_or_default()
    }

    /// Applies minimap keys (`minimap_shape`, `minimap_size`, `minimap_x`, `minimap_y`) from
    /// `ark-map-settings.ini`, ignoring `#`/`;` comments and `[Section]` headers.
    pub fn apply_ini(&mut self, raw: &str) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || trimmed.starts_with(';')
                || trimmed.starts_with('[')
            {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.split(['#', ';']).next().unwrap_or("").trim();
            if key.eq_ignore_ascii_case("minimap_shape") {
                if val.eq_ignore_ascii_case("circle") {
                    self.minimap.shape = MinimapShape::Circle;
                } else if val.eq_ignore_ascii_case("square") {
                    self.minimap.shape = MinimapShape::Square;
                }
            } else if key.eq_ignore_ascii_case("minimap_size") {
                if let Ok(n) = val.parse::<f32>() {
                    if n.is_finite() {
                        self.minimap.size_px = n.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                    }
                }
            } else if key.eq_ignore_ascii_case("minimap_x") {
                if let Ok(n) = val.parse::<f32>() {
                    if n.is_finite() {
                        self.minimap.x_frac = n.clamp(0.0, 1.0);
                    }
                }
            } else if key.eq_ignore_ascii_case("minimap_y") {
                if let Ok(n) = val.parse::<f32>() {
                    if n.is_finite() {
                        self.minimap.y_frac = n.clamp(0.0, 1.0);
                    }
                }
            } else if key.eq_ignore_ascii_case("minimap_zoom") {
                if let Ok(n) = val.parse::<f32>() {
                    if n.is_finite() {
                        self.minimap.zoom = n.clamp(1.0, 12.0);
                    }
                }
            } else if key.eq_ignore_ascii_case("minimap_show_edge_pins") {
                if let Some(b) = parse_ini_bool(val) {
                    self.minimap.show_edge_pins = b;
                }
            } else if key.eq_ignore_ascii_case("minimap_show_player_names") {
                if let Some(b) = parse_ini_bool(val) {
                    self.minimap.show_player_names = b;
                }
            } else if key.eq_ignore_ascii_case("fps_cap") {
                if val.eq_ignore_ascii_case("unlimited") || val.eq_ignore_ascii_case("unl") {
                    self.fps_cap = Some(0);
                } else if val.eq_ignore_ascii_case("default") || val.eq_ignore_ascii_case("none") {
                    self.fps_cap = None;
                } else if let Ok(n) = val.parse::<u32>() {
                    self.fps_cap = Some(sanitize_fps_cap(n));
                }
            }
        }
    }

    /// Merges the minimap layout & display keys (`minimap_shape`, `minimap_size`, `minimap_x`,
    /// `minimap_y`, `minimap_zoom`, `minimap_show_edge_pins`, `minimap_show_player_names`) into an
    /// existing `ark-map-settings.ini` string, preserving comments and user keys like `map_ui`.
    pub fn merge_into_ini(&self, existing: Option<&str>) -> String {
        let shape_str = match self.minimap.shape {
            MinimapShape::Square => "square",
            MinimapShape::Circle => "circle",
        };
        let size_line = format!("minimap_size = {:.1}", self.minimap.size_px.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE));
        let shape_line = format!("minimap_shape = {shape_str}");
        let x_line = format!("minimap_x = {:.4}", self.minimap.x_frac.clamp(0.0, 1.0));
        let y_line = format!("minimap_y = {:.4}", self.minimap.y_frac.clamp(0.0, 1.0));
        let zoom_line = format!("minimap_zoom = {:.2}", self.minimap.zoom.clamp(1.0, 12.0));
        let edge_line = format!("minimap_show_edge_pins = {}", self.minimap.show_edge_pins);
        let names_line = format!("minimap_show_player_names = {}", self.minimap.show_player_names);

        let mut seen = [false; 7];
        let mut out_lines: Vec<String> = Vec::new();
        if let Some(raw) = existing {
            for line in raw.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty()
                    && !trimmed.starts_with('#')
                    && !trimmed.starts_with(';')
                    && !trimmed.starts_with('[')
                {
                    if let Some((k, _)) = trimmed.split_once('=') {
                        let key = k.trim();
                        if key.eq_ignore_ascii_case("minimap_shape") {
                            if !seen[0] {
                                out_lines.push(shape_line.clone());
                                seen[0] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_size") {
                            if !seen[1] {
                                out_lines.push(size_line.clone());
                                seen[1] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_x") {
                            if !seen[2] {
                                out_lines.push(x_line.clone());
                                seen[2] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_y") {
                            if !seen[3] {
                                out_lines.push(y_line.clone());
                                seen[3] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_zoom") {
                            if !seen[4] {
                                out_lines.push(zoom_line.clone());
                                seen[4] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_show_edge_pins") {
                            if !seen[5] {
                                out_lines.push(edge_line.clone());
                                seen[5] = true;
                            }
                            continue;
                        } else if key.eq_ignore_ascii_case("minimap_show_player_names") {
                            if !seen[6] {
                                out_lines.push(names_line.clone());
                                seen[6] = true;
                            }
                            continue;
                        }
                    }
                }
                out_lines.push(line.to_string());
            }
        }
        if !seen[0] {
            out_lines.push(shape_line);
        }
        if !seen[1] {
            out_lines.push(size_line);
        }
        if !seen[2] {
            out_lines.push(x_line);
        }
        if !seen[3] {
            out_lines.push(y_line);
        }
        if !seen[4] {
            out_lines.push(zoom_line);
        }
        if !seen[5] {
            out_lines.push(edge_line);
        }
        if !seen[6] {
            out_lines.push(names_line);
        }
        let mut out = out_lines.join("\n");
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out
    }

    /// Loads `ark-map-settings.json` first and overlays `ark-map-settings.ini` on top, returning
    /// `(settings, migrated)` where `migrated` is `true` when an older `< SETTINGS_VERSION` JSON
    /// file was loaded and should be persisted at `SETTINGS_VERSION`.
    pub fn load_with_ini_migrated(json_path: &Path, ini_path: &Path) -> (Self, bool) {
        let mut migrated = false;
        let mut s = match std::fs::read_to_string(json_path) {
            Ok(raw) => {
                let loaded_version = find_u32(&raw, "version").unwrap_or(1);
                let parsed = Self::from_json(&raw);
                if loaded_version < SETTINGS_VERSION {
                    migrated = true;
                }
                parsed
            }
            Err(_) => Self::default(),
        };
        if let Ok(raw_ini) = std::fs::read_to_string(ini_path) {
            s.apply_ini(&raw_ini);
        }
        (s, migrated)
    }

    /// Loads `ark-map-settings.json` first and overlays `ark-map-settings.ini` on top so manual
    /// INI edits and saved minimap layout/shape always take effect cleanly.
    #[allow(dead_code)]
    pub fn load_with_ini(json_path: &Path, ini_path: &Path) -> Self {
        Self::load_with_ini_migrated(json_path, ini_path).0
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, self.to_json())?;
        atomic_replace_file(&tmp, path)
    }

    /// Atomically persists minimap shape, size, and normalized position to `ark-map-settings.ini`,
    /// preserving any existing lines such as `map_ui = 0|1` or user comments.
    pub fn save_ini_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let existing = std::fs::read_to_string(path).ok();
        let merged = self.merge_into_ini(existing.as_deref());
        let tmp = path.with_extension(format!("ini.tmp.{}", std::process::id()));
        std::fs::write(&tmp, merged)?;
        atomic_replace_file(&tmp, path)
    }
}

/// Replaces `dst` with `tmp` atomically on Windows (using `MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` so overwriting an existing file never
/// fails with `AlreadyExists` / transient sharing error).
fn atomic_replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
        }
        let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        if unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(tmp);
        return Err(err);
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dst)
    }
}

fn parse_ini_bool(val: &str) -> Option<bool> {
    if val.eq_ignore_ascii_case("true") || val == "1" || val.eq_ignore_ascii_case("on") || val.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if val.eq_ignore_ascii_case("false") || val == "0" || val.eq_ignore_ascii_case("off") || val.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

fn layer_to_json(l: &LayerFilter) -> String {
    format!(
        "{{\"players\":{},\"tribe\":{},\"tames\":{},\"beds\":{},\"pings\":{},\"waypoints\":{},\"death_bags\":{},\"drawings\":{},\"obelisks\":{},\"caves\":{},\"spawns\":{},\"resources\":{},\"show_regions\":{},\"show_grid\":{}}}",
        l.players,
        l.tribe,
        l.tames,
        l.beds,
        l.pings,
        l.waypoints,
        l.death_bags,
        l.drawings,
        l.obelisks,
        l.caves,
        l.spawns,
        l.resources,
        l.show_regions,
        l.show_grid,
    )
}

fn layer_from_json(obj: &str, mut d: LayerFilter) -> LayerFilter {
    if let Some(v) = find_bool(obj, "players") { d.players = v; }
    if let Some(v) = find_bool(obj, "tribe") { d.tribe = v; }
    if let Some(v) = find_bool(obj, "tames") { d.tames = v; }
    if let Some(v) = find_bool(obj, "beds") { d.beds = v; }
    if let Some(v) = find_bool(obj, "pings") { d.pings = v; }
    if let Some(v) = find_bool(obj, "waypoints") { d.waypoints = v; }
    if let Some(v) = find_bool(obj, "death_bags") { d.death_bags = v; }
    if let Some(v) = find_bool(obj, "drawings") { d.drawings = v; }
    if let Some(v) = find_bool(obj, "obelisks") { d.obelisks = v; }
    if let Some(v) = find_bool(obj, "caves") { d.caves = v; }
    if let Some(v) = find_bool(obj, "spawns") { d.spawns = v; }
    if let Some(v) = find_bool(obj, "resources") { d.resources = v; }
    if let Some(v) = find_bool(obj, "show_regions").or_else(|| find_bool(obj, "regions")) {
        d.show_regions = v;
    }
    if let Some(v) = find_bool(obj, "show_grid").or_else(|| find_bool(obj, "grid")) {
        d.show_grid = v;
    }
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

fn settings_ini_path() -> PathBuf {
    crate::exe_dir().join(SETTINGS_INI_FILE)
}

fn store() -> &'static Mutex<MapSettings> {
    SETTINGS.get_or_init(|| {
        let json_path = settings_path();
        let ini_path = settings_ini_path();
        let (cfg, migrated) = MapSettings::load_with_ini_migrated(&json_path, &ini_path);
        if migrated && cfg.save_to(&json_path).is_ok() {
            crate::log(&format!(
                "map: migrated ark-map-settings.json to v{} (player_overlay_mode={})",
                cfg.version,
                cfg.player_overlay_mode.wire()
            ));
        }
        Mutex::new(cfg)
    })
}

pub fn snapshot() -> MapSettings {
    store().lock().map(|g| g.clone()).unwrap_or_default()
}

/// Updates settings in memory without touching disk (used for smooth 144Hz minimap/slider drag).
pub fn set_in_memory(cfg: MapSettings) {
    let fps_changed = if let Ok(mut g) = store().lock() {
        let changed = g.fps_cap != cfg.fps_cap;
        *g = cfg;
        changed
    } else {
        false
    };
    if fps_changed {
        crate::graphics::notify_fps_cap_changed(false);
    }
}

/// Replaces settings in memory and persists atomically to both `ark-map-settings.json` and
/// `ark-map-settings.ini`.
pub fn save_all(cfg: MapSettings) {
    let fps_changed = if let Ok(mut g) = store().lock() {
        let changed = g.fps_cap != cfg.fps_cap || cfg.fps_cap.is_some();
        *g = cfg.clone();
        changed
    } else {
        false
    };
    if fps_changed {
        crate::graphics::notify_fps_cap_changed(true);
    }
    let _ = cfg.save_to(&settings_path());
    let _ = cfg.save_ini_to(&settings_ini_path());
}

/// Mutates settings in memory and persists atomically to `<exe_dir>/ark-map-settings.json`
/// and `<exe_dir>/ark-map-settings.ini`.
pub fn update(f: impl FnOnce(&mut MapSettings)) {
    let (snap, fps_changed) = if let Ok(mut g) = store().lock() {
        let prev = g.fps_cap;
        f(&mut g);
        let changed = g.fps_cap != prev;
        (Some(g.clone()), changed)
    } else {
        (None, false)
    };
    if fps_changed {
        crate::graphics::notify_fps_cap_changed(true);
    }
    if let Some(cfg) = snap {
        let _ = cfg.save_to(&settings_path());
        let _ = cfg.save_ini_to(&settings_ini_path());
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
        s.minimap.zoom = 4.5;
        s.minimap.shape = MinimapShape::Circle;
        s.minimap.heading_up = true;
        s.minimap.imagery = MapImageryMode::Terrain;
        s.minimap.show_edge_pins = false;
        s.minimap.show_player_names = false;
        s.fullmap.opacity = 0.72;
        s.fullmap.open_interactive = false;
        s.widgets.use_fahrenheit = true;
        // Independent minimap vs full-map filters!
        s.minimap_layers.caves = false;
        s.minimap_layers.tames = false;
        s.minimap_layers.death_bags = false;
        s.minimap_layers.resources = false;
        s.minimap_layers.show_regions = true;
        s.minimap_layers.show_grid = true;
        s.fullmap_layers.caves = true;
        s.fullmap_layers.tames = true;
        s.fullmap_layers.death_bags = true;
        s.fullmap_layers.spawns = true;
        s.fullmap_layers.resources = true;
        s.fullmap_layers.show_regions = false;
        s.fullmap_layers.show_grid = false;
        s.minimap_layers.spawns = false;

        let dir = std::env::temp_dir().join(format!("ark-map-settings-test-{}", std::process::id()));
        let path = dir.join("ark-map-settings.json");
        s.save_to(&path).unwrap();
        // Second save overwrites existing file atomically on Windows too.
        s.save_to(&path).unwrap();
        let loaded = MapSettings::load_from(&path);
        assert_eq!(loaded, s);
        assert!(!loaded.minimap.show_edge_pins && !loaded.minimap.show_player_names);
        assert!(!loaded.minimap_layers.death_bags && loaded.fullmap_layers.death_bags);
        assert!(!loaded.minimap_layers.resources && loaded.fullmap_layers.resources);
        assert!(!loaded.minimap_layers.caves && loaded.fullmap_layers.caves);
        assert!(!loaded.minimap_layers.spawns && loaded.fullmap_layers.spawns);
        assert!(loaded.minimap_layers.show_regions && !loaded.fullmap_layers.show_regions);
        assert!(loaded.minimap_layers.show_grid && !loaded.fullmap_layers.show_grid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layer_filter_defaults_keep_minimap_clean_and_fullmap_complete() {
        assert_eq!(LayerFilter::layer_names().len(), 14);
        let mm = LayerFilter::default_minimap();
        let fm = LayerFilter::default_fullmap();
        assert!(mm.pings && mm.waypoints && mm.death_bags && mm.resources && mm.tribe && !mm.caves && !mm.tames && !mm.spawns);
        assert!(!mm.show_regions && !mm.show_grid);
        assert!(fm.pings && fm.waypoints && fm.death_bags && fm.resources && fm.tribe && fm.caves && fm.tames && fm.spawns && fm.beds);
        assert!(fm.show_regions && fm.show_grid);

        let def = MapSettings::default();
        assert_eq!(def.fullmap.imagery, MapImageryMode::Stylized);
        assert_eq!(def.minimap.imagery, MapImageryMode::Stylized);
        assert!(def.minimap.show_edge_pins && def.minimap.show_player_names);

        let mut toggled = LayerFilter::default_fullmap();
        assert!(toggled.get(6) && toggled.get(11) && toggled.get(12) && toggled.get(13));
        toggled.toggle(6);
        toggled.toggle(11);
        toggled.toggle(12);
        toggled.toggle(13);
        assert!(!toggled.death_bags && !toggled.resources && !toggled.show_regions && !toggled.show_grid);
    }

    #[test]
    fn legacy_settings_json_without_new_fields_defaults_to_enabled() {
        let legacy = r#"{
            "version": 1,
            "minimap_enabled": true,
            "minimap_zoom": 2.5,
            "minimap_layers": {"players": true, "tribe": true, "waypoints": false},
            "fullmap_layers": {"players": true, "spawns": false}
        }"#;
        let loaded = MapSettings::from_json(legacy);
        assert!(loaded.minimap.show_edge_pins, "missing minimap_show_edge_pins must default true");
        assert!(loaded.minimap.show_player_names, "missing minimap_show_player_names must default true");
        assert!((loaded.minimap.zoom - 2.5).abs() < 1e-3);
        assert!(loaded.minimap_layers.death_bags && loaded.minimap_layers.resources);
        assert!(!loaded.minimap_layers.waypoints);
        assert!(loaded.fullmap_layers.death_bags && loaded.fullmap_layers.resources);
        assert!(!loaded.fullmap_layers.spawns);
    }

    #[test]
    fn minimap_ini_roundtrip_preserves_shape_size_position_and_existing_map_ui_key() {
        let dir = std::env::temp_dir().join(format!("ark-map-ini-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let json_path = dir.join("ark-map-settings.json");
        let ini_path = dir.join("ark-map-settings.ini");

        // Pre-populate INI with user comment and explicit `map_ui = 1` line.
        std::fs::write(&ini_path, "# User override\nmap_ui = 1\n").unwrap();

        let mut s = MapSettings::default();
        s.minimap.shape = MinimapShape::Circle;
        s.minimap.size_px = 312.5;
        s.minimap.x_frac = 0.2750;
        s.minimap.y_frac = 0.6125;
        s.minimap.zoom = 5.5;
        s.minimap.show_edge_pins = false;
        s.minimap.show_player_names = false;
        s.save_to(&json_path).unwrap();
        s.save_ini_to(&ini_path).unwrap();

        let raw_ini = std::fs::read_to_string(&ini_path).unwrap();
        assert!(raw_ini.contains("# User override"));
        assert!(raw_ini.contains("map_ui = 1"));
        assert!(raw_ini.contains("minimap_shape = circle"));
        assert!(raw_ini.contains("minimap_size = 312.5"));
        assert!(raw_ini.contains("minimap_x = 0.2750"));
        assert!(raw_ini.contains("minimap_y = 0.6125"));
        assert!(raw_ini.contains("minimap_zoom = 5.50"));
        assert!(raw_ini.contains("minimap_show_edge_pins = false"));
        assert!(raw_ini.contains("minimap_show_player_names = false"));

        // Reload via INI only (no JSON) to prove INI round-trips all minimap fields cleanly.
        let loaded = MapSettings::load_with_ini(&dir.join("missing.json"), &ini_path);
        assert_eq!(loaded.minimap.shape, MinimapShape::Circle);
        assert!((loaded.minimap.size_px - 312.5).abs() < 0.05);
        assert!((loaded.minimap.x_frac - 0.2750).abs() < 1e-3);
        assert!((loaded.minimap.y_frac - 0.6125).abs() < 1e-3);
        assert!((loaded.minimap.zoom - 5.5).abs() < 1e-2);
        assert!(!loaded.minimap.show_edge_pins);
        assert!(!loaded.minimap.show_player_names);

        // Size & position clamping in INI parser
        let mut clamped = MapSettings::default();
        clamped.apply_ini("minimap_shape = square\nminimap_size = 999\nminimap_x = -2.0\nminimap_y = 5.0\n");
        assert_eq!(clamped.minimap.shape, MinimapShape::Square);
        assert!((clamped.minimap.size_px - MINIMAP_MAX_SIZE).abs() < 1e-3);
        assert!((clamped.minimap.x_frac - 0.0).abs() < 1e-5);
        assert!((clamped.minimap.y_frac - 1.0).abs() < 1e-5);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimap_viewport_clamping_never_loses_minimap_offscreen() {
        let (x, y, size) = minimap_bounds_for_viewport(1920.0, 1080.0, 210.0, 14.0, 1.0, 0.0);
        assert!((size - 210.0).abs() < 1e-3);
        assert!((x - (1920.0 - 210.0 - 14.0)).abs() < 1e-3);
        assert!((y - 14.0).abs() < 1e-3);

        // Extreme negative / positive drag coordinates stay cleanly clamped inside viewport + HUD line.
        let (cx0, cy0, fx0, fy0) = clamp_minimap_pos_to_fracs(1920.0, 1080.0, 420.0, 14.0, -500.0, -900.0);
        assert!((cx0 - 14.0).abs() < 1e-3 && (cy0 - 14.0).abs() < 1e-3);
        assert!((fx0 - 0.0).abs() < 1e-5 && (fy0 - 0.0).abs() < 1e-5);

        let (cx1, cy1, fx1, fy1) = clamp_minimap_pos_to_fracs(1920.0, 1080.0, 420.0, 14.0, 9999.0, 9999.0);
        assert!((cx1 - (1920.0 - 420.0 - 14.0)).abs() < 1e-3);
        assert!((cy1 - (1080.0 - 420.0 - MINIMAP_HUD_LINE_H - 14.0)).abs() < 1e-3);
        assert!((fx1 - 1.0).abs() < 1e-5 && (fy1 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn v1_off_trap_migrates_to_v2_esp_while_explicit_v2_map_is_preserved() {
        // Stale v1 JSON with `player_overlay_mode: "off"` while `players: true` auto-heals to v2 `MapAndEsp`.
        let stale_v1 = r#"{
            "version": 1,
            "minimap_layers": {"players":true,"tribe":true},
            "fullmap_layers": {"players":true,"tribe":true},
            "player_overlay_mode": "off"
        }"#;
        let healed = MapSettings::from_json(stale_v1);
        assert_eq!(healed.version, SETTINGS_VERSION);
        assert_eq!(healed.player_overlay_mode, ClientPlayerMode::MapAndEsp);

        // Disk migration helper flags `migrated = true` for v1 and `false` once saved as v2.
        let dir = std::env::temp_dir().join(format!("ark-map-v2-migrate-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let json_path = dir.join("ark-map-settings.json");
        let ini_path = dir.join("ark-map-settings.ini");
        std::fs::write(&json_path, stale_v1).unwrap();

        let (loaded, migrated) = MapSettings::load_with_ini_migrated(&json_path, &ini_path);
        assert!(migrated);
        assert_eq!(loaded.version, SETTINGS_VERSION);
        assert_eq!(loaded.player_overlay_mode, ClientPlayerMode::MapAndEsp);

        loaded.save_to(&json_path).unwrap();
        let (reloaded, migrated_again) = MapSettings::load_with_ini_migrated(&json_path, &ini_path);
        assert!(!migrated_again);
        assert_eq!(reloaded.version, SETTINGS_VERSION);
        assert_eq!(reloaded.player_overlay_mode, ClientPlayerMode::MapAndEsp);
        let _ = std::fs::remove_dir_all(&dir);

        // Explicit v2 `"map"` (3D ESP off, map pins on) is preserved verbatim!
        let explicit_v2_map = r#"{
            "version": 2,
            "minimap_layers": {"players":true,"tribe":true},
            "fullmap_layers": {"players":true,"tribe":true},
            "player_overlay_mode": "map"
        }"#;
        let kept = MapSettings::from_json(explicit_v2_map);
        assert_eq!(kept.version, SETTINGS_VERSION);
        assert_eq!(kept.player_overlay_mode, ClientPlayerMode::MapOnly);

        // The glass map's picture and strength go to the paper map's once, and are then the player's.
        let glass = r#"{"version": 2, "minimap_opacity": 0.90, "minimap_imagery": "terrain", "fullmap_screen_fraction": 0.68, "fullmap_opacity": 0.84, "fullmap_imagery": "terrain"}"#;
        let paper = MapSettings::from_json(glass);
        assert_eq!((paper.fullmap.imagery, paper.fullmap.opacity), (MapImageryMode::Stylized, 1.0));
        assert_eq!((paper.minimap.imagery, paper.minimap.opacity), (MapImageryMode::Stylized, 1.0));
        let chosen = MapSettings::from_json(&glass.replace("\"version\": 2", "\"version\": 3"));
        assert_eq!((chosen.fullmap.imagery, chosen.fullmap.opacity), (MapImageryMode::Terrain, 0.84));

        // v1 with both minimap and fullmap `players: false` keeps `Off`.
        let v1_both_false = r#"{
            "version": 1,
            "minimap_layers": {"players":false,"tribe":false},
            "fullmap_layers": {"players":false,"tribe":false},
            "player_overlay_mode": "off"
        }"#;
        let kept_off = MapSettings::from_json(v1_both_false);
        assert_eq!(kept_off.version, SETTINGS_VERSION);
        assert_eq!(kept_off.player_overlay_mode, ClientPlayerMode::Off);
    }

    #[test]
    fn fps_cap_json_roundtrip_legacy_compat_and_clamping() {
        // Default untouched state is `None` and serializes as `"fps_cap": null`.
        let def = MapSettings::default();
        assert_eq!(def.fps_cap, None);
        let def_json = def.to_json();
        assert!(def_json.contains("\"fps_cap\": null"));
        assert_eq!(MapSettings::from_json(&def_json).fps_cap, None);

        // Legacy JSON without `"fps_cap"` field stays `None` (never unexpectedly uncapping).
        let legacy = r#"{"version": 2, "minimap_enabled": true}"#;
        assert_eq!(MapSettings::from_json(legacy).fps_cap, None);

        // Explicit cap `144` round-trips cleanly.
        let mut s144 = MapSettings::default();
        s144.fps_cap = Some(144);
        let j144 = s144.to_json();
        assert!(j144.contains("\"fps_cap\": 144"));
        assert_eq!(MapSettings::from_json(&j144).fps_cap, Some(144));

        // Explicit Unlimited (`0`) round-trips cleanly and stays distinct from `None`.
        let mut s0 = MapSettings::default();
        s0.fps_cap = Some(0);
        let j0 = s0.to_json();
        assert!(j0.contains("\"fps_cap\": 0"));
        assert_eq!(MapSettings::from_json(&j0).fps_cap, Some(0));

        // Out-of-range caps clamp to `30..=360`; `0` remains Unlimited.
        assert_eq!(MapSettings::from_json(r#"{"fps_cap": 10}"#).fps_cap, Some(FPS_CAP_MIN));
        assert_eq!(MapSettings::from_json(r#"{"fps_cap": 29}"#).fps_cap, Some(FPS_CAP_MIN));
        assert_eq!(MapSettings::from_json(r#"{"fps_cap": 30}"#).fps_cap, Some(30));
        assert_eq!(MapSettings::from_json(r#"{"fps_cap": 999}"#).fps_cap, Some(FPS_CAP_MAX));
        assert_eq!(MapSettings::from_json(r#"{"fps_cap": 0}"#).fps_cap, Some(0));

        // Optional INI override supports numeric, `unlimited`, and `default`.
        let mut ini = MapSettings::default();
        ini.apply_ini("fps_cap = 165\n");
        assert_eq!(ini.fps_cap, Some(165));
        ini.apply_ini("fps_cap = unlimited\n");
        assert_eq!(ini.fps_cap, Some(0));
        ini.apply_ini("fps_cap = default\n");
        assert_eq!(ini.fps_cap, None);
    }

    #[test]
    fn fps_cap_slider_fraction_roundtrips_every_value_and_unlimited() {
        // Every integer cap in `30..=360` round-trips exactly through slider fraction!
        for cap in FPS_CAP_MIN..=FPS_CAP_MAX {
            let frac = fps_cap_to_slider_frac(Some(cap));
            assert!((0.0..=FPS_SLIDER_CAP_MAX_FRAC + 1e-6).contains(&frac), "cap={cap} frac={frac}");
            assert_eq!(slider_frac_to_fps_cap(frac), cap, "roundtrip failed for cap={cap}");
        }
        // Explicit Unlimited (`0`) and Default (`None`) sit at 1.0 and decode to Unlimited (`0`).
        assert!((fps_cap_to_slider_frac(Some(0)) - 1.0).abs() < 1e-6);
        assert!((fps_cap_to_slider_frac(None) - 1.0).abs() < 1e-6);
        assert_eq!(slider_frac_to_fps_cap(1.0), 0);
        assert_eq!(slider_frac_to_fps_cap(FPS_SLIDER_UNLIMITED_THRESHOLD), 0);
        // Out-of-bounds / NaN fractions clamp safely.
        assert_eq!(slider_frac_to_fps_cap(-0.5), FPS_CAP_MIN);
        assert_eq!(slider_frac_to_fps_cap(1.5), 0);
        assert_eq!(slider_frac_to_fps_cap(f32::NAN), 0);
        // Labels read cleanly in plain English.
        assert_eq!(fps_cap_label(None), "Default");
        assert_eq!(fps_cap_label(Some(0)), "Unlimited");
        assert_eq!(fps_cap_label(Some(144)), "144 FPS");
    }
}
