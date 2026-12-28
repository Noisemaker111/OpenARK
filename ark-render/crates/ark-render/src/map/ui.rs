//! Minimal, non-neon `DrawList` UI for the compact top-right minimap, transparent full map,
//! interactive drawing & per-waypoint display toggles (`Map`/`World`/`Beam`/`Arrow`), Death Skull,
//! Skull Suicide 4-click modal, clickable Bed Wake-Up modal, live players + right-click context menu,
//! Loadout & 3D Inspect panel, Spawn Explorer, and Settings drawer.

use ::ark_ui::paper_map::held::Held;
use ::ark_ui::paper_map::{self, INK, INK_FAINT, INK_SOFT, RED_INK};
use crate::hud::beacons::{DEATH_WAYPOINT_ID, WaypointDisplay};
use crate::hud::canvas::{Color, FontKind, solid_tri};
use crate::hud::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::hud::esp::{
    FRIEND_DEAD_COLOR, FRIEND_OTHER_COLOR, FRIEND_SKY_COLOR, FRIEND_TRIBE_COLOR, LivePlayerEntry,
    ServerPlayerVisibility, show_players_on_map,
};
use crate::hud::inspect::{InspectPanelHit, InspectPanelState, InspectViewMode, draw_inspect_panel};
use crate::hud::modals::{
    BedWakeModalHit, BedWakeModalState, MapBedPin, MapContextAction, MapContextMenu,
    MapContextMenuHit, PlayerContextMenu, PlayerContextMenuHit, PlayerMenuAction, SuicideModalHit,
    SuicideModalState, SuicideOutcome, TameContextMenu, TameContextMenuHit, TameMenuEntry,
    draw_bed_wake_modal_with_mode, draw_map_context_menu, draw_player_context_menu, draw_suicide_modal,
    draw_tame_context_menu,
};
use crate::hud::widgets::{WorldHudSnapshot, draw_minimap_widgets};
use crate::map::atlas::{LandmarkKind, MapAtlas};
use crate::map::coords;
use crate::map::heat::{self, HeatStatus, HeatView};
use crate::map::protocol::{
    DrawStroke, MAX_WIRE_DRAW_POINTS, ShareScope, Waypoint,
    WaypointIcon, clip_segment_to_rect, encode_draw_cmd, encode_draw_del_cmd, encode_waypoint_cmd,
    encode_waypoint_del_cmd, point_to_stroke_dist_px, resample_stroke_capped,
    should_display_shared, simplify_stroke,
};
use crate::map::regions;
use crate::map::species_icon;
use crate::map::settings::{
    self, LayerFilter, MINIMAP_MAX_SIZE, MINIMAP_MIN_SIZE,
    MapImageryMode, MapSettings, MinimapAnchor, MinimapShape, clamp_minimap_pos_to_fracs,
    minimap_bounds_for_viewport, next_accent_hex,
    next_ping_vk, sanitize_fps_cap, slider_frac_to_fps_cap,
};
use crate::map::tames::MapTame;
use crate::map::tiles::{self, TileMeta};
use crate::pings::ActivePing;
use std::collections::HashSet;
use std::time::Instant;
use ark_contracts::map_heat::ALL;

mod settings_drawer;
mod tame_pins;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod hands_preview;

/// How close (pixels) a right-click must land to the hovered tame pin's center to open its menu.
const TAME_PICK_PX: f32 = 18.0;
use settings_drawer::layout_settings_drawer;
#[cfg(test)]
use crate::map::settings::{FPS_CAP_PRESETS,fps_cap_to_slider_frac};

#[derive(Clone, Copy, Debug)]
pub struct MinimapRect {
    pub cx: f32,
    pub cy: f32,
    pub half_size: f32,
    pub circular: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FullMapViewport {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub center_u: f32,
    pub center_v: f32,
    pub zoom: f32,
}

#[inline]
fn project_to_minimap(
    u: f32,
    v: f32,
    pu: f32,
    pv: f32,
    zoom: f32,
    heading_up: bool,
    yaw_deg: f32,
    rect: MinimapRect,
) -> Option<[f32; 2]> {
    let uv_half = (0.5 / zoom.max(1.0)).min(0.5);
    let rot_rad = if heading_up { coords::heading_up_rot_rad(yaw_deg) } else { 0.0 };
    coords::project_to_minimap([u, v], [pu, pv], uv_half, rect.cx, rect.cy, rect.half_size, rot_rad, rect.circular)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn project_to_minimap_marker(
    u: f32,
    v: f32,
    pu: f32,
    pv: f32,
    zoom: f32,
    heading_up: bool,
    yaw_deg: f32,
    rect: MinimapRect,
    margin: f32,
) -> Option<[f32; 2]> {
    let uv_half = (0.5 / zoom.max(1.0)).min(0.5);
    let rot_rad = if heading_up { coords::heading_up_rot_rad(yaw_deg) } else { 0.0 };
    coords::project_to_minimap_clamped(
        [u, v],
        [pu, pv],
        uv_half,
        rect.cx,
        rect.cy,
        rect.half_size,
        rot_rad,
        rect.circular,
        margin,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn project_to_minimap_edge(
    u: f32,
    v: f32,
    pu: f32,
    pv: f32,
    zoom: f32,
    heading_up: bool,
    yaw_deg: f32,
    rect: MinimapRect,
    margin: f32,
) -> Option<([f32; 2], f32, bool)> {
    let uv_half = (0.5 / zoom.max(1.0)).min(0.5);
    let rot_rad = if heading_up { coords::heading_up_rot_rad(yaw_deg) } else { 0.0 };
    coords::project_to_minimap_edge(
        [u, v],
        [pu, pv],
        uv_half,
        rect.cx,
        rect.cy,
        rect.half_size,
        rot_rad,
        rect.circular,
        margin,
    )
}

#[inline]
fn edge_label_pos(sx: f32, sy: f32, rect: MinimapRect, inset: f32) -> (f32, f32) {
    let dx = rect.cx - sx;
    let dy = rect.cy - sy;
    let len = dx.hypot(dy).max(1e-3);
    let lx = sx + (dx / len) * inset;
    let ly = sy + (dy / len) * inset;
    let pad = 18.0;
    (
        lx.clamp(rect.cx - rect.half_size + pad, rect.cx + rect.half_size - pad),
        ly.clamp(rect.cy - rect.half_size + 12.0, rect.cy + rect.half_size - 12.0),
    )
}

#[inline]
fn short_tag(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[inline]
fn uv_to_fullmap_screen(u: f32, v: f32, vp: FullMapViewport) -> [f32; 2] {
    let uv_half = (0.5 / vp.zoom.max(1.0)).min(0.5);
    coords::uv_to_fullmap_screen([u, v], [vp.center_u, vp.center_v], uv_half, uv_half, vp.x, vp.y, vp.w, vp.h)
}

#[inline]
fn fullmap_screen_to_uv(mx: f32, my: f32, vp: FullMapViewport) -> Option<(f32, f32)> {
    if mx < vp.x || mx > vp.x + vp.w || my < vp.y || my > vp.y + vp.h {
        return None;
    }
    let uv_half = (0.5 / vp.zoom.max(1.0)).min(0.5);
    let [u, v] = coords::fullmap_screen_to_uv(mx, my, [vp.center_u, vp.center_v], uv_half, uv_half, vp.x, vp.y, vp.w, vp.h);
    Some((u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)))
}

pub const COLOR_SWATCHES: [&str; 6] = ["FFB020", "3DA66B", "4C94D6", "D95848", "E8EEF5", "C084FC"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawTool {
    Pen,
    Line,
    Eraser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnTab {
    Dinos,
    Resources,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Map,
    Layers,
    Pings,
    Hud,
    Performance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFocus {
    None,
    SpawnSearch,
    WaypointName,
    QuickWaypointName,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    MouseMove { x: f32, y: f32 },
    LeftDown { x: f32, y: f32, shift: bool },
    LeftUp { x: f32, y: f32 },
    RightDown { x: f32, y: f32 },
    RightUp { x: f32, y: f32 },
    MiddleDown { x: f32, y: f32 },
    Wheel { x: f32, y: f32, delta: i32 },
    Char(char),
    Backspace,
    Enter,
    KeyUndo,
    KeyRedo,
    CancelDrags,
}

impl UiEvent {
    /// Where the mouse was, for an event that has a place.
    pub fn position_mut(&mut self) -> Option<[&mut f32; 2]> {
        match self {
            Self::MouseMove { x, y }
            | Self::LeftDown { x, y, .. }
            | Self::LeftUp { x, y }
            | Self::RightDown { x, y }
            | Self::RightUp { x, y }
            | Self::MiddleDown { x, y }
            | Self::Wheel { x, y, .. } => Some([x, y]),
            Self::Char(_) | Self::Backspace | Self::Enter | Self::KeyUndo | Self::KeyRedo | Self::CancelDrags => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    SendWire(String),
    PersistLocalData,
    QueueWorldPing([f32; 3]),
    CloseFullMap,
    DismissDeathWaypoint(String),
    ToggleDeathDisplay(String, u8),
    CloseInspect,
    MinimapSettingsChanged,
    SaveMinimapSettings,
}

#[derive(Clone, Copy, Debug)]
struct HitBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    id: HitId,
}

impl HitBox {
    fn contains(&self, mx: f32, my: f32) -> bool {
        mx >= self.x && mx <= self.x + self.w && my >= self.y && my <= self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitId {
    TopSuicide,
    TopDraw,
    TopSpawns,
    TopSettings,
    TopClose,
    DrawToolPen,
    DrawToolLine,
    DrawToolEraser,
    DrawColor(usize),
    DrawWidthMinus,
    DrawWidthPlus,
    DrawScope,
    DrawUndo,
    DrawRedo,
    DrawClear,
    WpNameBox,
    WpIconCycle,
    WpColorCycle,
    WpScopeCycle,
    WpToggleMap,
    WpToggleWorld,
    WpToggleBeam,
    WpToggleArrow,
    WpDelete,
    DismissDeathBag(usize),
    SpawnTabDinos,
    SpawnTabResources,
    SpawnSearchBox,
    SpawnPinMinimap,
    SpawnClear,
    SpawnItem(usize),
    SetTab(SettingsTab),
    PerformanceToggle(usize),
    SetMinimapToggle,
    SetMinimapUnlock,
    SetMinimapReset,
    SetMinimapSizeMinus,
    SetMinimapSizePlus,
    SetMinimapZoomMinus,
    SetMinimapZoomPlus,
    SetMinimapOpacityMinus,
    SetMinimapOpacityPlus,
    SetMinimapNamesToggle,
    SetMinimapEdgePinsToggle,
    SetMinimapShape,
    SetMinimapRotation,
    SetMinimapAnchor,
    SetMinimapImagery,
    SetOpenLayersTab,
    SetFullmapToggle,
    SetFullmapImagery,
    SetFullmapOpacityMinus,
    SetFullmapOpacityPlus,
    SetFullmapInteractiveDefault,
    SetPlayerOverlayMode,
    SetLayerMini(usize),
    SetLayerFull(usize),
    SetPingEnabled,
    SetPingKeyCycle,
    SetPingColorCycle,
    SetPingDurMinus,
    SetPingDurPlus,
    SetPingScaleMinus,
    SetPingScalePlus,
    SetPingEdgeToggle,
    SetHudCoords,
    SetHudClock,
    SetHudBiome,
    SetHudTemp,
    SetHudFahrenheit,
    SetFpsSlider,
    SetFpsPreset(u32),
    MiniEditShape,
    MiniEditLock,
}

pub struct MapUiState {
    pub full_open: bool,
    pub glance_mode: bool,
    /// Which map the sheet shows while it goes down.
    last_was_glance: bool,
    pub interactive: bool,
    /// Runtime-only minimap edit mode (always starts `false` on launch).
    pub minimap_unlocked: bool,
    pub dragging_minimap: bool,
    pub resizing_minimap: bool,
    pub dragging_fps_slider: bool,
    pub last_fps_slider_rect: [f32; 4],
    pub minimap_drag_offset: [f32; 2],
    pub minimap_resize_origin: [f32; 3],
    pub minimap_resize_cursor: [f32; 2],
    pub last_minimap_rect: [f32; 4],
    pub last_minimap_resize_hit: [f32; 4],
    pub last_screen_size: [f32; 2],
    pub pan_u: f32,
    pub pan_v: f32,
    pub zoom: f32,
    pub cursor: [f32; 2],
    pub dragging_pan: bool,
    pub right_dragging_pan: bool,
    right_drag_origin: [f32; 2],
    right_drag_moved: bool,
    pub last_drag: [f32; 2],
    pub draw_mode: bool,
    pub draw_tool: DrawTool,
    pub draw_color_idx: usize,
    pub draw_width: f32,
    pub draw_scope: ShareScope,
    pub active_stroke: Vec<[f32; 2]>,
    pub redo_strokes: Vec<DrawStroke>,
    pub erasing_drag: bool,
    pub hovered_stroke_id: Option<String>,
    pub spawns_open: bool,
    pub spawn_tab: SpawnTab,
    pub spawn_search: String,
    pub spawn_scroll: usize,
    /// The live wild dino counts and which species the map shows.
    pub heat: HeatView,
    /// Species behind each `HitId::SpawnItem` row of the Dinos tab, as last drawn.
    heat_rows: Vec<String>,
    pub active_resources: HashSet<String>,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    /// Performance-tab choices cached in memory (loaded from disk at most once).
    pub(in crate::map::ui) perf_cache: Option<settings_drawer::PerformanceCache>,
    pub selected_wp_id: Option<String>,
    pub quick_wp_id: Option<String>,
    pub quick_wp_default: String,
    pub text_focus: TextFocus,
    pub last_viewport: FullMapViewport,
    pub last_panel_rect: [f32; 4],
    pub suicide_modal: SuicideModalState,
    pub bed_modal: BedWakeModalState,
    pub player_menu: PlayerContextMenu,
    pub map_menu: MapContextMenu,
    pub tame_menu: TameContextMenu,
    pub inspect: InspectPanelState,
    pub following_player_id: Option<u64>,
    pub tracked_player_key: Option<u64>,
    pub bed_remote_wake: bool,
    pub is_admin_session: bool,
    pub toast: Option<(String, bool, f32)>,
    hit_boxes: Vec<HitBox>,
    death_dismiss_ids: Vec<String>,
    last_suicide_hit: Option<SuicideModalHit>,
    last_bed_hit: Option<BedWakeModalHit>,
    last_menu_hit: Option<PlayerContextMenuHit>,
    last_map_menu_hit: Option<MapContextMenuHit>,
    last_tame_menu_hit: Option<TameContextMenuHit>,
    /// Tame pin under the cursor in the last full-map frame: its screen center and tames.
    hovered_tames: Option<([f32; 2], Vec<TameMenuEntry>)>,
    last_inspect_hit: Option<InspectPanelHit>,
    /// The key's list as last drawn: the wheel scrolls it instead of the map.
    last_spawns_rect: [f32; 4],
    /// Paper lying over the map as last drawn: clicks on it are not on the map.
    slips: Vec<[f32; 4]>,
    last_server_policy: ServerPlayerVisibility,
    next_id_seq: u64,
}

impl Default for MapUiState {
    fn default() -> Self {
        Self {
            full_open: false,
            glance_mode: false,
            last_was_glance: false,
            interactive: false,
            minimap_unlocked: false,
            dragging_minimap: false,
            resizing_minimap: false,
            dragging_fps_slider: false,
            last_fps_slider_rect: [0.0; 4],
            minimap_drag_offset: [0.0, 0.0],
            minimap_resize_origin: [0.0, 0.0, 210.0],
            minimap_resize_cursor: [0.0, 0.0],
            last_minimap_rect: [1696.0, 14.0, 210.0, 210.0],
            last_minimap_resize_hit: [0.0, 0.0, 0.0, 0.0],
            last_screen_size: [1920.0, 1080.0],
            pan_u: 0.5,
            pan_v: 0.5,
            zoom: 1.0,
            cursor: [640.0, 360.0],
            dragging_pan: false,
            right_dragging_pan: false,
            right_drag_origin: [0.0, 0.0],
            right_drag_moved: false,
            last_drag: [0.0, 0.0],
            draw_mode: false,
            draw_tool: DrawTool::Pen,
            draw_color_idx: 0,
            draw_width: 2.5,
            draw_scope: ShareScope::Everyone,
            active_stroke: Vec::new(),
            redo_strokes: Vec::new(),
            erasing_drag: false,
            hovered_stroke_id: None,
            spawns_open: false,
            spawn_tab: SpawnTab::Resources,
            spawn_search: String::new(),
            spawn_scroll: 0,
            heat: HeatView::default(),
            heat_rows: Vec::new(),
            active_resources: HashSet::new(),
            settings_open: false,
            settings_tab: SettingsTab::Map,
            perf_cache: None,
            selected_wp_id: None,
            quick_wp_id: None,
            quick_wp_default: String::new(),
            text_focus: TextFocus::None,
            last_viewport: FullMapViewport {
                x: 200.0,
                y: 100.0,
                w: 600.0,
                h: 600.0,
                center_u: 0.5,
                center_v: 0.5,
                zoom: 1.0,
            },
            last_panel_rect: [200.0, 100.0, 600.0, 600.0],
            suicide_modal: SuicideModalState::default(),
            bed_modal: BedWakeModalState::default(),
            player_menu: PlayerContextMenu::default(),
            map_menu: MapContextMenu::default(),
            tame_menu: TameContextMenu::default(),
            inspect: InspectPanelState::default(),
            following_player_id: None,
            tracked_player_key: None,
            bed_remote_wake: false,
            is_admin_session: false,
            toast: None,
            hit_boxes: Vec::new(),
            death_dismiss_ids: Vec::new(),
            last_suicide_hit: None,
            last_bed_hit: None,
            last_menu_hit: None,
            last_map_menu_hit: None,
            last_tame_menu_hit: None,
            hovered_tames: None,
            last_inspect_hit: None,
            last_spawns_rect: [0.0; 4],
            slips: Vec::new(),
            last_server_policy: ServerPlayerVisibility::Tribe,
            next_id_seq: 1,
        }
    }
}

static NO_NOTES: std::sync::OnceLock<HashSet<i32>> = std::sync::OnceLock::new();

/// Optional extra scene inputs passed into `draw_to_list` (kept grouped so call sites stay clean).
pub struct MapDrawExtras<'a> {
    pub beds: &'a [MapBedPin],
    pub live_players: &'a [LivePlayerEntry],
    pub server_policy: ServerPlayerVisibility,
    pub is_admin: bool,
    pub inspect_rt_res: usize,
    /// Numbers of the explorer notes the player already has.
    pub known_notes: &'a HashSet<i32>,
    /// Where the sheet is held; what is drawn on it is laid there. Still given while a closed map
    /// goes down.
    pub held: Option<&'a Held>,
    pub force_map_tile_tex: Option<TextureRef>,
}

impl<'a> Default for MapDrawExtras<'a> {
    fn default() -> Self {
        Self {
            beds: &[],
            live_players: &[],
            server_policy: ServerPlayerVisibility::Tribe,
            is_admin: false,
            inspect_rt_res: 0,
            known_notes: NO_NOTES.get_or_init(HashSet::new),
            held: None,
            force_map_tile_tex: None,
        }
    }
}

impl MapUiState {
    pub fn zoom_fullmap(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(1.0, 12.0);
        self.clamp_pan();
    }

    pub fn clamp_pan(&mut self) {
        let half = (0.5 / self.zoom.max(1.0)).min(0.5);
        self.pan_u = self.pan_u.clamp(half, 1.0 - half);
        self.pan_v = self.pan_v.clamp(half, 1.0 - half);
    }

    fn alloc_id(&mut self, prefix: &str, steam_id: u64) -> String {
        self.next_id_seq = self.next_id_seq.wrapping_add(1);
        let tail = steam_id % 100_000;
        format!("{prefix}_{tail:05}_{}", self.next_id_seq)
    }

    /// The sheet of the map that is open, or was last, as it is drawn flat.
    pub fn sheet_rect(&self, clip: [f32; 2], cfg: &MapSettings) -> [f32; 4] {
        if if self.full_open { self.glance_mode } else { self.last_was_glance } {
            draw::glance_sheet(clip)
        } else {
            page::layout(clip[0], clip[1], cfg.fullmap.screen_fraction).sheet
        }
    }

    pub fn is_cursor_active(&self) -> bool {
        (self.full_open && self.interactive && !self.glance_mode) || self.minimap_unlocked
    }

    pub fn any_modal_open(&self) -> bool {
        self.suicide_modal.open
            || self.bed_modal.is_open()
            || self.player_menu.open
            || self.map_menu.open
            || self.tame_menu.open
            || self.inspect.open
    }

    pub fn cancel_drags(&mut self) {
        self.dragging_pan = false;
        self.right_dragging_pan = false;
        self.right_drag_moved = false;
        self.erasing_drag = false;
        self.dragging_minimap = false;
        self.resizing_minimap = false;
        self.dragging_fps_slider = false;
        self.inspect.dragging_orbit = false;
        self.active_stroke.clear();
    }

    pub fn close_all_modals(&mut self) {
        self.suicide_modal.cancel();
        self.bed_modal.close();
        self.player_menu.close();
        self.map_menu.close();
        self.tame_menu.close();
        self.inspect.close();
        self.text_focus = TextFocus::None;
        self.cancel_drags();
    }

    pub fn close_full_map(&mut self) {
        self.full_open = false;
        self.glance_mode = false;
        self.interactive = false;
        self.close_all_modals();
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast = Some((msg.into(), is_err, 3.5));
    }

    pub fn tick_toast(&mut self, dt_s: f32) {
        if let Some((_, _, rem)) = &mut self.toast {
            *rem -= dt_s.max(0.0);
            if *rem <= 0.0 {
                self.toast = None;
            }
        }
    }

    pub fn unlock_minimap(&mut self) {
        self.close_full_map();
        self.minimap_unlocked = true;
    }

    pub fn lock_minimap(&mut self) {
        self.minimap_unlocked = false;
        self.dragging_minimap = false;
        self.resizing_minimap = false;
    }

    pub fn wants_text_input(&self) -> bool {
        (self.full_open && self.interactive && !self.glance_mode && self.text_focus != TextFocus::None)
            || (self.quick_wp_id.is_some() && self.text_focus == TextFocus::QuickWaypointName)
    }

    /// Creates a draft shared waypoint at `world` and focuses the inline quick-name box (a
    /// middle click in world). Pressing Enter saves & broadcasts; Esc cancels and removes the draft.
    pub fn open_quick_waypoint(
        &mut self,
        world: [f32; 3],
        default_name: &str,
        snap: &WorldHudSnapshot,
        waypoints: &mut Vec<Waypoint>,
    ) -> String {
        let id = self.alloc_id("wp", snap.steam_id);
        let wp = Waypoint {
            id: id.clone(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: self.draw_scope,
            name: String::new(),
            icon: WaypointIcon::Pin,
            color_hex: COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()].into(),
            world,
            show_3d: WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::WORLD_MARKER),
            show_minimap: WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::MAP_ICON),
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        waypoints.push(wp);
        self.quick_wp_id = Some(id.clone());
        self.quick_wp_default = default_name.to_string();
        self.text_focus = TextFocus::QuickWaypointName;
        id
    }

    /// Dismisses topmost modal/overlay on Escape; returns `true` if Escape was consumed by an overlay.
    pub fn handle_escape(&mut self) -> bool {
        if self.minimap_unlocked {
            self.lock_minimap();
            return true;
        }
        if self.suicide_modal.open {
            self.suicide_modal.cancel();
            return true;
        }
        if self.bed_modal.is_open() {
            self.bed_modal.close();
            return true;
        }
        if self.player_menu.open {
            self.player_menu.close();
            return true;
        }
        if self.map_menu.open {
            self.map_menu.close();
            return true;
        }
        if self.tame_menu.open {
            self.tame_menu.close();
            return true;
        }
        if self.inspect.open {
            self.inspect.close();
            return true;
        }
        if self.text_focus != TextFocus::None {
            self.text_focus = TextFocus::None;
            return true;
        }
        false
    }

    /// Processes a single queued input event from `ProcessMessage` against the global settings store.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn handle_event(
        &mut self,
        ev: UiEvent,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        waypoints: &mut Vec<Waypoint>,
        strokes: &mut Vec<DrawStroke>,
        beds: &[MapBedPin],
        live_players: &[LivePlayerEntry],
    ) -> Vec<UiAction> {
        let mut cfg = settings::snapshot();
        let actions = self.handle_event_with_settings(ev, &mut cfg, snap, atlas, waypoints, strokes, beds, live_players);
        if actions.iter().any(|a| matches!(a, UiAction::SaveMinimapSettings)) {
            settings::save_all(cfg);
        } else if actions.iter().any(|a| matches!(a, UiAction::MinimapSettingsChanged)) {
            settings::set_in_memory(cfg);
        }
        actions
    }

    /// Pure event handler operating on an explicit `&mut MapSettings` (used by `draw_on_hud` and
    /// deterministic offline unit tests with zero global state mutation).
    #[allow(clippy::too_many_arguments)]
    pub fn handle_event_with_settings(
        &mut self,
        ev: UiEvent,
        cfg: &mut MapSettings,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        waypoints: &mut Vec<Waypoint>,
        strokes: &mut Vec<DrawStroke>,
        beds: &[MapBedPin],
        live_players: &[LivePlayerEntry],
    ) -> Vec<UiAction> {
        let mut actions = Vec::new();
        match ev {
            UiEvent::MouseMove { x, y } => {
                self.cursor = [x, y];
                if self.minimap_unlocked {
                    if self.resizing_minimap {
                        let dx = x - self.minimap_resize_cursor[0];
                        let dy = y - self.minimap_resize_cursor[1];
                        let delta = if dx.abs() >= dy.abs() { dx } else { dy };
                        let new_size = (self.minimap_resize_origin[2] + delta)
                            .clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                        let [sw, sh] = self.last_screen_size;
                        let (cx, cy, fx, fy) = clamp_minimap_pos_to_fracs(
                            sw,
                            sh,
                            new_size,
                            cfg.minimap.margin_px,
                            self.minimap_resize_origin[0],
                            self.minimap_resize_origin[1],
                        );
                        cfg.minimap.size_px = new_size;
                        cfg.minimap.x_frac = fx;
                        cfg.minimap.y_frac = fy;
                        self.last_minimap_rect = [cx, cy, new_size, new_size];
                        actions.push(UiAction::MinimapSettingsChanged);
                        return actions;
                    }
                    if self.dragging_minimap {
                        let raw_x = x - self.minimap_drag_offset[0];
                        let raw_y = y - self.minimap_drag_offset[1];
                        let [sw, sh] = self.last_screen_size;
                        let size = cfg.minimap.size_px.clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                        let (cx, cy, fx, fy) = clamp_minimap_pos_to_fracs(
                            sw,
                            sh,
                            size,
                            cfg.minimap.margin_px,
                            raw_x,
                            raw_y,
                        );
                        cfg.minimap.x_frac = fx;
                        cfg.minimap.y_frac = fy;
                        self.last_minimap_rect = [cx, cy, size, size];
                        actions.push(UiAction::MinimapSettingsChanged);
                        return actions;
                    }
                }
                if self.dragging_fps_slider {
                    let [tx, _, tw, _] = self.last_fps_slider_rect;
                    if tw > 1.0 {
                        let frac = ((x - tx) / tw).clamp(0.0, 1.0);
                        let new_cap = Some(slider_frac_to_fps_cap(frac));
                        if cfg.fps_cap != new_cap {
                            cfg.fps_cap = new_cap;
                            actions.push(UiAction::MinimapSettingsChanged);
                        }
                    }
                    return actions;
                }
                if self.inspect.open && self.inspect.dragging_orbit {
                    let dx = x - self.inspect.last_orbit_cursor[0];
                    let dy = y - self.inspect.last_orbit_cursor[1];
                    self.inspect.last_orbit_cursor = [x, y];
                    self.inspect.orbit_yaw_deg = (self.inspect.orbit_yaw_deg + dx * 0.65).rem_euclid(360.0);
                    self.inspect.orbit_pitch_deg = (self.inspect.orbit_pitch_deg - dy * 0.4).clamp(-42.0, 42.0);
                    return actions;
                }
                if self.right_dragging_pan {
                    let dist = (x - self.right_drag_origin[0]).hypot(y - self.right_drag_origin[1]);
                    if !self.right_drag_moved && dist > 4.0 {
                        self.right_drag_moved = true;
                    }
                    if self.right_drag_moved {
                        let dx = x - self.last_drag[0];
                        let dy = y - self.last_drag[1];
                        self.last_drag = [x, y];
                        self.following_player_id = None;
                        let vp = self.last_viewport;
                        if vp.w > 1.0 && vp.h > 1.0 {
                            self.pan_u -= dx / (vp.w * self.zoom.max(1.0));
                            self.pan_v -= dy / (vp.h * self.zoom.max(1.0));
                            self.clamp_pan();
                        }
                    }
                    return actions;
                }
                if self.dragging_pan {
                    let dx = x - self.last_drag[0];
                    let dy = y - self.last_drag[1];
                    self.last_drag = [x, y];
                    self.following_player_id = None;
                    let vp = self.last_viewport;
                    if vp.w > 1.0 && vp.h > 1.0 {
                        self.pan_u -= dx / (vp.w * self.zoom.max(1.0));
                        self.pan_v -= dy / (vp.h * self.zoom.max(1.0));
                        self.clamp_pan();
                    }
                } else if self.draw_mode {
                    match self.draw_tool {
                        DrawTool::Pen => {
                            self.hovered_stroke_id = None;
                            if !self.active_stroke.is_empty() {
                                if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                    if let Some(last) = self.active_stroke.last() {
                                        let [lsx, lsy] = uv_to_fullmap_screen(
                                            last[0] / 10_000.0,
                                            last[1] / 10_000.0,
                                            self.last_viewport,
                                        );
                                        if (x - lsx).hypot(y - lsy) >= 3.5 {
                                            self.active_stroke.push([u * 10_000.0, v * 10_000.0]);
                                        }
                                    }
                                }
                            }
                        }
                        DrawTool::Line => {
                            self.hovered_stroke_id = None;
                            if !self.active_stroke.is_empty() {
                                if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                    let pt = [u * 10_000.0, v * 10_000.0];
                                    if self.active_stroke.len() >= 2 {
                                        self.active_stroke[1] = pt;
                                    } else {
                                        self.active_stroke.push(pt);
                                    }
                                }
                            }
                        }
                        DrawTool::Eraser => {
                            if self.erasing_drag && self.full_open && !self.glance_mode && self.point_in_map_canvas(x, y) {
                                while self.erase_stroke_at(x, y, cfg, snap, strokes, &mut actions) {}
                            }
                            self.hovered_stroke_id = if self.full_open
                                && !self.glance_mode
                                && self.point_in_map_canvas(x, y)
                            {
                                self.pick_editable_stroke(x, y, cfg, snap, strokes)
                                    .map(|i| strokes[i].id.clone())
                            } else {
                                None
                            };
                        }
                    }
                } else {
                    self.hovered_stroke_id = None;
                }
            }
            UiEvent::LeftDown { x, y, shift } => {
                self.cursor = [x, y];
                // 1. Suicide modal captures all clicks while open.
                if self.suicide_modal.open {
                    if let Some(hit) = self.last_suicide_hit {
                        if hit.confirm_btn.contains(x, y) {
                            if self.suicide_modal.click_confirm() == SuicideOutcome::TriggerSuicide {
                                actions.push(UiAction::SendWire("suicide".into()));
                                actions.push(UiAction::CloseFullMap);
                            }
                            return actions;
                        }
                        if hit.cancel_btn.contains(x, y) || !hit.panel.contains(x, y) {
                            self.suicide_modal.cancel();
                        }
                    } else {
                        self.suicide_modal.cancel();
                    }
                    return actions;
                }
                // 2. Bed wake-up modal captures clicks while open.
                if self.bed_modal.is_open() {
                    if let Some(hit) = self.last_bed_hit {
                        if hit.confirm_btn.contains(x, y) {
                            if let Some(wire) = self.bed_modal.confirm() {
                                actions.push(UiAction::SendWire(wire));
                                actions.push(UiAction::CloseFullMap);
                            }
                            return actions;
                        }
                        if hit.cancel_btn.contains(x, y) || !hit.panel.contains(x, y) {
                            self.bed_modal.close();
                        }
                    } else {
                        self.bed_modal.close();
                    }
                    return actions;
                }
                // 3. Player right-click context menu captures clicks while open.
                if self.player_menu.open {
                    if let Some(hit) = self.last_menu_hit.clone() {
                        if let Some((_, act)) = hit.rows.iter().find(|(r, _)| r.contains(x, y)) {
                            if let Some(target) = self.player_menu.target.clone() {
                                self.apply_player_menu_action(*act, &target, snap, waypoints, &mut actions);
                            }
                            self.player_menu.close();
                            return actions;
                        }
                    }
                    self.player_menu.close();
                    return actions;
                }
                // 3b. Map right-click context menu (admin Teleport Here / Waypoint / Ping).
                if self.map_menu.open {
                    let world_xy = self.map_menu.world_xy;
                    let (lat, lon) = self.map_menu.lat_lon;
                    if let Some(hit) = self.last_map_menu_hit.clone() {
                        if let Some((_, act)) = hit.rows.iter().find(|(r, _)| r.contains(x, y)) {
                            match act {
                                MapContextAction::AdminTeleportHere => {
                                    actions.push(UiAction::SendWire(format!(
                                        "maptp_xy {:.0} {:.0}",
                                        world_xy[0], world_xy[1]
                                    )));
                                    actions.push(UiAction::CloseFullMap);
                                }
                                MapContextAction::SetWaypoint => {
                                    self.create_pin_at(world_xy, (lat, lon), snap, waypoints, &mut actions);
                                }
                                MapContextAction::PingLocation => {
                                    actions.push(UiAction::QueueWorldPing([
                                        world_xy[0],
                                        world_xy[1],
                                        snap.player_pos[2],
                                    ]));
                                }
                            }
                            self.map_menu.close();
                            return actions;
                        }
                    }
                    self.map_menu.close();
                    return actions;
                }
                // 3c. Tame right-click menu (Teleport to me).
                if self.tame_menu.open {
                    if let Some(hit) = self.last_tame_menu_hit.clone()
                        && let Some((_, id)) = hit.rows.iter().find(|(r, _)| r.contains(x, y))
                    {
                        actions.push(UiAction::SendWire(format!("tamesummon {id}")));
                        actions.push(UiAction::CloseFullMap);
                    }
                    self.tame_menu.close();
                    return actions;
                }
                // 4. Inspect panel captures ALL clicks while open (clicking outside closes it cleanly).
                if self.inspect.open {
                    if let Some(hit) = self.last_inspect_hit {
                        if hit.close_btn.contains(x, y) {
                            self.inspect.close();
                            actions.push(UiAction::CloseInspect);
                            return actions;
                        }
                        if hit.tab_char.is_some_and(|r| r.contains(x, y)) {
                            self.inspect.view_mode = InspectViewMode::Character;
                            return actions;
                        }
                        if hit.tab_mount.is_some_and(|r| r.contains(x, y)) {
                            self.inspect.view_mode = InspectViewMode::Mount;
                            return actions;
                        }
                        if hit.tab_pet.is_some_and(|r| r.contains(x, y)) {
                            self.inspect.view_mode = InspectViewMode::Pet;
                            return actions;
                        }
                        if hit.viewport.contains(x, y) {
                            self.inspect.dragging_orbit = true;
                            self.inspect.last_orbit_cursor = [x, y];
                            return actions;
                        }
                        if hit.panel.contains(x, y) {
                            return actions;
                        }
                    }
                    self.inspect.close();
                    actions.push(UiAction::CloseInspect);
                    return actions;
                }

                // 5. Hit-test toolbar / drawers / unlocked minimap corner pills (top-most first).
                if let Some(hit) = self.hit_boxes.iter().rev().find(|b| b.contains(x, y)).copied() {
                    self.apply_hit(hit.id, cfg, snap, atlas, waypoints, strokes, &mut actions);
                    return actions;
                }

                // 6. Unlocked minimap corner resize grip & body move drag.
                if self.minimap_unlocked {
                    let [rx, ry, rw, rh] = self.last_minimap_resize_hit;
                    if rw > 0.0 && rh > 0.0 && point_in_rect(x, y, rx, ry, rw, rh) {
                        let [mx, my, ms, _] = self.last_minimap_rect;
                        self.resizing_minimap = true;
                        self.dragging_minimap = false;
                        self.minimap_resize_origin = [mx, my, ms];
                        self.minimap_resize_cursor = [x, y];
                        return actions;
                    }
                    let [mx, my, mw, mh] = self.last_minimap_rect;
                    if mw > 0.0 && mh > 0.0 && point_in_rect(x, y, mx, my, mw, mh) {
                        self.dragging_minimap = true;
                        self.resizing_minimap = false;
                        self.minimap_drag_offset = [x - mx, y - my];
                        return actions;
                    }
                    return actions;
                }

                self.text_focus = TextFocus::None;
                if self.full_open && self.point_in_map_canvas(x, y) {
                    if shift {
                        if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                            let (wx, wy) = snap.gps.uv_to_world(u, v);
                            actions.push(UiAction::QueueWorldPing([wx, wy, snap.player_pos[2]]));
                        }
                    } else if self.draw_mode {
                        match self.draw_tool {
                            DrawTool::Pen => {
                                if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                    self.active_stroke.clear();
                                    self.active_stroke.push([u * 10_000.0, v * 10_000.0]);
                                }
                            }
                            DrawTool::Line => {
                                if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                    let pt = [u * 10_000.0, v * 10_000.0];
                                    self.active_stroke = vec![pt, pt];
                                }
                            }
                            DrawTool::Eraser => {
                                self.erasing_drag = true;
                                self.erase_stroke_at(x, y, cfg, snap, strokes, &mut actions);
                                self.hovered_stroke_id = self
                                    .pick_editable_stroke(x, y, cfg, snap, strokes)
                                    .map(|i| strokes[i].id.clone());
                            }
                        }
                    } else if let Some(bed) = self.pick_bed(x, y, cfg, snap, beds) {
                        self.bed_modal.open_for(bed);
                    } else if let Some(wp_id) = self.pick_waypoint(x, y, cfg, snap, waypoints) {
                        self.selected_wp_id = Some(wp_id);
                    } else {
                        self.selected_wp_id = None;
                        self.dragging_pan = true;
                        self.last_drag = [x, y];
                    }
                }
            }
            UiEvent::LeftUp { x, y } => {
                self.cursor = [x, y];
                if self.dragging_fps_slider {
                    self.dragging_fps_slider = false;
                    let [tx, _, tw, _] = self.last_fps_slider_rect;
                    if tw > 1.0 {
                        let frac = ((x - tx) / tw).clamp(0.0, 1.0);
                        cfg.fps_cap = Some(slider_frac_to_fps_cap(frac));
                    }
                    actions.push(UiAction::SaveMinimapSettings);
                }
                if self.dragging_minimap || self.resizing_minimap {
                    self.dragging_minimap = false;
                    self.resizing_minimap = false;
                    actions.push(UiAction::SaveMinimapSettings);
                }
                self.dragging_pan = false;
                self.erasing_drag = false;
                self.inspect.dragging_orbit = false;
                if self.draw_mode && !self.active_stroke.is_empty() {
                    match self.draw_tool {
                        DrawTool::Pen => {
                            if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                if let Some(last) = self.active_stroke.last() {
                                    let [lsx, lsy] = uv_to_fullmap_screen(
                                        last[0] / 10_000.0,
                                        last[1] / 10_000.0,
                                        self.last_viewport,
                                    );
                                    if (x - lsx).hypot(y - lsy) >= 1.0 {
                                        self.active_stroke.push([u * 10_000.0, v * 10_000.0]);
                                    }
                                }
                            }
                            let raw_u16: Vec<[u16; 2]> = self
                                .active_stroke
                                .iter()
                                .map(|p| {
                                    [
                                        p[0].round().clamp(0.0, 10_000.0) as u16,
                                        p[1].round().clamp(0.0, 10_000.0) as u16,
                                    ]
                                })
                                .collect();
                            self.active_stroke.clear();
                            let points = if raw_u16.len() <= 1 || raw_u16.iter().all(|&p| p == raw_u16[0]) {
                                let p0 = raw_u16[0];
                                let p1 = if p0[0] < 10_000 { [p0[0] + 1, p0[1]] } else { [9_999, p0[1]] };
                                vec![p0, p1]
                            } else {
                                let eps = (4.5 / self.zoom.max(1.0)).clamp(1.5, 10.0);
                                let mut simplified = simplify_stroke(&raw_u16, eps);
                                if simplified.len() > MAX_WIRE_DRAW_POINTS {
                                    simplified = resample_stroke_capped(&simplified, MAX_WIRE_DRAW_POINTS);
                                }
                                simplified
                            };
                            self.commit_new_stroke(points, snap, strokes, &mut actions);
                        }
                        DrawTool::Line => {
                            if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                                let pt = [u * 10_000.0, v * 10_000.0];
                                if self.active_stroke.len() >= 2 {
                                    self.active_stroke[1] = pt;
                                } else {
                                    self.active_stroke.push(pt);
                                }
                            }
                            let a = self.active_stroke[0];
                            let b = *self.active_stroke.last().unwrap_or(&a);
                            self.active_stroke.clear();
                            let p0 = [
                                a[0].round().clamp(0.0, 10_000.0) as u16,
                                a[1].round().clamp(0.0, 10_000.0) as u16,
                            ];
                            let mut p1 = [
                                b[0].round().clamp(0.0, 10_000.0) as u16,
                                b[1].round().clamp(0.0, 10_000.0) as u16,
                            ];
                            if p1 == p0 {
                                p1 = if p0[0] < 10_000 { [p0[0] + 1, p0[1]] } else { [9_999, p0[1]] };
                            }
                            self.commit_new_stroke(vec![p0, p1], snap, strokes, &mut actions);
                        }
                        DrawTool::Eraser => {
                            self.active_stroke.clear();
                        }
                    }
                } else {
                    self.active_stroke.clear();
                }
            }
            UiEvent::RightDown { x, y } => {
                self.cursor = [x, y];
                self.text_focus = TextFocus::None;
                if self.suicide_modal.open || self.bed_modal.is_open() || self.inspect.open {
                    return actions;
                }
                if self.full_open && !self.glance_mode && self.point_in_map_canvas(x, y) {
                    if self.draw_mode {
                        self.player_menu.close();
                        self.map_menu.close();
                        self.tame_menu.close();
                        self.right_dragging_pan = true;
                        self.right_drag_origin = [x, y];
                        self.right_drag_moved = false;
                        self.last_drag = [x, y];
                        return actions;
                    }
                    self.handle_map_right_click(x, y, cfg, snap, waypoints, live_players, &mut actions);
                } else {
                    self.player_menu.close();
                    self.map_menu.close();
                    self.tame_menu.close();
                }
            }
            UiEvent::RightUp { x, y } => {
                self.cursor = [x, y];
                if self.right_dragging_pan {
                    let moved = self.right_drag_moved;
                    self.right_dragging_pan = false;
                    self.right_drag_moved = false;
                    if !moved && self.full_open && !self.glance_mode && self.point_in_map_canvas(x, y) {
                        if !self.erase_stroke_at(x, y, cfg, snap, strokes, &mut actions) {
                            self.handle_map_right_click(x, y, cfg, snap, waypoints, live_players, &mut actions);
                        }
                    }
                }
            }
            UiEvent::MiddleDown { x, y } => {
                self.cursor = [x, y];
                if self.any_modal_open() {
                    return actions;
                }
                if self.full_open && !self.glance_mode && self.point_in_map_canvas(x, y) {
                    if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                        let (wx, wy) = snap.gps.uv_to_world(u, v);
                        actions.push(UiAction::QueueWorldPing([wx, wy, snap.player_pos[2]]));
                    }
                }
            }
            UiEvent::Wheel { x, y, delta } => {
                self.cursor = [x, y];
                if self.suicide_modal.open
                    || self.bed_modal.is_open()
                    || self.player_menu.open
                    || self.map_menu.open
                    || self.tame_menu.open
                {
                    return actions;
                }
                if self.minimap_unlocked {
                    let [mx, my, mw, mh] = self.last_minimap_rect;
                    if mw > 0.0
                        && mh > 0.0
                        && point_in_rect(x, y, mx - 8.0, my - 8.0, mw + 16.0, mh + 16.0)
                    {
                        let step = if delta > 0 { 16.0 } else { -16.0 };
                        let new_size = (cfg.minimap.size_px + step)
                            .clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                        let [sw, sh] = self.last_screen_size;
                        let (cx, cy, fx, fy) = clamp_minimap_pos_to_fracs(
                            sw,
                            sh,
                            new_size,
                            cfg.minimap.margin_px,
                            mx,
                            my,
                        );
                        cfg.minimap.size_px = new_size;
                        cfg.minimap.x_frac = fx;
                        cfg.minimap.y_frac = fy;
                        self.last_minimap_rect = [cx, cy, new_size, new_size];
                        actions.push(UiAction::SaveMinimapSettings);
                        return actions;
                    }
                }
                if self.inspect.open {
                    if self.last_inspect_hit.is_some_and(|h| h.viewport.contains(x, y)) {
                        let step = if delta > 0 { -18.0 } else { 18.0 };
                        self.inspect.zoom_dist = (self.inspect.zoom_dist + step).clamp(110.0, 360.0);
                    }
                    return actions;
                }
                let [sx, sy, sw, sh] = self.last_spawns_rect;
                if sw > 0.0 && sh > 0.0 && point_in_rect(x, y, sx, sy, sw, sh) {
                    if delta > 0 {
                        self.spawn_scroll = self.spawn_scroll.saturating_sub(2);
                    } else {
                        self.spawn_scroll = self.spawn_scroll.saturating_add(2);
                    }
                } else if self.full_open && !self.glance_mode && self.point_in_map_canvas(x, y) {
                    let factor = if delta > 0 { 1.25 } else { 0.8 };
                    self.zoom_fullmap(factor);
                }
            }
            UiEvent::Char(ch) => {
                if !ch.is_control() && ch != '|' && ch != ';' {
                    match self.text_focus {
                        TextFocus::SpawnSearch => {
                            if self.spawn_search.len() < 32 {
                                self.spawn_search.push(ch);
                                self.spawn_scroll = 0;
                            }
                        }
                        TextFocus::WaypointName => {
                            if let Some(wp) = self.selected_wp_mut(waypoints) {
                                if !wp.is_death && wp.name.len() < 28 {
                                    wp.name.push(ch);
                                    actions.push(UiAction::PersistLocalData);
                                }
                            }
                        }
                        TextFocus::QuickWaypointName => {
                            if let Some(qid) = self.quick_wp_id.as_deref() {
                                if let Some(wp) = waypoints.iter_mut().find(|w| w.id == qid) {
                                    if !wp.is_death && wp.name.len() < 28 {
                                        wp.name.push(ch);
                                    }
                                }
                            }
                        }
                        TextFocus::None => {}
                    }
                }
            }
            UiEvent::Backspace => match self.text_focus {
                TextFocus::SpawnSearch => {
                    self.spawn_search.pop();
                    self.spawn_scroll = 0;
                }
                TextFocus::WaypointName => {
                    if let Some(wp) = self.selected_wp_mut(waypoints) {
                        if !wp.is_death {
                            wp.name.pop();
                            actions.push(UiAction::PersistLocalData);
                        }
                    }
                }
                TextFocus::QuickWaypointName => {
                    if let Some(qid) = self.quick_wp_id.as_deref() {
                        if let Some(wp) = waypoints.iter_mut().find(|w| w.id == qid) {
                            if !wp.is_death {
                                wp.name.pop();
                            }
                        }
                    }
                }
                TextFocus::None => {}
            },
            UiEvent::Enter => {
                if self.text_focus == TextFocus::QuickWaypointName {
                    if let Some(qid) = self.quick_wp_id.take() {
                        if let Some(wp) = waypoints.iter_mut().find(|w| w.id == qid) {
                            if wp.name.trim().is_empty() {
                                wp.name = self.quick_wp_default.clone();
                            }
                            if wp.scope != ShareScope::Private {
                                actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                            }
                            self.show_toast(format!("Waypoint '{}' shared", wp.name), false);
                            actions.push(UiAction::PersistLocalData);
                        }
                    }
                } else if self.text_focus == TextFocus::WaypointName {
                    if let Some(wp) = self.selected_wp_mut(waypoints) {
                        if !wp.is_death && wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
                self.text_focus = TextFocus::None;
            }
            UiEvent::KeyUndo => {
                if self.full_open && !self.glance_mode && !self.any_modal_open() {
                    self.undo_last_stroke(snap, strokes, &mut actions);
                }
            }
            UiEvent::KeyRedo => {
                if self.full_open && !self.glance_mode && !self.any_modal_open() {
                    self.redo_last_stroke(strokes, &mut actions);
                }
            }
            UiEvent::CancelDrags => {
                if self.dragging_fps_slider || self.dragging_minimap || self.resizing_minimap {
                    actions.push(UiAction::SaveMinimapSettings);
                }
                self.cancel_drags();
            }
        }
        actions
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_map_right_click(
        &mut self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        waypoints: &mut Vec<Waypoint>,
        live_players: &[LivePlayerEntry],
        actions: &mut Vec<UiAction>,
    ) {
        self.tame_menu.close();
        // Right-clicking a live player opens the player context menu!
        if let Some(player) = self.pick_live_player(x, y, cfg, snap, live_players) {
            self.map_menu.close();
            self.player_menu.open_at(x, y, player);
            return;
        }
        self.player_menu.close();
        // Right-clicking a tame pin offers to teleport it (or, on a merged pin, one of them) to you.
        if let Some((at, tames)) = self.hovered_tames.clone()
            && (at[0] - x).hypot(at[1] - y) <= TAME_PICK_PX
        {
            self.map_menu.close();
            self.tame_menu.open_at(x, y, tames);
            return;
        }
        if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
            let (wx, wy) = snap.gps.uv_to_world(u, v);
            let (lat, lon) = snap.gps.world_to_lat_lon(wx, wy);
            if self.is_admin_session || snap.is_admin {
                self.map_menu.open_at(x, y, [wx, wy], (lat, lon));
            } else {
                self.map_menu.close();
                self.create_pin_at([wx, wy], (lat, lon), snap, waypoints, actions);
            }
        }
    }

    fn commit_new_stroke(
        &mut self,
        points: Vec<[u16; 2]>,
        snap: &WorldHudSnapshot,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) {
        if points.len() < 2 {
            return;
        }
        self.redo_strokes.clear();
        let id = self.alloc_id("drw", snap.steam_id);
        let stroke = DrawStroke {
            id,
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: self.draw_scope,
            color_hex: COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()].into(),
            width_px: self.draw_width,
            points,
        };
        if stroke.scope != ShareScope::Private {
            actions.push(UiAction::SendWire(encode_draw_cmd(&stroke)));
        }
        strokes.push(stroke);
        actions.push(UiAction::PersistLocalData);
    }

    fn push_redo_stroke(&mut self, stroke: DrawStroke) {
        self.redo_strokes.push(stroke);
        if self.redo_strokes.len() > 32 {
            let overflow = self.redo_strokes.len() - 32;
            self.redo_strokes.drain(0..overflow);
        }
    }

    fn undo_last_stroke(
        &mut self,
        snap: &WorldHudSnapshot,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) {
        if let Some(pos) = strokes
            .iter()
            .rposition(|s| can_edit_stroke(s, snap, self.is_admin_session))
        {
            let removed = strokes.remove(pos);
            if self.hovered_stroke_id.as_deref() == Some(removed.id.as_str()) {
                self.hovered_stroke_id = None;
            }
            if removed.scope != ShareScope::Private {
                actions.push(UiAction::SendWire(encode_draw_del_cmd(&removed.id)));
            }
            self.push_redo_stroke(removed);
            actions.push(UiAction::PersistLocalData);
        } else {
            self.show_toast("Nothing to undo", false);
        }
    }

    fn redo_last_stroke(&mut self, strokes: &mut Vec<DrawStroke>, actions: &mut Vec<UiAction>) {
        if let Some(stroke) = self.redo_strokes.pop() {
            if stroke.scope != ShareScope::Private {
                actions.push(UiAction::SendWire(encode_draw_cmd(&stroke)));
            }
            if let Some(existing) = strokes.iter_mut().find(|s| s.id == stroke.id) {
                *existing = stroke;
            } else {
                strokes.push(stroke);
            }
            actions.push(UiAction::PersistLocalData);
        } else {
            self.show_toast("Nothing to redo", false);
        }
    }

    fn clear_editable_strokes(
        &mut self,
        snap: &WorldHudSnapshot,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) {
        let mut removed_count = 0usize;
        let mut i = 0;
        while i < strokes.len() {
            if can_edit_stroke(&strokes[i], snap, self.is_admin_session) {
                let rem = strokes.remove(i);
                if self.hovered_stroke_id.as_deref() == Some(rem.id.as_str()) {
                    self.hovered_stroke_id = None;
                }
                if rem.scope != ShareScope::Private {
                    actions.push(UiAction::SendWire(encode_draw_del_cmd(&rem.id)));
                }
                removed_count += 1;
            } else {
                i += 1;
            }
        }
        if removed_count > 0 {
            actions.push(UiAction::PersistLocalData);
            self.show_toast(format!("Cleared {removed_count} drawing(s)"), false);
        } else {
            self.show_toast("No drawings to clear", false);
        }
    }

    fn pick_editable_stroke(
        &self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        strokes: &[DrawStroke],
    ) -> Option<usize> {
        if !cfg.fullmap_layers.drawings {
            return None;
        }
        let vp = self.last_viewport;
        let min_x = vp.x;
        let min_y = vp.y;
        let max_x = vp.x + vp.w;
        let max_y = vp.y + vp.h;
        let mut best: Option<(f32, usize)> = None;
        for (idx, stroke) in strokes.iter().enumerate().rev() {
            if !should_display_shared(
                stroke.scope,
                stroke.owner_steam_id,
                stroke.tribe_id,
                snap.steam_id,
                snap.tribe_id,
                &crate::map::protocol::is_steam_friend,
            ) {
                continue;
            }
            if !can_edit_stroke(stroke, snap, self.is_admin_session) {
                continue;
            }
            let screen_pts: Vec<[f32; 2]> = stroke
                .points
                .iter()
                .map(|p| uv_to_fullmap_screen(p[0] as f32 / 10_000.0, p[1] as f32 / 10_000.0, vp))
                .collect();
            let mut min_d = f32::INFINITY;
            for w in screen_pts.windows(2) {
                if let Some((ca, cb)) = clip_segment_to_rect(w[0], w[1], min_x, min_y, max_x, max_y) {
                    let d = point_to_stroke_dist_px([x, y], &[ca, cb]);
                    if d < min_d {
                        min_d = d;
                    }
                }
            }
            let thresh = (stroke.width_px * 0.5 + 10.0).max(12.0);
            if min_d <= thresh && best.is_none_or(|(bd, _)| min_d < bd) {
                best = Some((min_d, idx));
            }
        }
        best.map(|(_, idx)| idx)
    }

    #[allow(clippy::too_many_arguments)]
    fn erase_stroke_at(
        &mut self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) -> bool {
        let Some(idx) = self.pick_editable_stroke(x, y, cfg, snap, strokes) else {
            return false;
        };
        let removed = strokes.remove(idx);
        if self.hovered_stroke_id.as_deref() == Some(removed.id.as_str()) {
            self.hovered_stroke_id = None;
        }
        if removed.scope != ShareScope::Private {
            actions.push(UiAction::SendWire(encode_draw_del_cmd(&removed.id)));
        }
        self.push_redo_stroke(removed);
        actions.push(UiAction::PersistLocalData);
        true
    }

    fn create_pin_at(
        &mut self,
        world_xy: [f32; 2],
        lat_lon: (f32, f32),
        snap: &WorldHudSnapshot,
        waypoints: &mut Vec<Waypoint>,
        actions: &mut Vec<UiAction>,
    ) {
        let (lat, lon) = lat_lon;
        let id = self.alloc_id("wp", snap.steam_id);
        let wp = Waypoint {
            id: id.clone(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: self.draw_scope,
            name: format!("Pin {lat:.0},{lon:.0}"),
            icon: WaypointIcon::Pin,
            color_hex: COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()].into(),
            world: [world_xy[0], world_xy[1], snap.player_pos[2]],
            show_3d: WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::WORLD_MARKER),
            show_minimap: WaypointDisplay::CUSTOM_DEFAULT.contains(WaypointDisplay::MAP_ICON),
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        if wp.scope != ShareScope::Private {
            actions.push(UiAction::SendWire(encode_waypoint_cmd(&wp)));
        }
        waypoints.push(wp);
        self.selected_wp_id = Some(id);
        actions.push(UiAction::PersistLocalData);
    }

    fn apply_player_menu_action(
        &mut self,
        act: PlayerMenuAction,
        target: &LivePlayerEntry,
        snap: &WorldHudSnapshot,
        waypoints: &mut Vec<Waypoint>,
        actions: &mut Vec<UiAction>,
    ) {
        let qid = target.query_id();
        match act {
            PlayerMenuAction::InspectLoadout => {
                self.inspect.open_for(qid.clone(), target.name.clone());
                actions.push(UiAction::SendWire(format!("inspect {qid}")));
            }
            PlayerMenuAction::SetWaypoint => {
                let id = self.alloc_id("wp", snap.steam_id);
                let wp = Waypoint {
                    id: id.clone(),
                    owner_steam_id: snap.steam_id,
                    owner_name: "You".into(),
                    tribe_id: snap.tribe_id,
                    scope: self.draw_scope,
                    name: target.name.clone(),
                    icon: WaypointIcon::Pin,
                    color_hex: "52B788".into(),
                    world: target.world,
                    show_3d: true,
                    show_minimap: true,
                    display: WaypointDisplay(WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER),
                    is_death: false,
                };
                if wp.scope != ShareScope::Private {
                    actions.push(UiAction::SendWire(encode_waypoint_cmd(&wp)));
                }
                waypoints.push(wp);
                self.selected_wp_id = Some(id);
                actions.push(UiAction::PersistLocalData);
            }
            PlayerMenuAction::TrackGuidingArrow => {
                // Dynamic live tracking: updated every frame from `FriendEspTracker` in `map/mod.rs`.
                let key = if target.steam_id != 0 { target.steam_id } else { target.pid as u64 };
                if self.tracked_player_key == Some(key) {
                    self.tracked_player_key = None;
                } else {
                    self.tracked_player_key = Some(key);
                }
            }
            PlayerMenuAction::ToggleFollow => {
                let key = if target.steam_id != 0 { target.steam_id } else { target.pid as u64 };
                if self.following_player_id == Some(key) {
                    self.following_player_id = None;
                } else {
                    self.following_player_id = Some(key);
                }
            }
            PlayerMenuAction::AdminTeleport => {
                actions.push(UiAction::SendWire(format!("admintp {qid}")));
            }
        }
    }

    fn selected_wp_mut<'a>(&self, waypoints: &'a mut [Waypoint]) -> Option<&'a mut Waypoint> {
        let id = self.selected_wp_id.as_deref()?;
        waypoints.iter_mut().find(|w| w.id == id)
    }

    fn point_in_map_canvas(&self, x: f32, y: f32) -> bool {
        let v = self.last_viewport;
        point_in_rect(x, y, v.x, v.y, v.w, v.h) && !self.slips.iter().any(|&[sx, sy, sw, sh]| point_in_rect(x, y, sx, sy, sw, sh))
    }

    fn pick_waypoint(
        &self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        waypoints: &[Waypoint],
    ) -> Option<String> {
        if !cfg.fullmap_layers.waypoints && !cfg.fullmap_layers.death_bags {
            return None;
        }
        let mut best: Option<(f32, String)> = None;
        for wp in waypoints {
            if wp.is_death && !cfg.fullmap_layers.death_bags {
                continue;
            }
            if !wp.is_death && !cfg.fullmap_layers.waypoints {
                continue;
            }
            if !wp.display.contains(WaypointDisplay::MAP_ICON) && !wp.is_death {
                continue;
            }
            if !wp.is_death
                && !should_display_shared(
                    wp.scope,
                    wp.owner_steam_id,
                    wp.tribe_id,
                    snap.steam_id,
                    snap.tribe_id,
                    &crate::map::protocol::is_steam_friend,
                )
            {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, self.last_viewport);
            let d2 = (sx - x).powi(2) + (sy - y).powi(2);
            if d2 <= 16.0 * 16.0 && best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                best = Some((d2, wp.id.clone()));
            }
        }
        best.map(|(_, id)| id)
    }

    fn pick_bed(
        &self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        beds: &[MapBedPin],
    ) -> Option<MapBedPin> {
        if !cfg.fullmap_layers.beds {
            return None;
        }
        let mut best: Option<(f32, MapBedPin)> = None;
        for b in beds {
            let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, self.last_viewport);
            let d2 = (sx - x).powi(2) + (sy - y).powi(2);
            if d2 <= 16.0 * 16.0 && best.as_ref().is_none_or(|(bd, _)| d2 < *bd) {
                best = Some((d2, b.clone()));
            }
        }
        best.map(|(_, b)| b)
    }

    fn pick_live_player(
        &self,
        x: f32,
        y: f32,
        cfg: &MapSettings,
        snap: &WorldHudSnapshot,
        live_players: &[LivePlayerEntry],
    ) -> Option<LivePlayerEntry> {
        if !show_players_on_map(self.last_server_policy, cfg.player_overlay_mode)
            || !(cfg.fullmap_layers.players || cfg.fullmap_layers.tribe)
        {
            return None;
        }
        let mut best: Option<(f32, LivePlayerEntry)> = None;
        for p in live_players {
            if live_player_color_and_visible(
                p,
                snap,
                self.last_server_policy,
                cfg.fullmap_layers,
                &crate::map::protocol::is_steam_friend,
            )
            .is_none()
            {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, self.last_viewport);
            let d2 = (sx - x).powi(2) + (sy - y).powi(2);
            if d2 <= 18.0 * 18.0 && best.as_ref().is_none_or(|(bd, _)| d2 < *bd) {
                best = Some((d2, p.clone()));
            }
        }
        best.map(|(_, p)| p)
    }

    /// Whether anything on screen shows the dino counts, so they are worth asking for.
    pub fn heat_showing(&self, cfg: &MapSettings) -> bool {
        let full = self.full_open && !self.glance_mode;
        let drawer = full && self.last_spawns_rect[2] > 0.0 && self.spawn_tab == SpawnTab::Dinos;
        let overlay = (full && cfg.fullmap_layers.spawns) || (cfg.minimap.enabled && cfg.minimap_layers.spawns);
        drawer || (self.heat.selection.is_some() && overlay)
    }

    /// Whether any map marks explorer notes now, so it is worth asking which the player has.
    pub fn notes_showing(&self, cfg: &MapSettings) -> bool {
        self.active_resources.contains("explorer_note")
            && ((self.full_open && cfg.fullmap_layers.resources) || (cfg.minimap.enabled && cfg.minimap_layers.resources))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hit(
        &mut self,
        id: HitId,
        cfg: &mut MapSettings,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        waypoints: &mut Vec<Waypoint>,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) {
        self.text_focus = TextFocus::None;
        match id {
            HitId::SetFullmapImagery => {
                // Only toggle full-map imagery; minimap has its own independent `Mini View` setting.
                cfg.fullmap.imagery = match cfg.fullmap.imagery {
                    MapImageryMode::Stylized => MapImageryMode::Terrain,
                    MapImageryMode::Terrain => MapImageryMode::Stylized,
                };
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::TopSpawns => {
                self.full_open = true;
                self.spawns_open = !self.spawns_open;
            }
            HitId::TopDraw => {
                self.full_open = true;
                self.draw_mode = !self.draw_mode;
                if !self.draw_mode {
                    self.active_stroke.clear();
                    self.erasing_drag = false;
                    self.hovered_stroke_id = None;
                    self.right_dragging_pan = false;
                    self.right_drag_moved = false;
                }
            }
            HitId::TopSettings => {
                self.full_open = true;
                self.settings_open = !self.settings_open;
            }
            HitId::SetMinimapUnlock => {
                if self.minimap_unlocked {
                    self.lock_minimap();
                } else {
                    cfg.minimap.enabled = true;
                    self.unlock_minimap();
                }
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapReset => {
                cfg.minimap.reset_layout();
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::MiniEditLock => {
                self.lock_minimap();
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::TopSuicide => {
                self.suicide_modal.open_fresh();
            }
            HitId::SetPlayerOverlayMode => {
                cfg.player_overlay_mode = cfg.player_overlay_mode.next();
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::TopClose => actions.push(UiAction::CloseFullMap),
            HitId::DrawToolPen => {
                self.draw_tool = DrawTool::Pen;
                self.erasing_drag = false;
                self.hovered_stroke_id = None;
            }
            HitId::DrawToolLine => {
                self.draw_tool = DrawTool::Line;
                self.erasing_drag = false;
                self.hovered_stroke_id = None;
            }
            HitId::DrawToolEraser => {
                self.draw_tool = DrawTool::Eraser;
                self.active_stroke.clear();
            }
            HitId::DrawColor(i) => {
                self.draw_color_idx = i % COLOR_SWATCHES.len();
                if self.draw_tool == DrawTool::Eraser {
                    self.draw_tool = DrawTool::Pen;
                    self.erasing_drag = false;
                    self.hovered_stroke_id = None;
                }
            }
            HitId::DrawWidthMinus => self.draw_width = (self.draw_width - 0.5).clamp(1.0, 8.0),
            HitId::DrawWidthPlus => self.draw_width = (self.draw_width + 0.5).clamp(1.0, 8.0),
            HitId::DrawScope => self.draw_scope = self.draw_scope.next(),
            HitId::DrawUndo => self.undo_last_stroke(snap, strokes, actions),
            HitId::DrawRedo => self.redo_last_stroke(strokes, actions),
            HitId::DrawClear => self.clear_editable_strokes(snap, strokes, actions),
            HitId::WpNameBox => self.text_focus = TextFocus::WaypointName,
            HitId::WpIconCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    if !wp.is_death {
                        wp.icon = wp.icon.next();
                        if wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
            }
            HitId::WpColorCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    if !wp.is_death {
                        let cur = COLOR_SWATCHES
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&wp.color_hex))
                            .unwrap_or(0);
                        wp.color_hex = COLOR_SWATCHES[(cur + 1) % COLOR_SWATCHES.len()].into();
                        if wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
            }
            HitId::WpScopeCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    if !wp.is_death {
                        let was_shared = wp.scope != ShareScope::Private;
                        wp.scope = wp.scope.next();
                        if wp.scope == ShareScope::Private && was_shared {
                            actions.push(UiAction::SendWire(encode_waypoint_del_cmd(&wp.id)));
                        } else if wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
            }
            HitId::WpToggleMap => self.toggle_wp_display(waypoints, WaypointDisplay::MAP_ICON, actions),
            HitId::WpToggleWorld => self.toggle_wp_display(waypoints, WaypointDisplay::WORLD_MARKER, actions),
            HitId::WpToggleBeam => self.toggle_wp_display(waypoints, WaypointDisplay::LIGHT_BEAM, actions),
            HitId::WpToggleArrow => self.toggle_wp_display(waypoints, WaypointDisplay::GUIDING_ARROW, actions),
            HitId::WpDelete => {
                if let Some(id) = self.selected_wp_id.take() {
                    if id == DEATH_WAYPOINT_ID
                        || waypoints.iter().any(|w| w.id == id && w.is_death)
                    {
                        waypoints.retain(|w| w.id != id);
                        actions.push(UiAction::DismissDeathWaypoint(id));
                    } else if let Some(pos) = waypoints.iter().position(|w| w.id == id) {
                        let rem = waypoints.remove(pos);
                        if rem.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_del_cmd(&rem.id)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
            }
            HitId::DismissDeathBag(idx) => {
                if let Some(id) = self.death_dismiss_ids.get(idx).cloned() {
                    waypoints.retain(|w| w.id != id);
                    if self.selected_wp_id.as_deref() == Some(id.as_str()) {
                        self.selected_wp_id = None;
                    }
                    actions.push(UiAction::DismissDeathWaypoint(id));
                }
            }
            HitId::SpawnTabDinos => {
                self.spawn_tab = SpawnTab::Dinos;
                self.spawn_scroll = 0;
            }
            HitId::SpawnTabResources => {
                self.spawn_tab = SpawnTab::Resources;
                self.spawn_scroll = 0;
            }
            HitId::SpawnSearchBox => self.text_focus = TextFocus::SpawnSearch,
            HitId::SpawnPinMinimap => {
                match self.spawn_tab {
                    SpawnTab::Dinos => cfg.minimap_layers.spawns = !cfg.minimap_layers.spawns,
                    SpawnTab::Resources => cfg.minimap_layers.resources = !cfg.minimap_layers.resources,
                }
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SpawnClear => match self.spawn_tab {
                SpawnTab::Dinos => self.heat.selection = None,
                SpawnTab::Resources => self.active_resources.clear(),
            },
            HitId::SpawnItem(idx) => match self.spawn_tab {
                SpawnTab::Dinos => {
                    // Clicking the shown species again goes back to every species.
                    if let Some(name) = self.heat_rows.get(idx) {
                        let again = self.heat.selection.as_deref() == Some(name.as_str());
                        self.heat.selection = Some(if again { ALL.to_string() } else { name.clone() });
                    }
                }
                SpawnTab::Resources => {
                    if let Some(res) = atlas.resources.get(idx) {
                        if !self.active_resources.remove(&res.id) {
                            self.active_resources.insert(res.id.clone());
                        }
                    }
                }
            },
            HitId::SetTab(t) => self.settings_tab = t,
            HitId::PerformanceToggle(index) => self.toggle_performance(index),
            HitId::SetMinimapToggle => {
                cfg.minimap.enabled = !cfg.minimap.enabled;
                if !cfg.minimap.enabled && self.minimap_unlocked {
                    self.lock_minimap();
                }
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapSizeMinus => {
                cfg.minimap.size_px = (cfg.minimap.size_px - 15.0).clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapSizePlus => {
                cfg.minimap.size_px = (cfg.minimap.size_px + 15.0).clamp(MINIMAP_MIN_SIZE, MINIMAP_MAX_SIZE);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapZoomMinus => {
                cfg.minimap.zoom = ((cfg.minimap.zoom * 2.0).round() * 0.5 - 0.5).clamp(1.0, 8.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapZoomPlus => {
                cfg.minimap.zoom = ((cfg.minimap.zoom * 2.0).round() * 0.5 + 0.5).clamp(1.0, 8.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapOpacityMinus => {
                cfg.minimap.opacity = (cfg.minimap.opacity - 0.1).clamp(0.25, 1.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapOpacityPlus => {
                cfg.minimap.opacity = (cfg.minimap.opacity + 0.1).clamp(0.25, 1.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapNamesToggle => {
                cfg.minimap.show_player_names = !cfg.minimap.show_player_names;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapEdgePinsToggle => {
                cfg.minimap.show_edge_pins = !cfg.minimap.show_edge_pins;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapShape | HitId::MiniEditShape => {
                cfg.minimap.shape = match cfg.minimap.shape {
                    MinimapShape::Square => MinimapShape::Circle,
                    MinimapShape::Circle => MinimapShape::Square,
                };
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapRotation => {
                cfg.minimap.heading_up = !cfg.minimap.heading_up;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapAnchor => {
                cfg.minimap.anchor = match cfg.minimap.anchor {
                    MinimapAnchor::TopRight => MinimapAnchor::TopLeft,
                    MinimapAnchor::TopLeft => MinimapAnchor::BottomLeft,
                    MinimapAnchor::BottomLeft => MinimapAnchor::BottomRight,
                    MinimapAnchor::BottomRight => MinimapAnchor::TopRight,
                };
                let (fx, fy) = cfg.minimap.anchor.default_fracs();
                cfg.minimap.x_frac = fx;
                cfg.minimap.y_frac = fy;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetMinimapImagery => {
                cfg.minimap.imagery = match cfg.minimap.imagery {
                    MapImageryMode::Stylized => MapImageryMode::Terrain,
                    MapImageryMode::Terrain => MapImageryMode::Stylized,
                };
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetOpenLayersTab => {
                self.settings_tab = SettingsTab::Layers;
            }
            HitId::SetFullmapToggle => {
                cfg.fullmap.enabled = !cfg.fullmap.enabled;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetFullmapOpacityMinus => {
                cfg.fullmap.opacity = (cfg.fullmap.opacity - 0.08).clamp(0.25, 1.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetFullmapOpacityPlus => {
                cfg.fullmap.opacity = (cfg.fullmap.opacity + 0.08).clamp(0.25, 1.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetFullmapInteractiveDefault => {
                cfg.fullmap.open_interactive = !cfg.fullmap.open_interactive;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetLayerMini(idx) => {
                cfg.minimap_layers.toggle(idx);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetLayerFull(idx) => {
                cfg.fullmap_layers.toggle(idx);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingEnabled => {
                cfg.ping.enabled = !cfg.ping.enabled;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingKeyCycle => {
                cfg.ping.key_vk = next_ping_vk(cfg.ping.key_vk);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingColorCycle => {
                cfg.ping.color_hex = next_accent_hex(&cfg.ping.color_hex).into();
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingDurMinus => {
                cfg.ping.duration_s = cfg.ping.duration_s.saturating_sub(5).clamp(5, 60);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingDurPlus => {
                cfg.ping.duration_s = cfg.ping.duration_s.saturating_add(5).clamp(5, 60);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingScaleMinus => {
                cfg.ping.scale = (cfg.ping.scale - 0.1).clamp(0.6, 2.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingScalePlus => {
                cfg.ping.scale = (cfg.ping.scale + 0.1).clamp(0.6, 2.0);
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetPingEdgeToggle => {
                cfg.ping.show_offscreen_edge = !cfg.ping.show_offscreen_edge;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetHudCoords => {
                cfg.widgets.show_coords = !cfg.widgets.show_coords;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetHudClock => {
                cfg.widgets.show_clock = !cfg.widgets.show_clock;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetHudBiome => {
                cfg.widgets.show_biome = !cfg.widgets.show_biome;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetHudTemp => {
                cfg.widgets.show_temp = !cfg.widgets.show_temp;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetHudFahrenheit => {
                cfg.widgets.use_fahrenheit = !cfg.widgets.use_fahrenheit;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SetFpsSlider => {
                let [tx, _, tw, _] = self.last_fps_slider_rect;
                if tw > 1.0 {
                    let frac = ((self.cursor[0] - tx) / tw).clamp(0.0, 1.0);
                    cfg.fps_cap = Some(slider_frac_to_fps_cap(frac));
                    self.dragging_fps_slider = true;
                    actions.push(UiAction::MinimapSettingsChanged);
                }
            }
            HitId::SetFpsPreset(cap) => {
                self.dragging_fps_slider = false;
                cfg.fps_cap = Some(sanitize_fps_cap(cap));
                actions.push(UiAction::SaveMinimapSettings);
            }
        }
    }

    fn toggle_wp_display(&mut self, waypoints: &mut [Waypoint], flag: u8, actions: &mut Vec<UiAction>) {
        if let Some(wp) = self.selected_wp_mut(waypoints) {
            if wp.is_death {
                wp.display.toggle(flag);
                wp.show_minimap = wp.display.contains(WaypointDisplay::MAP_ICON);
                wp.show_3d = wp.display.contains(WaypointDisplay::WORLD_MARKER);
                actions.push(UiAction::ToggleDeathDisplay(wp.id.clone(), flag));
            } else {
                wp.display.toggle(flag);
                wp.show_minimap = wp.display.contains(WaypointDisplay::MAP_ICON);
                wp.show_3d = wp.display.contains(WaypointDisplay::WORLD_MARKER);
                if wp.scope != ShareScope::Private {
                    actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                }
                actions.push(UiAction::PersistLocalData);
            }
        }
    }

    /// Pure platform-independent `DrawList` renderer used identically by UE4 HUD and the offline HTML5 preview!
    #[allow(clippy::too_many_arguments)]
    pub fn draw_to_list(
        &mut self,
        list: &mut DrawList,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        tames: &[MapTame],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        self.hit_boxes.clear();
        self.death_dismiss_ids.clear();
        self.last_suicide_hit = None;
        self.last_bed_hit = None;
        self.last_menu_hit = None;
        self.last_map_menu_hit = None;
        self.last_tame_menu_hit = None;
        self.hovered_tames = None;
        self.last_inspect_hit = None;
        self.last_spawns_rect = [0.0; 4];
        self.slips.clear();
        self.last_server_policy = extras.server_policy;

        // If following a player on the map, smoothly lock camera pan onto their live UV.
        if let Some(fid) = self.following_player_id {
            if let Some(p) = extras
                .live_players
                .iter()
                .find(|p| (p.steam_id != 0 && p.steam_id == fid) || (p.pid as u64 == fid))
            {
                let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
                self.pan_u = u;
                self.pan_v = v;
                self.clamp_pan();
            }
        }

        if cfg.minimap.enabled {
            self.draw_minimap(list, snap, cfg, atlas, pings, waypoints, strokes, tames, extras, is_friend);
        }

        let (on_sheet, off_sheet_hits) = (list.cmds.len(), self.hit_boxes.len());
        if self.full_open {
            self.last_was_glance = self.glance_mode;
        }
        if self.full_open || extras.held.is_some() {
            if self.last_was_glance {
                self.draw_glance_map(list, snap, cfg, atlas, pings, waypoints, strokes, tames, extras, is_friend);
            } else {
                self.draw_full_map(list, snap, cfg, atlas, pings, waypoints, strokes, tames, extras, is_friend);
            }
        }

        // Topmost modal / inspect overlays (suppressed while in non-interactive condensed glance mode)
        if !self.glance_mode {
            if self.inspect.open {
                self.last_inspect_hit = draw_inspect_panel(list, &self.inspect, extras.inspect_rt_res, self.cursor);
            }
            if self.player_menu.open {
                let following = self
                    .player_menu
                    .target
                    .as_ref()
                    .is_some_and(|t| {
                        let k = if t.steam_id != 0 { t.steam_id } else { t.pid as u64 };
                        self.following_player_id == Some(k)
                    });
                self.last_menu_hit = draw_player_context_menu(
                    list,
                    &self.player_menu,
                    extras.is_admin || snap.is_admin,
                    following,
                    self.cursor,
                );
            }
            if self.tame_menu.open {
                self.last_tame_menu_hit = draw_tame_context_menu(list, &self.tame_menu, self.cursor);
            }
            if self.map_menu.open {
                self.last_map_menu_hit = draw_map_context_menu(
                    list,
                    &self.map_menu,
                    self.is_admin_session || extras.is_admin || snap.is_admin,
                    self.cursor,
                );
            }
            if self.bed_modal.is_open() {
                self.last_bed_hit = draw_bed_wake_modal_with_mode(
                    list,
                    &self.bed_modal,
                    snap.gps,
                    self.cursor,
                    self.bed_remote_wake || extras.is_admin || snap.is_admin,
                );
            }
            if self.suicide_modal.open {
                self.last_suicide_hit = draw_suicide_modal(list, &self.suicide_modal, self.cursor);
            }
        }

        if let Some(held) = extras.held {
            held.lay(list, on_sheet);
        }
        if !self.full_open {
            // A map going down is only looked at.
            self.hit_boxes.truncate(off_sheet_hits);
            self.slips.clear();
            self.hovered_tames = None;
            self.last_spawns_rect = [0.0; 4];
        }

        if let Some(qid) = self.quick_wp_id.as_deref() {
            if let Some(wp) = waypoints.iter().find(|w| w.id == qid) {
                let box_w = 320.0f32.min((list.clip_x - 32.0).max(220.0));
                let box_h = 62.0;
                let bx = ((list.clip_x - box_w) * 0.5).floor();
                let by = (list.clip_y * 0.60).clamp(64.0, (list.clip_y - box_h - 32.0).max(64.0));
                paper_map::slip(list, [bx, by, box_w, box_h], 1.0);
                let heading = format!("NAME THIS PLACE ({})", wp.scope.label().to_ascii_uppercase());
                paper_map::letter(list, bx + 14.0, by + 14.0, &heading, TextStyle::HeaderGoBold, 0.72, INK, TextAlign::Left);
                let (txt, ink) = if wp.name.is_empty() {
                    (format!("{} (Enter to use, or type name)_", self.quick_wp_default), INK_FAINT)
                } else {
                    (format!("{}_", wp.name), INK)
                };
                paper_map::letter(list, bx + 16.0, by + 32.0, &truncate_chars(&txt, 34), TextStyle::UiSemiBold, 0.78, ink, TextAlign::Left);
                list.fill_rect(bx + 14.0, by + 42.0, box_w - 28.0, 1.0, RED_INK);
                paper_map::letter(list, bx + box_w * 0.5, by + 52.0, "Enter: save and share     Esc: cancel", TextStyle::UiSemiBold, 0.66, INK_SOFT, TextAlign::Center);
            }
        }

        if let Some((msg, is_err, rem)) = &self.toast {
            let fade = (*rem / 0.6).clamp(0.0, 1.0);
            let ink = if *is_err { RED_INK } else { INK };
            let w = list.measure_text(msg, FontKind::Small, 0.86).0 + 40.0;
            paper_map::slip(list, [(list.clip_x - w) * 0.5, 30.0, w, 32.0], fade);
            paper_map::letter(list, list.clip_x * 0.5, 46.0, msg, TextStyle::UiSemiBold, 0.86, ink.with_alpha(fade), TextAlign::Center);
        }

        if self.is_cursor_active() {
            let [x, y] = match extras.held {
                Some(held) if self.full_open => held.to_screen(self.cursor[0], self.cursor[1]),
                _ => self.cursor,
            };
            draw_custom_cursor(list, x, y);
        }
    }

}

mod draw;
mod helpers;
mod page;
pub use helpers::*;

#[cfg(test)]
mod tests;
