//! Minimal, non-neon `DrawList` UI for the compact top-right minimap, transparent full map,
//! interactive drawing & per-waypoint display toggles (`Map`/`World`/`Beam`/`Arrow`), Death Skull,
//! Skull Suicide 4-click modal, clickable Bed Wake-Up modal, live players + right-click context menu,
//! Loadout & 3D Inspect panel, Spawn Explorer, and Settings drawer.

use crate::hud::ark_ui::{
    ArkBtnState, ArkUiTex, draw_ark_box, draw_ark_button, draw_ark_divider, draw_ark_panel, tex_ref,
};
use crate::hud::beacons::{DEATH_WAYPOINT_ID, WaypointDisplay};
use crate::hud::canvas::{Color, FontKind, MarkerShape, palette, solid_tri};
use crate::hud::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::hud::esp::{
    FRIEND_DEAD_COLOR, FRIEND_OTHER_COLOR, FRIEND_SKY_COLOR, FRIEND_TRIBE_COLOR, LivePlayerEntry,
    ServerPlayerVisibility, show_players_on_map,
};
use crate::hud::inspect::{InspectPanelHit, InspectPanelState, InspectViewMode, draw_inspect_panel};
use crate::hud::modals::{
    BedWakeModalHit, BedWakeModalState, MapBedPin, MapContextAction, MapContextMenu,
    MapContextMenuHit, PlayerContextMenu, PlayerContextMenuHit, PlayerMenuAction, SuicideModalHit,
    SuicideModalState, SuicideOutcome, draw_bed_wake_modal_with_mode, draw_map_context_menu,
    draw_player_context_menu, draw_suicide_modal,
};
use crate::hud::widgets::{WorldHudSnapshot, draw_minimap_widgets};
use crate::map::atlas::{LandmarkKind, MapAtlas};
use crate::map::coords;
use crate::map::protocol::{
    DrawStroke, EntityPinKind, MAX_WIRE_DRAW_POINTS, MapEntityPin, ShareScope, Waypoint,
    WaypointIcon, clip_segment_to_rect, encode_draw_cmd, encode_draw_del_cmd, encode_waypoint_cmd,
    encode_waypoint_del_cmd, point_to_stroke_dist_px, resample_stroke_capped,
    should_display_shared, simplify_stroke,
};
use crate::map::regions;
use crate::map::settings::{
    self, FPS_CAP_PRESETS, FPS_SLIDER_CAP_MAX_FRAC, LayerFilter, MINIMAP_MAX_SIZE, MINIMAP_MIN_SIZE,
    MapImageryMode, MapSettings, MinimapAnchor, MinimapShape, clamp_minimap_pos_to_fracs,
    fps_cap_label, fps_cap_to_slider_frac, minimap_bounds_for_viewport, next_accent_hex,
    next_ping_vk, sanitize_fps_cap, slider_frac_to_fps_cap, vk_label,
};
use crate::map::tiles::{self, TileMeta};
use crate::pings::ActivePing;
use std::collections::HashSet;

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

/// Draws a custom waypoint identically across minimap, glance map, and full map using the exact
/// same `WaypointIcon::shape()` and `color_hex` rendered in 3D world (`hud/beacons.rs`).
#[inline]
fn draw_unified_waypoint_icon(ctx: &mut DrawList, sx: f32, sy: f32, wp: &Waypoint, radius: f32) {
    let col = Color::from_hex(&wp.color_hex, 0.98);
    if wp.icon == WaypointIcon::Pin {
        let sz = (radius * 2.3).clamp(13.0, 22.0);
        ctx.draw_ui_icon(sx - sz * 0.5, sy - sz * 0.5, sz, sz, col, ArkUiTex::IconMapMarker);
    } else {
        ctx.draw_marker_shape(sx, sy, radius, wp.icon.shape(), col, palette::OUTLINE);
    }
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

fn performance_choices() -> &'static std::sync::Mutex<(ark_contracts::client_options::Options, bool)> {
    static CHOICES: std::sync::OnceLock<std::sync::Mutex<(ark_contracts::client_options::Options, bool)>> = std::sync::OnceLock::new();
    CHOICES.get_or_init(|| std::sync::Mutex::new((ark_contracts::client_options::Options::load(), false)))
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

#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    SendWire(String),
    PersistLocalData,
    QueueWorldPing([f32; 3]),
    CloseFullMap,
    ToggleInteractive,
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
    TopPlayersMode,
    TopTerrain,
    TopDraw,
    TopSpawns,
    TopSettings,
    TopUnlockMinimap,
    TopInteractive,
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
    SpawnScrollUp,
    SpawnScrollDown,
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
    pub selected_dino: Option<usize>,
    pub active_resources: HashSet<String>,
    pub pin_spawns_to_minimap: bool,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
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
    last_inspect_hit: Option<InspectPanelHit>,
    last_spawns_rect: [f32; 4],
    last_server_policy: ServerPlayerVisibility,
    next_id_seq: u64,
}

impl Default for MapUiState {
    fn default() -> Self {
        Self {
            full_open: false,
            glance_mode: false,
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
            spawn_tab: SpawnTab::Dinos,
            spawn_search: String::new(),
            spawn_scroll: 0,
            selected_dino: None,
            active_resources: HashSet::new(),
            pin_spawns_to_minimap: false,
            settings_open: false,
            settings_tab: SettingsTab::Map,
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
            last_inspect_hit: None,
            last_spawns_rect: [0.0; 4],
            last_server_policy: ServerPlayerVisibility::Tribe,
            next_id_seq: 1,
        }
    }
}

/// Optional extra scene inputs passed into `draw_to_list` (kept grouped so call sites stay clean).
pub struct MapDrawExtras<'a> {
    pub beds: &'a [MapBedPin],
    pub live_players: &'a [LivePlayerEntry],
    pub server_policy: ServerPlayerVisibility,
    pub is_admin: bool,
    pub inspect_rt_res: usize,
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

    pub fn is_cursor_active(&self) -> bool {
        (self.full_open && self.interactive && !self.glance_mode) || self.minimap_unlocked
    }

    pub fn any_modal_open(&self) -> bool {
        self.suicide_modal.open
            || self.bed_modal.is_open()
            || self.player_menu.open
            || self.map_menu.open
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

    /// Creates a draft shared waypoint at `world` and focuses the inline quick-name box (double
    /// middle-click in world). Pressing Enter saves & broadcasts; Esc cancels and removes the draft.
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
                if self.spawns_open && sw > 0.0 && sh > 0.0 && point_in_rect(x, y, sx, sy, sw, sh) {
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
        // Right-clicking a live player opens the player context menu!
        if let Some(player) = self.pick_live_player(x, y, cfg, snap, live_players) {
            self.map_menu.close();
            self.player_menu.open_at(x, y, player);
            return;
        }
        self.player_menu.close();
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
        x >= v.x && x <= v.x + v.w && y >= v.y && y <= v.y + v.h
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
            HitId::TopTerrain => {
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
            HitId::TopUnlockMinimap | HitId::SetMinimapUnlock => {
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
            HitId::TopPlayersMode | HitId::SetPlayerOverlayMode => {
                cfg.player_overlay_mode = cfg.player_overlay_mode.next();
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::TopInteractive => actions.push(UiAction::ToggleInteractive),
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
                cfg.minimap_layers.spawns = !cfg.minimap_layers.spawns;
                self.pin_spawns_to_minimap = cfg.minimap_layers.spawns;
                actions.push(UiAction::SaveMinimapSettings);
            }
            HitId::SpawnClear => {
                self.selected_dino = None;
                self.active_resources.clear();
            }
            HitId::SpawnItem(idx) => match self.spawn_tab {
                SpawnTab::Dinos => {
                    self.selected_dino = if self.selected_dino == Some(idx) { None } else { Some(idx) };
                }
                SpawnTab::Resources => {
                    if let Some(res) = atlas.resources.get(idx) {
                        if !self.active_resources.remove(&res.id) {
                            self.active_resources.insert(res.id.clone());
                        }
                    }
                }
            },
            HitId::SpawnScrollUp => self.spawn_scroll = self.spawn_scroll.saturating_sub(4),
            HitId::SpawnScrollDown => self.spawn_scroll = self.spawn_scroll.saturating_add(4),
            HitId::SetTab(t) => self.settings_tab = t,
            HitId::PerformanceToggle(index) => {
                if let Ok(mut choices) = performance_choices().lock() {
                    choices.1 = choices.0.toggle(index).is_err();
                }
            }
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
        entities: &[MapEntityPin],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        self.hit_boxes.clear();
        self.death_dismiss_ids.clear();
        self.last_suicide_hit = None;
        self.last_bed_hit = None;
        self.last_menu_hit = None;
        self.last_map_menu_hit = None;
        self.last_inspect_hit = None;
        self.last_spawns_rect = [0.0; 4];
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
            self.draw_minimap(list, snap, cfg, atlas, pings, waypoints, strokes, entities, extras, is_friend);
        }

        if self.full_open {
            if self.glance_mode {
                self.draw_glance_map(list, snap, cfg, atlas, pings, waypoints, strokes, entities, extras, is_friend);
            } else {
                self.draw_full_map(list, snap, cfg, atlas, pings, waypoints, strokes, entities, extras, is_friend);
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

        if let Some(qid) = self.quick_wp_id.as_deref() {
            if let Some(wp) = waypoints.iter().find(|w| w.id == qid) {
                let box_w = 320.0f32.min((list.clip_x - 32.0).max(220.0));
                let box_h = 62.0;
                let bx = ((list.clip_x - box_w) * 0.5).floor();
                let by = (list.clip_y * 0.60).clamp(64.0, (list.clip_y - box_h - 32.0).max(64.0));
                draw_ark_panel(list, bx, by, box_w, box_h, 0.90, true);
                list.draw_styled_text(
                    bx + 10.0,
                    by + 12.0,
                    &format!("NAME WAYPOINT ({})", wp.scope.label().to_ascii_uppercase()),
                    TextStyle::HeaderGoBold,
                    FontKind::Small,
                    0.72,
                    palette::ARK_HEADER_TEXT,
                    TextAlign::Left,
                    true,
                );
                let ix = bx + 10.0;
                let iy = by + 23.0;
                let iw = box_w - 20.0;
                draw_ark_box(list, ix, iy, iw, 22.0, true);
                let (txt, tcol) = if wp.name.is_empty() {
                    (format!("{} (Enter to use, or type name)_", self.quick_wp_default), palette::TEXT_MUTED)
                } else {
                    (format!("{}_", wp.name), palette::TEXT_PRIMARY)
                };
                list.draw_text(ix + 6.0, iy + 4.0, &truncate_chars(&txt, 34), FontKind::Small, 0.78, tcol);
                list.draw_styled_text(
                    bx + box_w * 0.5,
                    by + 53.0,
                    "Enter: Save & Share   |   Esc: Cancel",
                    TextStyle::HudShadowed,
                    FontKind::Small,
                    0.66,
                    palette::ARK_MUTED_TEXT,
                    TextAlign::Center,
                    true,
                );
            }
        }

        if let Some((msg, is_err, rem)) = &self.toast {
            let fade = (*rem / 0.6).clamp(0.0, 1.0);
            let col = if *is_err {
                palette::DANGER.with_alpha(0.96 * fade)
            } else {
                palette::ARK_HEADER_TEXT.with_alpha(0.96 * fade)
            };
            regions::draw_outlined_label(
                list,
                list.clip_x * 0.5,
                46.0,
                msg,
                TextStyle::UiSemiBold,
                FontKind::Normal,
                0.86,
                col,
                Color::hex(0x000000, 0.85 * fade),
                TextAlign::Center,
                true,
            );
        }

        if self.is_cursor_active() {
            draw_custom_cursor(list, self.cursor[0], self.cursor[1]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_minimap(
        &mut self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        self.last_screen_size = [ctx.clip_x, ctx.clip_y];
        let (x, y, size) = minimap_bounds_for_viewport(
            ctx.clip_x,
            ctx.clip_y,
            cfg.minimap.size_px,
            cfg.minimap.margin_px,
            cfg.minimap.x_frac,
            cfg.minimap.y_frac,
        );
        self.last_minimap_rect = [x, y, size, size];
        let cx = x + size * 0.5;
        let cy = y + size * 0.5;
        let radius = size * 0.5;
        let circular = cfg.minimap.shape == MinimapShape::Circle;
        let rect = MinimapRect { cx, cy, half_size: radius, circular };

        let alpha = cfg.minimap.opacity.clamp(0.25, 1.0);
        let bg = palette::BG_PANEL.with_alpha(alpha);
        if circular {
            ctx.fill_circle(cx, cy, radius, 64, bg);
        } else {
            ctx.fill_rect(x, y, size, size, bg);
        }

        let [pu, pv] = snap.gps.world_to_uv(snap.player_pos[0], snap.player_pos[1]);
        let uv_half = (0.5 / cfg.minimap.zoom.clamp(1.0, 12.0)).min(0.5);
        let rot_rad = if cfg.minimap.heading_up {
            (snap.player_yaw_deg + 90.0).to_radians()
        } else {
            0.0
        };

        let forced_tex = extras.force_map_tile_tex;
        let tile = if forced_tex.is_none() {
            Some(tiles::resolve_texture_resource(&snap.map_name, cfg.minimap.imagery, snap.native_map_tex_res))
        } else {
            None
        };
        if let Some(tex_ref) = forced_tex {
            let tint = Color::rgba(1.0, 1.0, 1.0, alpha);
            if circular {
                ctx.draw_textured_circle(cx, cy, radius - 1.0, pu, pv, uv_half, rot_rad, tint, tex_ref);
            } else {
                ctx.draw_textured_rect(x + 1.0, y + 1.0, size - 2.0, size - 2.0, pu, pv, uv_half, uv_half, rot_rad, tint, tex_ref);
            }
        } else if let Some(tile) = tile.filter(|t| t.tex_res >= 0x10000) {
            let (tu, tv, thw, thh) = remap_tile_uv(pu, pv, uv_half, tile.meta);
            let tint = Color::rgba(1.0, 1.0, 1.0, alpha);
            let tex_ref = TextureRef::MapTile { native_res: tile.tex_res };
            if circular {
                ctx.draw_textured_circle(cx, cy, radius - 1.0, tu, tv, thw.min(thh), rot_rad, tint, tex_ref);
            } else {
                ctx.draw_textured_rect(x + 1.0, y + 1.0, size - 2.0, size - 2.0, tu, tv, thw, thh, rot_rad, tint, tex_ref);
            }
        } else {
            draw_minimap_vector_grid(ctx, rect, pu, pv, uv_half, cfg.minimap.heading_up, snap.player_yaw_deg, alpha);
        }

        let layers = cfg.minimap_layers;

        if layers.show_grid && (forced_tex.is_some() || tile.is_some_and(|t| t.tex_res >= 0x10000)) {
            draw_minimap_gps_grid(ctx, rect, snap, pu, pv, uv_half, cfg.minimap.heading_up, snap.player_yaw_deg, alpha);
        }

        if layers.spawns || layers.resources {
            self.draw_spawn_overlays_minimap(
                ctx,
                snap,
                atlas,
                rect,
                pu,
                pv,
                cfg.minimap.zoom,
                cfg.minimap.heading_up,
                layers.spawns,
                layers.resources,
            );
        }

        if layers.show_regions {
            let placed = regions::layout_minimap_regions(
                &snap.map_name,
                snap.gps,
                pu,
                pv,
                cfg.minimap.zoom,
                cfg.minimap.heading_up,
                snap.player_yaw_deg,
                rect.cx,
                rect.cy,
                rect.half_size,
                rect.circular,
            );
            regions::draw_region_labels(ctx, &placed);
        }

        if layers.drawings {
            let clip_r = (rect.half_size - 2.5).max(1.0);
            let sq_clip = [x + 2.0, y + 2.0, x + size - 2.0, y + size - 2.0];
            for stroke in strokes {
                if !should_display_shared(stroke.scope, stroke.owner_steam_id, stroke.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let col = Color::from_hex(&stroke.color_hex, 0.90);
                let w = (stroke.width_px * 0.7).max(1.3);
                let pts: Vec<[f32; 2]> = stroke
                    .points
                    .iter()
                    .map(|p| {
                        project_to_minimap_unclamped(
                            p[0] as f32 / 10_000.0,
                            p[1] as f32 / 10_000.0,
                            pu,
                            pv,
                            cfg.minimap.zoom,
                            cfg.minimap.heading_up,
                            snap.player_yaw_deg,
                            rect,
                        )
                    })
                    .collect();
                if rect.circular {
                    let mut cur: Vec<[f32; 2]> = Vec::new();
                    for seg in pts.windows(2) {
                        if let Some((ca, cb)) = clip_segment_to_circle(seg[0], seg[1], rect.cx, rect.cy, clip_r) {
                            let cont = cur.last().is_some_and(|p| (p[0] - ca[0]).hypot(p[1] - ca[1]) <= 0.5);
                            if cont {
                                cur.push(cb);
                            } else {
                                if cur.len() >= 2 {
                                    draw_styled_stroke(ctx, &cur, None, w, col, 0.62);
                                }
                                cur.clear();
                                cur.push(ca);
                                cur.push(cb);
                            }
                        } else if cur.len() >= 2 {
                            draw_styled_stroke(ctx, &cur, None, w, col, 0.62);
                            cur.clear();
                        } else {
                            cur.clear();
                        }
                    }
                    if cur.len() >= 2 {
                        draw_styled_stroke(ctx, &cur, None, w, col, 0.62);
                    }
                } else {
                    draw_styled_stroke(ctx, &pts, Some(sq_clip), w, col, 0.62);
                }
            }
        }

        if layers.obelisks || layers.caves {
            for lm in &atlas.landmarks {
                let show = match lm.kind {
                    LandmarkKind::Obelisk => layers.obelisks,
                    LandmarkKind::Cave => layers.caves,
                };
                if !show {
                    continue;
                }
                let (wx, wy) = snap.gps.lat_lon_to_world(lm.lat, lm.lon);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                if let Some([sx, sy]) = project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 7.0) {
                    let shape = if lm.kind == LandmarkKind::Obelisk { MarkerShape::Boss } else { MarkerShape::Cave };
                    ctx.draw_marker_shape(sx, sy, 4.5, shape, Color::from_hex(&lm.color_hex, 0.95), palette::OUTLINE);
                }
            }
        }

        // Beds on minimap (real ARK `IconBedSelected` / `IconBedUnavailable`)
        if layers.beds {
            for b in extras.beds {
                let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
                if let Some([sx, sy]) = project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 9.0) {
                    let btex = if b.is_ready() { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
                    ctx.draw_ui_icon(sx - 7.0, sy - 7.0, 14.0, 14.0, Color::rgba(1.0, 1.0, 1.0, 0.96), btex);
                }
            }
        }

        // Legacy entity pins
        for ent in entities {
            if !entity_visible(ent, layers) {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(ent.world[0], ent.world[1]);
            if let Some([sx, sy]) = project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 7.0) {
                draw_entity_pin(ctx, sx, sy, ent, false);
            }
        }

        // Live players on minimap (per-player tribe/ally/friend filtering, rim edge pins, & names)
        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else {
                    continue;
                };
                let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
                let projected = if cfg.minimap.show_edge_pins {
                    project_to_minimap_edge(
                        u,
                        v,
                        pu,
                        pv,
                        cfg.minimap.zoom,
                        cfg.minimap.heading_up,
                        snap.player_yaw_deg,
                        rect,
                        7.0,
                    )
                } else {
                    project_to_minimap_marker(
                        u,
                        v,
                        pu,
                        pv,
                        cfg.minimap.zoom,
                        cfg.minimap.heading_up,
                        snap.player_yaw_deg,
                        rect,
                        7.0,
                    )
                    .map(|pos| (pos, 0.0, false))
                };
                if let Some(([sx, sy], bearing_rad, is_edge)) = projected {
                    let pname = p.name.trim();
                    if is_edge {
                        ctx.fill_circle(sx, sy, 6.2, 16, col.with_alpha(0.26));
                        ctx.stroke_circle(sx, sy, 6.2, 1.0, 16, col.with_alpha(0.78));
                        ctx.draw_chevron(sx, sy, bearing_rad, 5.2, col, palette::OUTLINE);
                        if cfg.minimap.show_player_names && !pname.is_empty() {
                            let (lx, ly) = edge_label_pos(sx, sy, rect, 14.0);
                            let tag = short_tag(pname, 6);
                            regions::draw_outlined_label(
                                ctx,
                                lx,
                                ly,
                                &tag,
                                TextStyle::UiSemiBold,
                                FontKind::Small,
                                0.60,
                                col,
                                Color::hex(0x000000, 0.86),
                                TextAlign::Center,
                                true,
                            );
                        }
                    } else {
                        ctx.draw_chevron(
                            sx,
                            sy,
                            coords::yaw_to_screen_angle_rad(p.yaw_deg, rot_rad),
                            5.4,
                            col,
                            palette::OUTLINE,
                        );
                        if cfg.minimap.show_player_names && !pname.is_empty() {
                            let tag = short_tag(pname, 10);
                            let ly = (sy - 10.0).clamp(y + 10.0, y + size - 10.0);
                            regions::draw_outlined_label(
                                ctx,
                                sx,
                                ly,
                                &tag,
                                TextStyle::UiSemiBold,
                                FontKind::Small,
                                0.62,
                                col,
                                Color::hex(0x000000, 0.86),
                                TextAlign::Center,
                                true,
                            );
                        }
                    }
                }
            }
        }

        // Waypoints & Death Bags (independent layer toggles + rim edge-pinning for off-map Death Bags)
        if layers.waypoints || layers.death_bags {
            for wp in waypoints {
                if wp.is_death && !layers.death_bags {
                    continue;
                }
                if !wp.is_death && !layers.waypoints {
                    continue;
                }
                if !wp.show_minimap && !wp.display.contains(WaypointDisplay::MAP_ICON) {
                    continue;
                }
                if !wp.is_death
                    && !should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend)
                {
                    continue;
                }
                let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
                let icon_margin = if wp.is_death { 10.0 } else { 9.0 };
                if wp.is_death && cfg.minimap.show_edge_pins {
                    if let Some(([sx, sy], bearing_rad, is_edge)) = project_to_minimap_edge(
                        u,
                        v,
                        pu,
                        pv,
                        cfg.minimap.zoom,
                        cfg.minimap.heading_up,
                        snap.player_yaw_deg,
                        rect,
                        icon_margin,
                    ) {
                        if is_edge {
                            ctx.fill_circle(sx, sy, 6.2, 16, palette::DEATH_SKULL.with_alpha(0.28));
                            ctx.stroke_circle(sx, sy, 6.2, 1.0, 16, palette::DEATH_SKULL.with_alpha(0.80));
                            ctx.draw_chevron(sx, sy, bearing_rad, 4.8, palette::DEATH_SKULL, palette::OUTLINE);
                            let (ix, iy) = edge_label_pos(sx, sy, rect, 11.0);
                            ctx.draw_ui_icon(
                                ix - 6.0,
                                iy - 6.0,
                                12.0,
                                12.0,
                                Color::rgba(1.0, 1.0, 1.0, 0.96),
                                ArkUiTex::IconPlayerCorpse,
                            );
                        } else {
                            ctx.draw_ui_icon(
                                sx - 8.0,
                                sy - 8.0,
                                16.0,
                                16.0,
                                Color::rgba(1.0, 1.0, 1.0, 0.98),
                                ArkUiTex::IconPlayerCorpse,
                            );
                        }
                    }
                } else if let Some([sx, sy]) = project_to_minimap_marker(
                    u,
                    v,
                    pu,
                    pv,
                    cfg.minimap.zoom,
                    cfg.minimap.heading_up,
                    snap.player_yaw_deg,
                    rect,
                    icon_margin,
                ) {
                    if wp.is_death {
                        ctx.draw_ui_icon(sx - 8.0, sy - 8.0, 16.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 0.98), ArkUiTex::IconPlayerCorpse);
                    } else {
                        draw_unified_waypoint_icon(ctx, sx, sy, wp, 6.0);
                    }
                }
            }
        }

        // Live pings (including live moving creature pings + rim edge-pinning when off-map!)
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                if cfg.minimap.show_edge_pins {
                    if let Some(([sx, sy], bearing_rad, is_edge)) = project_to_minimap_edge(
                        u,
                        v,
                        pu,
                        pv,
                        cfg.minimap.zoom,
                        cfg.minimap.heading_up,
                        snap.player_yaw_deg,
                        rect,
                        10.0,
                    ) {
                        if is_edge {
                            let col = Color::from_hex(&p.ping.color_hex, 0.96 * fade);
                            ctx.fill_circle(sx, sy, 5.8, 14, col.with_alpha(0.28 * fade));
                            ctx.stroke_circle(sx, sy, 5.8, 1.0, 14, col.with_alpha(0.85 * fade));
                            ctx.draw_chevron(sx, sy, bearing_rad, 4.8, col, palette::OUTLINE.with_alpha(fade));
                        } else {
                            draw_map_ping_pin(ctx, sx, sy, 0.65, fade, p, false);
                        }
                    }
                } else if let Some([sx, sy]) = project_to_minimap_marker(
                    u,
                    v,
                    pu,
                    pv,
                    cfg.minimap.zoom,
                    cfg.minimap.heading_up,
                    snap.player_yaw_deg,
                    rect,
                    10.0,
                ) {
                    draw_map_ping_pin(ctx, sx, sy, 0.65, fade, p, false);
                }
            }
        }

        // Local player heading & look line
        let arrow_rad = coords::yaw_to_screen_angle_rad(snap.player_yaw_deg, rot_rad);
        let cam_rad = coords::yaw_to_screen_angle_rad(snap.camera_yaw_deg, rot_rad);
        ctx.draw_line(cx, cy, cx + cam_rad.cos() * 14.0, cy + cam_rad.sin() * 14.0, 1.5, palette::ARK_HIGHLIGHT.with_alpha(0.45));
        ctx.draw_chevron(cx, cy, arrow_rad, 6.5, palette::ARK_HEADER_TEXT, palette::OUTLINE);

        // Authentic ARK translucent cyan-teal bezel (`BorderBg` + `BaseBorderNormal` or circular compass ring)
        let base_rot = if cfg.minimap.heading_up {
            -(snap.player_yaw_deg + 90.0).to_radians()
        } else {
            0.0
        };
        if circular {
            // Crisp cyan-teal ARK circular compass ring (`#117F9A` rim + `#80E7FF` outer glow)
            ctx.stroke_circle(cx, cy, radius + 1.0, 3.6, 64, Color::hex(0x001D29, 0.78));
            ctx.stroke_circle(cx, cy, radius, 2.2, 64, palette::ARK_RIM);
            ctx.stroke_circle(cx, cy, radius + 1.4, 1.1, 64, palette::ARK_HIGHLIGHT.with_alpha(0.58));
            ctx.stroke_circle(cx, cy, radius - 2.0, 1.0, 64, palette::ARK_HIGHLIGHT.with_alpha(0.38));
            for (ang, major) in [
                (-std::f32::consts::FRAC_PI_2, true),
                (0.0, false),
                (std::f32::consts::FRAC_PI_2, false),
                (std::f32::consts::PI, false),
            ] {
                let a = ang + base_rot;
                let (s, c) = a.sin_cos();
                let r0 = radius - 3.5;
                let r1 = radius + 2.5;
                let col = if major { palette::ARK_HIGHLIGHT } else { palette::ARK_RIM };
                ctx.draw_line(cx + c * r0, cy + s * r0, cx + c * r1, cy + s * r1, if major { 2.0 } else { 1.4 }, col);
            }
        } else {
            // Subtle inner dark vignette strip along minimap edges
            ctx.stroke_rect(x + 1.0, y + 1.0, size - 2.0, size - 2.0, 4.0, Color::hex(0x00141E, 0.42));
            ctx.draw_nine_slice(x - 2.0, y - 2.0, size + 4.0, size + 4.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.88), tex_ref(ArkUiTex::BorderBg));
            ctx.draw_nine_slice(x - 1.0, y - 1.0, size + 2.0, size + 2.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.78), tex_ref(ArkUiTex::BaseBorderNormal));
            ctx.stroke_rect(x, y, size, size, 1.0, palette::ARK_HIGHLIGHT.with_alpha(0.35));
        }
        // Subtle ARK compass ticks (`N / E / S / W`) in shadowed `#80E7FF`
        for (lbl, ang, col) in [
            ("N", -std::f32::consts::FRAC_PI_2, palette::ARK_HEADER_TEXT),
            ("E", 0.0, palette::ARK_MUTED_TEXT),
            ("S", std::f32::consts::FRAC_PI_2, palette::ARK_MUTED_TEXT),
            ("W", std::f32::consts::PI, palette::ARK_MUTED_TEXT),
        ] {
            let a = ang + base_rot;
            let dist_r = if circular { radius - 12.0 } else { radius - 11.0 };
            let lx = (cx + a.cos() * dist_r).clamp(x + 9.0, x + size - 9.0);
            let ly = (cy + a.sin() * dist_r).clamp(y + 9.0, y + size - 9.0);
            ctx.draw_styled_text(lx, ly, lbl, TextStyle::UiSemiBold, FontKind::Small, 0.68, col, TextAlign::Center, true);
        }

        // Runtime-only unlocked minimap edit chrome (0 extra widgets while locked!)
        if self.minimap_unlocked {
            ctx.draw_nine_slice(
                x - 3.0,
                y - 3.0,
                size + 6.0,
                size + 6.0,
                4.0,
                Color::rgba(1.0, 1.0, 1.0, 0.92),
                tex_ref(ArkUiTex::PanelBorderHighlight),
            );
            draw_dashed_rect(ctx, x - 4.0, y - 4.0, size + 8.0, size + 8.0, 8.0, 5.0, 1.4, palette::ARK_HIGHLIGHT.with_alpha(0.80));
            if circular {
                ctx.stroke_circle(cx, cy, radius + 3.0, 1.5, 64, palette::ARK_HIGHLIGHT.with_alpha(0.70));
            }

            // Two compact ARK-styled corner pills on the edit frame (`SQUARE`/`CIRCLE` + `LOCK`)
            let shape_lbl = if circular { "CIRCLE" } else { "SQUARE" };
            self.draw_btn(ctx, x + 4.0, y + 4.0, 52.0, 18.0, shape_lbl, circular, HitId::MiniEditShape);
            self.draw_btn(ctx, x + size - 46.0, y + 4.0, 42.0, 18.0, "LOCK", false, HitId::MiniEditLock);

            // Subtle size readout at bottom-left
            ctx.draw_styled_text(
                x + 6.0,
                y + size - 11.0,
                &format!("{:.0}px", size),
                TextStyle::StatValue,
                FontKind::Small,
                0.66,
                palette::ARK_HEADER_TEXT,
                TextAlign::Left,
                true,
            );

            // Bottom-right corner resize grip handle (`18x18 px`)
            let grip = 18.0;
            let gx = x + size - grip;
            let gy = y + size - grip;
            self.last_minimap_resize_hit = [gx, gy, grip, grip];
            let grip_hover = self.resizing_minimap || point_in_rect(self.cursor[0], self.cursor[1], gx, gy, grip, grip);
            let grip_bg = if grip_hover { palette::ARK_BTN_PRESSED } else { palette::ARK_BTN_NORMAL.with_alpha(0.88) };
            let grip_fg = if grip_hover { palette::ARK_HIGHLIGHT } else { palette::ARK_UI_TEXT };
            ctx.fill_rect(gx, gy, grip, grip, grip_bg);
            ctx.stroke_rect(gx, gy, grip, grip, 1.0, grip_fg.with_alpha(0.85));
            // 3 diagonal resize grip lines
            for off in [5.0f32, 9.5, 14.0] {
                ctx.draw_line(
                    gx + grip - off,
                    gy + grip - 2.0,
                    gx + grip - 2.0,
                    gy + grip - off,
                    1.3,
                    grip_fg,
                );
            }
        } else {
            self.last_minimap_resize_hit = [0.0; 4];
        }

        draw_minimap_widgets(ctx, snap, &cfg.widgets, x, y + size, size);
    }

    /// Compact, translucent Hold-`M` condensed glance map (~52% viewport height, non-interactive,
    /// zero toolbar/Settings/Spawns chrome) so the player keeps moving, flying, and looking freely.
    #[allow(clippy::too_many_arguments)]
    fn draw_glance_map(
        &mut self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        let side = (ctx.clip_y * 0.52).min(ctx.clip_x * 0.48).clamp(300.0, 580.0);
        let map_x = ((ctx.clip_x - side) * 0.5).floor();
        let map_y = ((ctx.clip_y - side) * 0.5).floor();
        self.last_panel_rect = [map_x, map_y, side, side];
        let [pu, pv] = snap.gps.world_to_uv(snap.player_pos[0], snap.player_pos[1]);
        let vp = FullMapViewport {
            x: map_x,
            y: map_y,
            w: side,
            h: side,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        self.last_viewport = vp;

        let alpha = (cfg.fullmap.opacity * 0.88).clamp(0.40, 0.82);
        draw_ark_panel(ctx, map_x - 4.0, map_y - 4.0, side + 8.0, side + 8.0, (alpha * 0.92).max(0.45), true);

        if let Some(tex_ref) = extras.force_map_tile_tex {
            ctx.draw_textured_rect(map_x, map_y, side, side, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, alpha), tex_ref);
        } else {
            let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res);
            if tile.tex_res >= 0x10000 {
                let (tu, tv, thw, thh) = remap_tile_uv(0.5, 0.5, 0.5, tile.meta);
                ctx.draw_textured_rect(
                    map_x,
                    map_y,
                    side,
                    side,
                    tu,
                    tv,
                    thw,
                    thh,
                    0.0,
                    Color::rgba(1.0, 1.0, 1.0, alpha),
                    TextureRef::MapTile { native_res: tile.tex_res },
                );
            } else {
                draw_fullmap_vector_grid(ctx, vp);
            }
        }

        let layers = cfg.fullmap_layers;
        if layers.show_grid {
            draw_fullmap_gps_ticks(ctx, vp, snap);
        }
        ctx.draw_nine_slice(map_x, map_y, side, side, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.65), tex_ref(ArkUiTex::BaseBorderNormal));

        if layers.show_regions {
            let placed = regions::layout_fullmap_regions(&snap.map_name, snap.gps, vp.x, vp.y, vp.w, vp.h, 0.5, 0.5, 1.0);
            regions::draw_region_labels(ctx, &placed);
        }
        if layers.drawings {
            let clip = [map_x + 1.0, map_y + 1.0, map_x + side - 1.0, map_y + side - 1.0];
            for stroke in strokes {
                if !should_display_shared(stroke.scope, stroke.owner_steam_id, stroke.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let col = Color::from_hex(&stroke.color_hex, 0.90);
                let pts: Vec<[f32; 2]> = stroke
                    .points
                    .iter()
                    .map(|p| uv_to_fullmap_screen(p[0] as f32 / 10_000.0, p[1] as f32 / 10_000.0, vp))
                    .collect();
                draw_styled_stroke(ctx, &pts, Some(clip), (stroke.width_px * 0.8).max(1.3), col, 0.65);
            }
        }
        if layers.obelisks {
            for lm in &atlas.landmarks {
                if lm.kind != LandmarkKind::Obelisk {
                    continue;
                }
                let (wx, wy) = snap.gps.lat_lon_to_world(lm.lat, lm.lon);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 6.0, map_y + 6.0, side - 12.0, side - 12.0) {
                    ctx.draw_marker_shape(sx, sy, 5.0, MarkerShape::Boss, Color::from_hex(&lm.color_hex, 0.94), palette::OUTLINE);
                }
            }
        }
        if layers.beds {
            for b in extras.beds {
                let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 6.0, map_y + 6.0, side - 12.0, side - 12.0) {
                    let btex = if b.is_ready() { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
                    ctx.draw_ui_icon(sx - 8.0, sy - 8.0, 16.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 0.95), btex);
                }
            }
        }
        for ent in entities {
            if !entity_visible(ent, layers) {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(ent.world[0], ent.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
            if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                draw_entity_pin(ctx, sx, sy, ent, false);
            }
        }
        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else {
                    continue;
                };
                let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    ctx.draw_chevron(sx, sy, p.yaw_deg.to_radians(), 5.5, col, palette::OUTLINE);
                    ctx.draw_text_centered(sx, sy - 11.0, &p.name, FontKind::Small, 0.70, col, true, false);
                }
            }
        }
        if layers.waypoints || layers.death_bags {
            for wp in waypoints {
                if wp.is_death && !layers.death_bags {
                    continue;
                }
                if !wp.is_death && !layers.waypoints {
                    continue;
                }
                if !wp.display.contains(WaypointDisplay::MAP_ICON) && !wp.is_death {
                    continue;
                }
                if !wp.is_death
                    && !should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend)
                {
                    continue;
                }
                let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    if wp.is_death {
                        ctx.draw_ui_icon(sx - 10.0, sy - 10.0, 20.0, 20.0, Color::rgba(1.0, 1.0, 1.0, 0.96), ArkUiTex::IconPlayerCorpse);
                    } else {
                        draw_unified_waypoint_icon(ctx, sx, sy, wp, 7.0);
                    }
                }
            }
        }
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                    draw_map_ping_pin(ctx, sx, sy, 0.78, fade, p, false);
                }
            }
        }

        // Local player chevron
        let [psx, psy] = uv_to_fullmap_screen(pu, pv, vp);
        if point_in_rect(psx, psy, map_x, map_y, side, side) {
            ctx.draw_chevron(psx, psy, snap.player_yaw_deg.to_radians(), 7.5, palette::TEXT_PRIMARY, palette::OUTLINE);
        }

        // Minimal non-intrusive caption inside map corners (no toolbar chrome)
        let pretty_map = match snap.map_name.as_str() {
            "TheIsland" => "THE ISLAND",
            other => other,
        };
        regions::draw_outlined_label(
            ctx,
            map_x + side * 0.5,
            map_y + 12.0,
            &format!("{}  •  {:.1}, {:.1}", pretty_map.to_ascii_uppercase(), snap.lat, snap.lon),
            TextStyle::HeaderGoBold,
            FontKind::Small,
            0.76,
            palette::ARK_HEADER_TEXT,
            Color::hex(0x000000, 0.80),
            TextAlign::Center,
            true,
        );
        regions::draw_outlined_label(
            ctx,
            map_x + side - 8.0,
            map_y + side - 10.0,
            "Release M to close",
            TextStyle::HudShadowed,
            FontKind::Small,
            0.64,
            Color::hex(0xD8F6FF, 0.78),
            Color::hex(0x000000, 0.75),
            TextAlign::Right,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_full_map(
        &mut self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        // Fixed-frame centered map anchor: toggling Settings or Spawns side-drawers NEVER shifts
        // the map canvas or top toolbar sideways.
        let frac = cfg.fullmap.screen_fraction.clamp(0.45, 0.90);
        let top_bar_h = 30.0;
        let sub_bar_h = if self.draw_mode || self.selected_wp_id.is_some() { 28.0 } else { 0.0 };
        let map_side = (ctx.clip_y * frac)
            .min(ctx.clip_x * 0.62)
            .min((ctx.clip_y - 24.0 - top_bar_h - sub_bar_h).max(260.0))
            .max(360.0);
        let map_w = map_side.min((ctx.clip_x - 24.0).max(260.0));
        let map_h = map_side;
        let map_x = ((ctx.clip_x - map_w) * 0.5).max(12.0).floor();
        let panel_h = top_bar_h + map_h + sub_bar_h;
        let py = ((ctx.clip_y - panel_h) * 0.5).max(12.0).floor();
        let map_y = py + top_bar_h;

        let left_avail = (map_x - 8.0).max(0.0);
        let right_avail = (ctx.clip_x - (map_x + map_w) - 8.0).max(0.0);
        let left_w = if self.spawns_open { 236.0f32.min(left_avail) } else { 0.0 };
        let right_w = if self.settings_open { 244.0f32.min(right_avail) } else { 0.0 };

        let px = map_x;
        let total_w = map_w;
        let total_h = panel_h;

        self.last_panel_rect = [px, py, total_w, total_h];
        self.clamp_pan();
        let vp = FullMapViewport {
            x: map_x,
            y: map_y,
            w: map_w,
            h: map_h,
            center_u: self.pan_u,
            center_v: self.pan_v,
            zoom: self.zoom,
        };
        self.last_viewport = vp;

        let alpha = cfg.fullmap.opacity.clamp(0.25, 1.0);
        // Authentic ARK translucent cyan-teal glass frame anchored strictly to the fixed map box
        draw_ark_panel(ctx, px, py, total_w, total_h, alpha.max(0.84), true);

        // Top ARK header bar (`GoBoldRegular30` uppercase map title + `SplittingLine` divider)
        draw_ark_divider(ctx, px + 8.0, py + top_bar_h, total_w - 16.0);

        // Right-aligned toolbar buttons (computed first so the left title never overlaps them)
        let mut bx = px + total_w - 6.0;
        let esp_lbl = format!("ESP: {}", cfg.player_overlay_mode.label());
        if self.interactive {
            let buttons: [(&str, HitId, bool, f32); 7] = [
                ("Close", HitId::TopClose, false, 42.0),
                ("Walk", HitId::TopInteractive, false, 44.0),
                ("Settings", HitId::TopSettings, self.settings_open, 56.0),
                ("Spawns", HitId::TopSpawns, self.spawns_open, 52.0),
                ("Draw", HitId::TopDraw, self.draw_mode, 40.0),
                (&esp_lbl, HitId::TopPlayersMode, cfg.player_overlay_mode.esp_enabled(), 62.0),
                (
                    if cfg.fullmap.imagery == MapImageryMode::Terrain { "Terrain" } else { "Map" },
                    HitId::TopTerrain,
                    cfg.fullmap.imagery == MapImageryMode::Terrain,
                    48.0,
                ),
            ];
            for (label, hid, active, bw) in buttons {
                bx -= bw;
                self.draw_btn(ctx, bx, py + 4.0, bw, 22.0, label, active, hid);
                bx -= 4.0;
            }
            if total_w >= 680.0 {
                let unlock_w = 50.0;
                bx -= unlock_w;
                let unlock_lbl = if self.minimap_unlocked { "Lock" } else { "Unlock" };
                self.draw_btn(ctx, bx, py + 4.0, unlock_w, 22.0, unlock_lbl, self.minimap_unlocked, HitId::TopUnlockMinimap);
                bx -= 4.0;
            }
            let skull_w = 24.0;
            bx -= skull_w;
            self.draw_skull_btn(ctx, bx, py + 4.0, skull_w, 22.0, self.suicide_modal.open);
        } else {
            // Walk/Glance pass-through mode: quiet badge explaining how to re-enable cursor
            regions::draw_outlined_label(
                ctx,
                bx - 4.0,
                py + top_bar_h * 0.5,
                "[Tab] Cursor   |   [M] Close",
                TextStyle::UiSemiBold,
                FontKind::Small,
                0.72,
                palette::ARK_MUTED_TEXT,
                Color::hex(0x000000, 0.78),
                TextAlign::Right,
                true,
            );
            bx -= 170.0;
        }

        let title_avail = (bx - (px + 12.0)).max(0.0);
        let pretty_map = match snap.map_name.as_str() {
            "TheIsland" => "THE ISLAND",
            other => other,
        };
        let (la, lo) = if let Some((cu, cv)) = fullmap_screen_to_uv(self.cursor[0], self.cursor[1], vp) {
            let (wx, wy) = snap.gps.uv_to_world(cu, cv);
            snap.gps.world_to_lat_lon(wx, wy)
        } else {
            (snap.lat, snap.lon)
        };
        let cursor_label = if title_avail >= 210.0 {
            format!("{}  •  {la:04.1}, {lo:04.1}  •  {:.1}x", pretty_map.to_ascii_uppercase(), self.zoom)
        } else if title_avail >= 110.0 {
            format!("{la:04.1}, {lo:04.1}  •  {:.1}x", self.zoom)
        } else if title_avail >= 52.0 {
            format!("{la:.0},{lo:.0}")
        } else {
            String::new()
        };
        if !cursor_label.is_empty() {
            ctx.draw_styled_text(
                px + 12.0,
                py + top_bar_h * 0.5,
                &cursor_label,
                TextStyle::HeaderGoBold,
                FontKind::Normal,
                0.80,
                palette::ARK_HEADER_TEXT,
                TextAlign::Left,
                true,
            );
        }

        // Map imagery or clean vector grid
        let uv_half = (0.5 / self.zoom.max(1.0)).min(0.5);
        if let Some(tex_ref) = extras.force_map_tile_tex {
            ctx.draw_textured_rect(
                map_x,
                map_y,
                map_w,
                map_h,
                self.pan_u,
                self.pan_v,
                uv_half,
                uv_half,
                0.0,
                Color::rgba(1.0, 1.0, 1.0, alpha),
                tex_ref,
            );
        } else {
            let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res);
            if tile.tex_res >= 0x10000 {
                let (tu, tv, thw, thh) = remap_tile_uv(self.pan_u, self.pan_v, uv_half, tile.meta);
                ctx.draw_textured_rect(
                    map_x,
                    map_y,
                    map_w,
                    map_h,
                    tu,
                    tv,
                    thw,
                    thh,
                    0.0,
                    Color::rgba(1.0, 1.0, 1.0, alpha),
                    TextureRef::MapTile { native_res: tile.tex_res },
                );
            } else {
                draw_fullmap_vector_grid(ctx, vp);
            }
        }

        let layers = cfg.fullmap_layers;

        if layers.show_grid {
            draw_fullmap_gps_ticks(ctx, vp, snap);
        }
        // Subtle ARK `BaseBorderNormal` framing the official map canvas
        ctx.draw_nine_slice(map_x, map_y, map_w, map_h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.72), tex_ref(ArkUiTex::BaseBorderNormal));

        if layers.spawns || layers.resources {
            self.draw_spawn_overlays_fullmap(ctx, snap, atlas, vp, layers.spawns, layers.resources);
        }

        // Dynamic toggleable Region & Landmark Labels (horizontal, crisp shadowed ARK typography,
        // drawn beneath interactive beds/players/waypoints so clickable pins stay unobstructed)
        if layers.show_regions {
            let placed = regions::layout_fullmap_regions(
                &snap.map_name,
                snap.gps,
                vp.x,
                vp.y,
                vp.w,
                vp.h,
                vp.center_u,
                vp.center_v,
                vp.zoom,
            );
            regions::draw_region_labels(ctx, &placed);
        }

        // Drawings (clipped smoothly to map rect with dark casing + round joins + eraser hover highlight)
        if layers.drawings {
            let clip = [map_x + 1.0, map_y + 1.0, map_x + map_w - 1.0, map_y + map_h - 1.0];
            for stroke in strokes {
                if !should_display_shared(stroke.scope, stroke.owner_steam_id, stroke.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let hovered_erase = self.draw_mode
                    && self.draw_tool == DrawTool::Eraser
                    && self.hovered_stroke_id.as_deref() == Some(stroke.id.as_str());
                let (col, width) = if hovered_erase {
                    (Color::hex(0xFF5A5F, 0.98), stroke.width_px + 1.5)
                } else {
                    (Color::from_hex(&stroke.color_hex, 0.94), stroke.width_px)
                };
                let pts: Vec<[f32; 2]> = stroke
                    .points
                    .iter()
                    .map(|p| uv_to_fullmap_screen(p[0] as f32 / 10_000.0, p[1] as f32 / 10_000.0, vp))
                    .collect();
                draw_styled_stroke(ctx, &pts, Some(clip), width, col, 0.70);
            }
            if !self.active_stroke.is_empty() {
                let col = Color::from_hex(COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()], 0.96);
                let pts: Vec<[f32; 2]> = self
                    .active_stroke
                    .iter()
                    .map(|p| uv_to_fullmap_screen(p[0] / 10_000.0, p[1] / 10_000.0, vp))
                    .collect();
                draw_styled_stroke(ctx, &pts, Some(clip), self.draw_width, col, 0.70);
            }
            if self.draw_mode
                && self.draw_tool == DrawTool::Eraser
                && self.is_cursor_active()
                && self.point_in_map_canvas(self.cursor[0], self.cursor[1])
            {
                let [cx, cy] = self.cursor;
                ctx.fill_circle(cx, cy, 12.0, 20, Color::hex(0xFF5A5F, 0.14));
                ctx.stroke_circle(cx, cy, 12.0, 1.5, 20, Color::hex(0xFF6B6B, 0.85));
            }
        }

        // Landmarks
        if layers.obelisks || layers.caves {
            for lm in &atlas.landmarks {
                let show = match lm.kind {
                    LandmarkKind::Obelisk => layers.obelisks,
                    LandmarkKind::Cave => layers.caves,
                };
                if !show {
                    continue;
                }
                let (wx, wy) = snap.gps.lat_lon_to_world(lm.lat, lm.lon);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if !point_in_rect(sx, sy, map_x + 6.0, map_y + 6.0, map_w - 12.0, map_h - 12.0) {
                    continue;
                }
                let shape = if lm.kind == LandmarkKind::Obelisk { MarkerShape::Boss } else { MarkerShape::Cave };
                ctx.draw_marker_shape(sx, sy, 6.0, shape, Color::from_hex(&lm.color_hex, 0.96), palette::OUTLINE);
                if lm.kind == LandmarkKind::Obelisk || self.zoom >= 1.6 {
                    ctx.draw_text_centered(sx, sy + 11.0, &lm.name, FontKind::Small, 0.72, palette::TEXT_PRIMARY, true, false);
                }
            }
        }

        // Clickable Beds on full map (real ARK `IconBedSelected` / `IconBedUnavailable`)
        if layers.beds {
            for b in extras.beds {
                let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if !point_in_rect(sx, sy, map_x + 6.0, map_y + 6.0, map_w - 12.0, map_h - 12.0) {
                    continue;
                }
                let ready = b.is_ready();
                let col = if ready { palette::BED } else { palette::ARK_MUTED_TEXT };
                let hovered = (self.cursor[0] - sx).powi(2) + (self.cursor[1] - sy).powi(2) <= 15.0 * 15.0;
                if hovered {
                    ctx.stroke_circle(sx, sy, 13.0, 1.5, 24, palette::ARK_HIGHLIGHT);
                }
                let btex = if ready { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
                ctx.draw_ui_icon(sx - 11.0, sy - 11.0, 22.0, 22.0, Color::rgba(1.0, 1.0, 1.0, 0.98), btex);
                let lbl = if ready {
                    b.name.clone()
                } else {
                    format!("{} ({})", b.name, b.cooldown_label())
                };
                ctx.draw_styled_text(sx, sy + 14.0, &lbl, TextStyle::UiSemiBold, FontKind::Small, 0.70, col, TextAlign::Center, false);
            }
        }

        // Legacy entity pins
        for ent in entities {
            if !entity_visible(ent, layers) {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(ent.world[0], ent.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
            if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                draw_entity_pin(ctx, sx, sy, ent, true);
            }
        }

        // Live players on full map (right-clickable! per-player tribe/ally/friend coloring & filtering)
        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else {
                    continue;
                };
                let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if !point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                    continue;
                }
                let key = if p.steam_id != 0 { p.steam_id } else { p.pid as u64 };
                if self.following_player_id == Some(key) || self.tracked_player_key == Some(key) {
                    ctx.stroke_circle(sx, sy, 11.0, 1.5, 24, palette::ACCENT_AMBER);
                }
                ctx.draw_chevron(sx, sy, p.yaw_deg.to_radians(), 6.2, col, palette::OUTLINE);
                ctx.draw_text_centered(sx, sy - 13.0, &p.name, FontKind::Small, 0.74, col, true, false);
            }
        }

        // Waypoints & Death Bags (independent layer toggles)
        if layers.waypoints || layers.death_bags {
            for wp in waypoints {
                if wp.is_death && !layers.death_bags {
                    continue;
                }
                if !wp.is_death && !layers.waypoints {
                    continue;
                }
                if !wp.display.contains(WaypointDisplay::MAP_ICON) && !wp.is_death {
                    continue;
                }
                if !wp.is_death
                    && !should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend)
                {
                    continue;
                }
                let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if !point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                    continue;
                }
                let selected = self.selected_wp_id.as_deref() == Some(wp.id.as_str());
                if selected {
                    ctx.stroke_circle(sx, sy, 14.0, 1.5, 24, palette::ARK_HIGHLIGHT);
                }
                if wp.is_death {
                    ctx.draw_ui_icon(sx - 12.0, sy - 12.0, 24.0, 24.0, Color::rgba(1.0, 1.0, 1.0, 0.98), ArkUiTex::IconPlayerCorpse);
                    let near_bag = self.interactive
                        && (selected
                            || (self.cursor[0] - sx).powi(2) + (self.cursor[1] - sy).powi(2) <= 30.0 * 30.0);
                    if near_bag {
                        let dx = sx + 12.0;
                        let dy = sy - 12.0;
                        let ds = 13.0;
                        let hover_x = point_in_rect(self.cursor[0], self.cursor[1], dx, dy, ds, ds);
                        let x_col = if hover_x {
                            palette::DEATH_SKULL
                        } else {
                            Color::hex(0xE8EEF5, 0.88)
                        };
                        let idx = self.death_dismiss_ids.len();
                        self.death_dismiss_ids.push(wp.id.clone());
                        ctx.draw_line(dx + 3.0, dy + 3.0, dx + ds - 3.0, dy + ds - 3.0, 1.6, x_col);
                        ctx.draw_line(dx + ds - 3.0, dy + 3.0, dx + 3.0, dy + ds - 3.0, 1.6, x_col);
                        self.hit_boxes.push(HitBox { x: dx, y: dy, w: ds, h: ds, id: HitId::DismissDeathBag(idx) });
                    }
                } else {
                    draw_unified_waypoint_icon(ctx, sx, sy, wp, 8.5);
                }
                let wcol = if wp.is_death { palette::DEATH_SKULL } else { palette::ARK_UI_TEXT };
                ctx.draw_styled_text(sx, sy - 17.0, &wp.name, TextStyle::UiSemiBold, FontKind::Small, 0.76, wcol, TextAlign::Center, false);
            }
        }

        // Pings (including live moving creature pings!)
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                    let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                    draw_map_ping_pin(ctx, sx, sy, 0.9, fade, p, true);
                }
            }
        }

        // Local player marker
        let [pu, pv] = snap.gps.world_to_uv(snap.player_pos[0], snap.player_pos[1]);
        let [psx, psy] = uv_to_fullmap_screen(pu, pv, vp);
        if point_in_rect(psx, psy, map_x, map_y, map_w, map_h) {
            ctx.draw_chevron(psx, psy, snap.player_yaw_deg.to_radians(), 8.0, palette::TEXT_PRIMARY, palette::OUTLINE);
        }

        let hint = if self.draw_mode {
            match self.draw_tool {
                DrawTool::Pen => "Left-drag: draw  |  Right-drag: pan  |  Right-click stroke: erase  |  Ctrl+Z/Y",
                DrawTool::Line => "Left-drag: line  |  Right-drag: pan  |  Right-click stroke: erase  |  Ctrl+Z/Y",
                DrawTool::Eraser => "Left-click/drag: erase  |  Right-drag: pan  |  Ctrl+Z/Y: undo/redo",
            }
        } else if self.is_admin_session || extras.is_admin || snap.is_admin {
            "Click bed: teleport  |  Right-click map: teleport / pin  |  Right-click player: actions"
        } else {
            "Click bed: wake up  |  Right-click player: actions  |  Right-click map: waypoint  |  WASD: walk"
        };
        regions::draw_outlined_label(
            ctx,
            map_x + map_w - 8.0,
            map_y + 10.0,
            hint,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.66,
            Color::hex(0xD8F6FF, 0.80),
            Color::hex(0x000000, 0.75),
            TextAlign::Right,
            true,
        );

        // Optional bottom sub-bar (Draw controls or selected Waypoint editor with Map/World/Beam/Arrow toggles)
        if sub_bar_h > 0.0 {
            let sy = map_y + map_h;
            draw_ark_box(ctx, px + 2.0, sy, total_w - 4.0, sub_bar_h, false);
            if self.draw_mode {
                self.draw_drawing_bar(ctx, px + 8.0, sy + 4.0, total_w - 16.0);
            } else if let Some(wp) = self.selected_wp_id.as_deref().and_then(|id| waypoints.iter().find(|w| w.id == id)) {
                self.draw_waypoint_bar(ctx, px + 8.0, sy + 4.0, total_w - 16.0, wp);
            }
        }

        // Side drawers attach outside the fixed centered map frame without shifting it
        if self.spawns_open && left_w >= 120.0 {
            let sx = map_x - left_w - 4.0;
            draw_ark_panel(ctx, sx, py, left_w, total_h, alpha.max(0.86), false);
            self.draw_spawns_drawer(ctx, sx, map_y, left_w, map_h, atlas, cfg.minimap_layers.spawns);
        }
        if self.settings_open && right_w >= 120.0 {
            let rx = map_x + map_w + 4.0;
            draw_ark_panel(ctx, rx, py, right_w, total_h, alpha.max(0.86), false);
            self.draw_settings_drawer(ctx, rx, map_y, right_w, map_h, cfg);
        } else {
            self.last_fps_slider_rect = [0.0; 4];
        }
    }

    fn draw_skull_btn(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, active: bool) {
        let hover = self.is_cursor_active()
            && self.cursor[0] >= x
            && self.cursor[0] <= x + w
            && self.cursor[1] >= y
            && self.cursor[1] <= y + h;
        let st = if active {
            ArkBtnState::Pressed
        } else if hover {
            ArkBtnState::Hover
        } else {
            ArkBtnState::Normal
        };
        draw_ark_button(ctx, x, y, w, h, "", st, true, 0.72);
        ctx.draw_ui_icon(x + (w - 14.0) * 0.5, y + (h - 14.0) * 0.5, 14.0, 14.0, Color::hex(0xFFE5E5, 1.0), ArkUiTex::SkullIcon);
        self.hit_boxes.push(HitBox { x, y, w, h, id: HitId::TopSuicide });
    }

    fn draw_drawing_bar(&mut self, ctx: &mut DrawList, mut x: f32, y: f32, avail_w: f32) {
        let narrow = avail_w < 430.0;
        let compact = avail_w < 540.0;

        // Tool selector: Pen | Line | Eraser
        let (pen_lbl, line_lbl, erase_lbl, pen_w, line_w, erase_w, gap) = if narrow {
            ("P", "L", "E", 20.0, 20.0, 20.0, 2.0)
        } else if compact {
            ("Pen", "Line", "Erase", 28.0, 30.0, 38.0, 2.0)
        } else {
            ("Pen", "Line", "Eraser", 34.0, 36.0, 48.0, 3.0)
        };
        self.draw_btn(ctx, x, y, pen_w, 20.0, pen_lbl, self.draw_tool == DrawTool::Pen, HitId::DrawToolPen);
        x += pen_w + gap;
        self.draw_btn(ctx, x, y, line_w, 20.0, line_lbl, self.draw_tool == DrawTool::Line, HitId::DrawToolLine);
        x += line_w + gap;
        self.draw_btn(ctx, x, y, erase_w, 20.0, erase_lbl, self.draw_tool == DrawTool::Eraser, HitId::DrawToolEraser);
        x += erase_w + if compact { 4.0 } else { 6.0 };

        // 6 color swatches
        let (sw_sz, sw_step) = if narrow {
            (11.0, 13.0)
        } else if compact {
            (12.0, 15.0)
        } else {
            (14.0, 18.0)
        };
        let sw_y = y + (20.0 - sw_sz) * 0.5;
        for (i, hex) in COLOR_SWATCHES.iter().enumerate() {
            let active = i == self.draw_color_idx && self.draw_tool != DrawTool::Eraser;
            ctx.fill_rect(x, sw_y, sw_sz, sw_sz, Color::from_hex(hex, 1.0));
            let bcol = if active { palette::TEXT_PRIMARY } else { palette::BORDER };
            ctx.stroke_rect(x, sw_y, sw_sz, sw_sz, if active { 2.0 } else { 1.0 }, bcol);
            self.hit_boxes.push(HitBox { x, y: sw_y, w: sw_sz, h: sw_sz, id: HitId::DrawColor(i) });
            x += sw_step;
        }
        x += if compact { 3.0 } else { 4.0 };

        // Stroke width stepper: - 2.5 +
        let (pm_w, val_w) = if narrow {
            (15.0, 18.0)
        } else if compact {
            (16.0, 20.0)
        } else {
            (18.0, 24.0)
        };
        self.draw_btn(ctx, x, y, pm_w, 20.0, "-", false, HitId::DrawWidthMinus);
        x += pm_w + 1.0;
        ctx.draw_text_centered(
            x + val_w * 0.5,
            y + 10.0,
            &format!("{:.1}", self.draw_width),
            FontKind::Small,
            if narrow { 0.68 } else { 0.74 },
            palette::TEXT_PRIMARY,
            true,
            true,
        );
        x += val_w + 1.0;
        self.draw_btn(ctx, x, y, pm_w, 20.0, "+", false, HitId::DrawWidthPlus);
        x += pm_w + if compact { 4.0 } else { 6.0 };

        // Share scope button
        let scope_short = match self.draw_scope {
            ShareScope::Everyone => "All",
            ShareScope::Tribe => if narrow { "Trb" } else { "Tribe" },
            ShareScope::Friends => if narrow { "Frd" } else { "Friends" },
            ShareScope::Private => if narrow { "Prv" } else if compact { "Priv" } else { "Private" },
        };
        let (scope_lbl, scope_w) = if narrow {
            (scope_short.to_string(), 36.0)
        } else if compact {
            (scope_short.to_string(), 54.0)
        } else {
            (format!("Share: {scope_short}"), 86.0)
        };
        self.draw_btn(
            ctx,
            x,
            y,
            scope_w,
            20.0,
            &scope_lbl,
            self.draw_scope != ShareScope::Private,
            HitId::DrawScope,
        );
        x += scope_w + if compact { 3.0 } else { 6.0 };

        // Undo | Redo | Clear
        let (undo_lbl, redo_lbl, clr_lbl, undo_w, redo_w, clr_w) = if narrow {
            ("Und", "Red", "Clr", 28.0, 28.0, 28.0)
        } else if compact {
            ("Undo", "Redo", "Clr", 34.0, 34.0, 30.0)
        } else {
            ("Undo", "Redo", "Clear", 40.0, 40.0, 44.0)
        };
        self.draw_btn(ctx, x, y, undo_w, 20.0, undo_lbl, false, HitId::DrawUndo);
        x += undo_w + gap;
        self.draw_btn(ctx, x, y, redo_w, 20.0, redo_lbl, !self.redo_strokes.is_empty(), HitId::DrawRedo);
        x += redo_w + gap;
        self.draw_btn(ctx, x, y, clr_w, 20.0, clr_lbl, false, HitId::DrawClear);
    }

    fn draw_waypoint_bar(&mut self, ctx: &mut DrawList, mut x: f32, y: f32, avail_w: f32, wp: &Waypoint) {
        let compact = avail_w < 540.0;
        let name_w = if compact { 86.0 } else { 116.0 };
        let focused = self.text_focus == TextFocus::WaypointName && !wp.is_death;
        ctx.fill_rect(x, y, name_w, 20.0, palette::BG_PANEL);
        ctx.stroke_rect(x, y, name_w, 20.0, 1.0, if focused { palette::ACCENT } else { palette::BORDER });
        let max_chars = if compact { 10 } else { 15 };
        let txt = if focused {
            format!("{}_", truncate_chars(&wp.name, max_chars))
        } else {
            truncate_chars(&wp.name, max_chars)
        };
        ctx.draw_text(x + 5.0, y + 3.0, &txt, FontKind::Small, 0.74, palette::TEXT_PRIMARY);
        if !wp.is_death {
            self.hit_boxes.push(HitBox { x, y, w: name_w, h: 20.0, id: HitId::WpNameBox });
        }
        x += name_w + 4.0;

        if !wp.is_death {
            let icon_w = if compact { 44.0 } else { 54.0 };
            self.draw_btn(ctx, x, y, icon_w, 20.0, wp.icon.wire(), false, HitId::WpIconCycle);
            x += icon_w + 4.0;
            ctx.fill_rect(x, y + 2.0, 16.0, 16.0, Color::from_hex(&wp.color_hex, 1.0));
            ctx.stroke_rect(x, y + 2.0, 16.0, 16.0, 1.0, palette::BORDER);
            self.hit_boxes.push(HitBox { x, y, w: 16.0, h: 20.0, id: HitId::WpColorCycle });
            x += 20.0;
            let scope_w = if compact { 48.0 } else { 60.0 };
            self.draw_btn(ctx, x, y, scope_w, 20.0, wp.scope.label(), wp.scope != ShareScope::Private, HitId::WpScopeCycle);
            x += scope_w + 4.0;
        }

        // Independent per-waypoint display mode toggles: Map / World / Beam / Arrow
        let bw_m = if compact { 34.0 } else { 40.0 };
        let bw_w = if compact { 38.0 } else { 44.0 };
        let bw_b = if compact { 36.0 } else { 42.0 };
        let bw_a = if compact { 38.0 } else { 44.0 };
        let bw_d = if compact { 44.0 } else { 50.0 };
        self.draw_btn(ctx, x, y, bw_m, 20.0, "Map", wp.display.contains(WaypointDisplay::MAP_ICON), HitId::WpToggleMap);
        x += bw_m + 3.0;
        self.draw_btn(ctx, x, y, bw_w, 20.0, "World", wp.display.contains(WaypointDisplay::WORLD_MARKER), HitId::WpToggleWorld);
        x += bw_w + 3.0;
        self.draw_btn(ctx, x, y, bw_b, 20.0, "Beam", wp.display.contains(WaypointDisplay::LIGHT_BEAM), HitId::WpToggleBeam);
        x += bw_b + 3.0;
        self.draw_btn(ctx, x, y, bw_a, 20.0, "Arrow", wp.display.contains(WaypointDisplay::GUIDING_ARROW), HitId::WpToggleArrow);
        x += bw_a + 4.0;

        self.draw_btn(ctx, x, y, bw_d, 20.0, if wp.is_death { "Dismiss" } else { "Delete" }, false, HitId::WpDelete);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_spawns_drawer(
        &mut self,
        ctx: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        atlas: &MapAtlas,
        pinned_to_minimap: bool,
    ) {
        self.last_spawns_rect = [x, y, w, h];
        self.pin_spawns_to_minimap = pinned_to_minimap;
        draw_ark_box(ctx, x + 2.0, y, w - 4.0, h, false);

        let pad = 8.0;
        let iw = w - pad * 2.0;
        let mut cy = y + 8.0;

        let tw = (iw - 4.0) * 0.5;
        self.draw_btn(ctx, x + pad, cy, tw, 22.0, "DINOS", self.spawn_tab == SpawnTab::Dinos, HitId::SpawnTabDinos);
        self.draw_btn(ctx, x + pad + tw + 4.0, cy, tw, 22.0, "RESOURCES", self.spawn_tab == SpawnTab::Resources, HitId::SpawnTabResources);
        cy += 28.0;

        let focused = self.text_focus == TextFocus::SpawnSearch;
        draw_ark_box(ctx, x + pad, cy, iw, 22.0, focused);
        let search_txt = if self.spawn_search.is_empty() && !focused {
            "Search species or resource...".to_string()
        } else if focused {
            format!("{}_", self.spawn_search)
        } else {
            self.spawn_search.clone()
        };
        let scol = if self.spawn_search.is_empty() && !focused { palette::TEXT_MUTED } else { palette::TEXT_PRIMARY };
        ctx.draw_text(x + pad + 5.0, cy + 4.0, &search_txt, FontKind::Small, 0.78, scol);
        self.hit_boxes.push(HitBox { x: x + pad, y: cy, w: iw, h: 22.0, id: HitId::SpawnSearchBox });
        cy += 28.0;

        let has_active_overlay = self.selected_dino.is_some() || !self.active_resources.is_empty();
        if has_active_overlay {
            let clear_w = 50.0;
            let pin_w = (iw - clear_w - 4.0).max(80.0);
            self.draw_btn(
                ctx,
                x + pad,
                cy,
                pin_w,
                20.0,
                if pinned_to_minimap { "Pinned to Mini" } else { "Pin to Mini" },
                pinned_to_minimap,
                HitId::SpawnPinMinimap,
            );
            self.draw_btn(ctx, x + pad + pin_w + 4.0, cy, clear_w, 20.0, "Clear", false, HitId::SpawnClear);
        } else {
            self.draw_btn(
                ctx,
                x + pad,
                cy,
                iw,
                20.0,
                if pinned_to_minimap { "Pinned to Minimap" } else { "Pin to Minimap" },
                pinned_to_minimap,
                HitId::SpawnPinMinimap,
            );
        }
        cy += 23.0;

        let status_txt = if atlas.loaded_from_server {
            format!("{} dinos • {} resources", atlas.dinos.len(), atlas.resources.len())
        } else {
            "Loading live map data...".to_string()
        };
        ctx.draw_text(x + pad + 2.0, cy, &status_txt, FontKind::Small, 0.66, palette::TEXT_MUTED);
        cy += 14.0;

        let has_stat = self.spawn_tab == SpawnTab::Dinos && self.selected_dino.is_some();
        let stat_h = if has_stat { 92.0 } else { 0.0 };
        let scroll_bar_h = 22.0;
        let list_h = (y + h - cy - stat_h - scroll_bar_h - 10.0).max(40.0);
        let row_h = 22.0;
        let max_rows = (list_h / row_h).floor() as usize;

        match self.spawn_tab {
            SpawnTab::Dinos => {
                let matches = atlas.search_dinos(&self.spawn_search);
                let start = self.spawn_scroll.min(matches.len().saturating_sub(1));
                for &idx in matches.iter().skip(start).take(max_rows) {
                    let d = &atlas.dinos[idx];
                    let active = self.selected_dino == Some(idx);
                    let label = if d.wild_count > 0 {
                        format!("{} ({})", d.name, d.wild_count)
                    } else {
                        d.name.clone()
                    };
                    self.draw_list_row(ctx, x + pad, cy, iw, row_h - 2.0, &truncate_chars(&label, 26), active, HitId::SpawnItem(idx));
                    cy += row_h;
                }
                if let Some(d) = self.selected_dino.and_then(|i| atlas.dinos.get(i)) {
                    let sy = y + h - stat_h - 4.0;
                    draw_ark_box(ctx, x + pad, sy, iw, stat_h, false);
                    ctx.draw_styled_text(x + pad + 6.0, sy + 11.0, &truncate_chars(&d.name.to_ascii_uppercase(), 24), TextStyle::HeaderGoBold, FontKind::Small, 0.80, palette::ARK_HEADER_TEXT, TextAlign::Left, true);
                    let role = match (d.rideable, d.flyer) {
                        (true, true) => "Flyer",
                        (true, false) => "Rideable",
                        _ => "Unrideable",
                    };
                    let l1 = format!("{}  |  {}  |  Max {}", d.diet, role, d.max_level);
                    ctx.draw_text(x + pad + 6.0, sy + 22.0, &truncate_chars(&l1, 30), FontKind::Small, 0.72, palette::TEXT_MUTED);
                    let l2 = format!("Head x{:.1}  |  {}", d.head_mult, d.taming_method);
                    ctx.draw_text(x + pad + 6.0, sy + 37.0, &truncate_chars(&l2, 30), FontKind::Small, 0.72, palette::TEXT_MUTED);
                    if !d.traps.is_empty() {
                        let trap_txt = format!("Trap: {}", d.traps);
                        ctx.draw_text(x + pad + 6.0, sy + 52.0, &truncate_chars(&trap_txt, 30), FontKind::Small, 0.72, palette::TEXT_PRIMARY);
                    }
                    if !d.egg_temp.is_empty() {
                        let egg_txt = format!("Egg: {}", d.egg_temp);
                        ctx.draw_text(x + pad + 6.0, sy + 67.0, &truncate_chars(&egg_txt, 30), FontKind::Small, 0.72, palette::TEXT_MUTED);
                    }
                }
            }
            SpawnTab::Resources => {
                let matches = atlas.search_resources(&self.spawn_search);
                let start = self.spawn_scroll.min(matches.len().saturating_sub(1));
                for &idx in matches.iter().skip(start).take(max_rows) {
                    let r = &atlas.resources[idx];
                    let active = self.active_resources.contains(&r.id);
                    let label = if r.total_nodes > 0 {
                        format!("{} ({})", r.name, r.total_nodes)
                    } else {
                        r.name.clone()
                    };
                    self.draw_list_row(ctx, x + pad + 14.0, cy, iw - 14.0, row_h - 2.0, &truncate_chars(&label, 24), active, HitId::SpawnItem(idx));
                    ctx.fill_rect(x + pad, cy + 4.0, 10.0, 10.0, Color::from_hex(&r.color_hex, 0.95));
                    cy += row_h;
                }
            }
        }

        // Scroll buttons remain visible even when a dino stat card is open
        let sby = y + h - stat_h - scroll_bar_h - if has_stat { 6.0 } else { 2.0 };
        self.draw_btn(ctx, x + pad, sby, tw, 18.0, "Up", false, HitId::SpawnScrollUp);
        self.draw_btn(ctx, x + pad + tw + 4.0, sby, tw, 18.0, "Down", false, HitId::SpawnScrollDown);
    }

    fn draw_settings_drawer(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, cfg: &MapSettings) {
        draw_ark_box(ctx, x + 2.0, y, w - 4.0, h, false);

        let pad = 8.0;
        let iw = w - pad * 2.0;
        let mut cy = y + 8.0;

        self.draw_fps_cap_section(ctx, x + pad, &mut cy, iw, cfg);

        let tabs = [
            ("Map", SettingsTab::Map),
            ("Layers", SettingsTab::Layers),
            ("Pings", SettingsTab::Pings),
            ("HUD", SettingsTab::Hud),
            ("Perf", SettingsTab::Performance),
        ];
        let tw = (iw - 12.0) / 5.0;
        for (i, (lbl, tab)) in tabs.iter().enumerate() {
            self.draw_btn(ctx, x + pad + i as f32 * (tw + 3.0), cy, tw, 20.0, lbl, self.settings_tab == *tab, HitId::SetTab(*tab));
        }
        cy += 28.0;

        match self.settings_tab {
            SettingsTab::Performance => {
                if let Ok(choices) = performance_choices().lock() {
                    let note = if choices.1 { "Could not save changes" } else { "Applies next launch" };
                    ctx.draw_text(x + pad, cy, note, FontKind::Small, 0.74, palette::TEXT_MUTED);
                    cy += 20.0;
                    for (i, (label, _)) in ark_contracts::client_options::OPTIONS.iter().enumerate() {
                        self.draw_toggle_row(ctx, x + pad, &mut cy, iw, label, choices.0.0[i], HitId::PerformanceToggle(i));
                    }
                }
            }
            SettingsTab::Map => {
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Minimap", cfg.minimap.enabled, HitId::SetMinimapToggle);
                let shape_val = if cfg.minimap.shape == MinimapShape::Circle { "Circle" } else { "Square" };
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Shape", shape_val, HitId::SetMinimapShape);
                let half_btn = (iw - 4.0) * 0.5;
                let unlock_lbl = if self.minimap_unlocked { "Lock Minimap" } else { "Unlock Minimap" };
                self.draw_btn(ctx, x + pad, cy, half_btn, 18.0, unlock_lbl, self.minimap_unlocked, HitId::SetMinimapUnlock);
                self.draw_btn(ctx, x + pad + half_btn + 4.0, cy, half_btn, 18.0, "Reset Minimap", false, HitId::SetMinimapReset);
                cy += 21.0;
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Mini Size", &format!("{:.0}px", cfg.minimap.size_px), HitId::SetMinimapSizeMinus, HitId::SetMinimapSizePlus);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Mini Zoom", &format!("{:.1}x", cfg.minimap.zoom), HitId::SetMinimapZoomMinus, HitId::SetMinimapZoomPlus);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Mini Opacity", &format!("{:.0}%", cfg.minimap.opacity * 100.0), HitId::SetMinimapOpacityMinus, HitId::SetMinimapOpacityPlus);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Mini Names", cfg.minimap.show_player_names, HitId::SetMinimapNamesToggle);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Mini Edge Pins", cfg.minimap.show_edge_pins, HitId::SetMinimapEdgePinsToggle);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Rotation", if cfg.minimap.heading_up { "Heading" } else { "North-Up" }, HitId::SetMinimapRotation);
                let anchor_lbl = match cfg.minimap.anchor {
                    MinimapAnchor::TopRight => "Top-R",
                    MinimapAnchor::TopLeft => "Top-L",
                    MinimapAnchor::BottomRight => "Bot-R",
                    MinimapAnchor::BottomLeft => "Bot-L",
                };
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Corner", anchor_lbl, HitId::SetMinimapAnchor);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Mini View", if cfg.minimap.imagery == MapImageryMode::Terrain { "Terrain" } else { "Stylized" }, HitId::SetMinimapImagery);
                self.draw_btn(ctx, x + pad, cy, iw, 19.0, "Customize Minimap Layers ->", false, HitId::SetOpenLayersTab);
                cy += 24.0;
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Custom M Map", cfg.fullmap.enabled, HitId::SetFullmapToggle);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Map Opacity", &format!("{:.0}%", cfg.fullmap.opacity * 100.0), HitId::SetFullmapOpacityMinus, HitId::SetFullmapOpacityPlus);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Open Cursor", cfg.fullmap.open_interactive, HitId::SetFullmapInteractiveDefault);
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "3D Friend Tags",
                    cfg.player_overlay_mode.esp_enabled(),
                    HitId::SetPlayerOverlayMode,
                );
            }
            SettingsTab::Layers => {
                ctx.draw_text(x + pad, cy, "Layer", FontKind::Small, 0.74, palette::TEXT_MUTED);
                ctx.draw_text(x + pad + iw - 92.0, cy, "Mini", FontKind::Small, 0.74, palette::TEXT_MUTED);
                ctx.draw_text(x + pad + iw - 42.0, cy, "Full", FontKind::Small, 0.74, palette::TEXT_MUTED);
                cy += 16.0;
                for (i, name) in LayerFilter::layer_names().iter().enumerate() {
                    ctx.draw_text(x + pad, cy + 2.0, name, FontKind::Small, 0.74, palette::TEXT_PRIMARY);
                    let m_on = cfg.minimap_layers.get(i);
                    let f_on = cfg.fullmap_layers.get(i);
                    self.draw_btn(ctx, x + pad + iw - 96.0, cy, 42.0, 17.0, if m_on { "On" } else { "Off" }, m_on, HitId::SetLayerMini(i));
                    self.draw_btn(ctx, x + pad + iw - 48.0, cy, 44.0, 17.0, if f_on { "On" } else { "Off" }, f_on, HitId::SetLayerFull(i));
                    cy += 20.0;
                }
            }
            SettingsTab::Pings => {
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "World Pings", cfg.ping.enabled, HitId::SetPingEnabled);
                let pkey = vk_label(cfg.ping.key_vk);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Ping Key", &pkey, HitId::SetPingKeyCycle);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Ping Color", &cfg.ping.color_hex, HitId::SetPingColorCycle);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Duration", &format!("{}s", cfg.ping.duration_s), HitId::SetPingDurMinus, HitId::SetPingDurPlus);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Scale", &format!("{:.1}x", cfg.ping.scale), HitId::SetPingScaleMinus, HitId::SetPingScalePlus);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Edge Arrows", cfg.ping.show_offscreen_edge, HitId::SetPingEdgeToggle);
            }
            SettingsTab::Hud => {
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Coordinates", cfg.widgets.show_coords, HitId::SetHudCoords);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Day / Clock", cfg.widgets.show_clock, HitId::SetHudClock);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Biome Name", cfg.widgets.show_biome, HitId::SetHudBiome);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Temperature", cfg.widgets.show_temp, HitId::SetHudTemp);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Temp Unit", if cfg.widgets.use_fahrenheit { "F" } else { "C" }, HitId::SetHudFahrenheit);
            }
        }
    }

    fn draw_fps_cap_section(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, cfg: &MapSettings) {
        let val_text = fps_cap_label(cfg.fps_cap);
        let val_col = if cfg.fps_cap.is_some() {
            palette::ARK_HEADER_TEXT
        } else {
            palette::ARK_MUTED_TEXT
        };
        ctx.draw_styled_text(
            x,
            *cy + 7.0,
            "Frame Rate Cap",
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.76,
            palette::ARK_UI_TEXT,
            TextAlign::Left,
            true,
        );
        ctx.draw_styled_text(
            x + w,
            *cy + 7.0,
            &val_text,
            TextStyle::StatValue,
            FontKind::Small,
            0.76,
            val_col,
            TextAlign::Right,
            true,
        );
        *cy += 16.0;

        // Smooth ARK-native draggable slider (`30..=360` FPS + `Unlimited` at the right edge).
        let track_x = x + 4.0;
        let track_w = (w - 8.0).max(20.0);
        let track_h = 6.0;
        let hit_y = *cy;
        let hit_h = 18.0;
        let track_y = hit_y + (hit_h - track_h) * 0.5;
        self.last_fps_slider_rect = [track_x, hit_y, track_w, hit_h];

        let frac = fps_cap_to_slider_frac(cfg.fps_cap);
        ctx.fill_rect(track_x, track_y, track_w, track_h, palette::ARK_DURA_BG);
        if frac > 0.0 {
            let fill_w = ((track_w - 2.0) * frac).clamp(0.0, track_w - 2.0);
            if fill_w > 0.5 {
                ctx.fill_rect(track_x + 1.0, track_y + 1.0, fill_w, track_h - 2.0, palette::ARK_HUD_FILL);
            }
        }
        ctx.stroke_rect(track_x, track_y, track_w, track_h, 1.0, palette::ARK_RIM);

        // Subtle vertical tick at `360 FPS` marking the boundary to `Unlimited`.
        let cap_tick_x = track_x + track_w * FPS_SLIDER_CAP_MAX_FRAC;
        ctx.fill_rect(cap_tick_x, track_y - 1.0, 1.0, track_h + 2.0, palette::ARK_BEVEL);

        let hover = self.dragging_fps_slider
            || (self.is_cursor_active() && point_in_rect(self.cursor[0], self.cursor[1], x, hit_y, w, hit_h));
        let thumb_w = 8.0;
        let thumb_h = 14.0;
        let thumb_cx = (track_x + track_w * frac).clamp(track_x, track_x + track_w);
        let thumb_x = thumb_cx - thumb_w * 0.5;
        let thumb_y = hit_y + (hit_h - thumb_h) * 0.5;
        let thumb_col = if hover { palette::ARK_HIGHLIGHT } else { palette::ARK_UI_TEXT };
        ctx.fill_rect(thumb_x, thumb_y, thumb_w, thumb_h, thumb_col);
        ctx.stroke_rect(thumb_x, thumb_y, thumb_w, thumb_h, 1.0, palette::OUTLINE_DARK);
        self.hit_boxes.push(HitBox { x, y: hit_y, w, h: hit_h, id: HitId::SetFpsSlider });
        *cy += 20.0;

        // Compact one-click ARK preset buttons: `60 / 120 / 144 / 165 / 240 / Unl`.
        let gap = 2.0;
        let n = FPS_CAP_PRESETS.len() as f32;
        let bw = ((w - gap * (n - 1.0)) / n).max(16.0);
        for (i, &(cap, lbl)) in FPS_CAP_PRESETS.iter().enumerate() {
            let active = cfg.fps_cap == Some(cap);
            self.draw_btn(ctx, x + i as f32 * (bw + gap), *cy, bw, 18.0, lbl, active, HitId::SetFpsPreset(cap));
        }
        *cy += 22.0;

        draw_ark_divider(ctx, x, *cy, w);
        *cy += 6.0;
    }

    fn draw_spawn_overlays_fullmap(
        &self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        vp: FullMapViewport,
        show_spawns: bool,
        show_resources: bool,
    ) {
        if show_spawns {
            if let Some(d) = self.selected_dino.and_then(|i| atlas.dinos.get(i)) {
                for z in &d.zones {
                    let (wx1, wy1) = snap.gps.lat_lon_to_world(z.lat_min, z.lon_min);
                    let (wx2, wy2) = snap.gps.lat_lon_to_world(z.lat_max, z.lon_max);
                    let [u1, v1] = snap.gps.world_to_uv(wx1, wy1);
                    let [u2, v2] = snap.gps.world_to_uv(wx2, wy2);
                    let p1 = uv_to_fullmap_screen(u1, v1, vp);
                    let p2 = uv_to_fullmap_screen(u2, v2, vp);
                    let rx = p1[0].min(p2[0]).max(vp.x);
                    let ry = p1[1].min(p2[1]).max(vp.y);
                    let rx2 = p1[0].max(p2[0]).min(vp.x + vp.w);
                    let ry2 = p1[1].max(p2[1]).min(vp.y + vp.h);
                    if rx2 > rx && ry2 > ry {
                        ctx.fill_rect(rx, ry, rx2 - rx, ry2 - ry, z.rarity.color(0.28));
                        ctx.stroke_rect(rx, ry, rx2 - rx, ry2 - ry, 1.0, z.rarity.color(0.85));
                    }
                }
            }
        }
        if show_resources {
            for res in &atlas.resources {
                if !self.active_resources.contains(&res.id) {
                    continue;
                }
                let base = Color::from_hex(&res.color_hex, 0.45);
                let ring = Color::from_hex(&res.color_hex, 0.90);
                if !res.hotspots.is_empty() {
                    let zoom_k = vp.zoom.sqrt().clamp(1.0, 2.2);
                    for h in &res.hotspots {
                        let (wx, wy) = snap.gps.lat_lon_to_world(h.lat, h.lon);
                        let [u, v] = snap.gps.world_to_uv(wx, wy);
                        let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                        if point_in_rect(sx, sy, vp.x + 4.0, vp.y + 4.0, vp.w - 8.0, vp.h - 8.0) {
                            let r = (2.4 + (h.count as f32).sqrt().min(5.0) * 1.15) * zoom_k;
                            ctx.fill_circle(sx, sy, r, 14, base);
                            ctx.stroke_circle(sx, sy, r, 1.0, 14, ring);
                        }
                    }
                } else {
                    for &[lat2, lon2, dens] in &res.cells {
                        let (wx, wy) = snap.gps.lat_lon_to_world(lat2 as f32 * 0.5, lon2 as f32 * 0.5);
                        let [u, v] = snap.gps.world_to_uv(wx, wy);
                        let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                        if point_in_rect(sx, sy, vp.x + 4.0, vp.y + 4.0, vp.w - 8.0, vp.h - 8.0) {
                            let r = (3.0 + (dens as f32).min(8.0) * 1.4) * vp.zoom.sqrt();
                            ctx.fill_circle(sx, sy, r, 16, base);
                            ctx.stroke_circle(sx, sy, r, 1.0, 16, ring);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_spawn_overlays_minimap(
        &self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        rect: MinimapRect,
        pu: f32,
        pv: f32,
        zoom: f32,
        heading_up: bool,
        show_spawns: bool,
        show_resources: bool,
    ) {
        if show_spawns {
            if let Some(d) = self.selected_dino.and_then(|i| atlas.dinos.get(i)) {
                for z in &d.zones {
                    let lat_c = (z.lat_min + z.lat_max) * 0.5;
                    let lon_c = (z.lon_min + z.lon_max) * 0.5;
                    let (wx, wy) = snap.gps.lat_lon_to_world(lat_c, lon_c);
                    let [u, v] = snap.gps.world_to_uv(wx, wy);
                    if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, zoom, heading_up, snap.player_yaw_deg, rect) {
                        ctx.fill_circle(sx, sy, 8.0, 16, z.rarity.color(0.32));
                        ctx.stroke_circle(sx, sy, 8.0, 1.0, 16, z.rarity.color(0.85));
                    }
                }
            }
        }
        if show_resources {
            for res in &atlas.resources {
                if !self.active_resources.contains(&res.id) {
                    continue;
                }
                let fill = Color::from_hex(&res.color_hex, 0.55);
                let ring = Color::from_hex(&res.color_hex, 0.90);
                if !res.hotspots.is_empty() {
                    for h in &res.hotspots {
                        let (wx, wy) = snap.gps.lat_lon_to_world(h.lat, h.lon);
                        let [u, v] = snap.gps.world_to_uv(wx, wy);
                        if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, zoom, heading_up, snap.player_yaw_deg, rect) {
                            let r = 2.0 + (h.count as f32).sqrt().min(4.0) * 0.65;
                            ctx.fill_circle(sx, sy, r, 12, fill);
                            ctx.stroke_circle(sx, sy, r, 0.8, 12, ring);
                        }
                    }
                } else {
                    for &[lat2, lon2, dens] in &res.cells {
                        let (wx, wy) = snap.gps.lat_lon_to_world(lat2 as f32 * 0.5, lon2 as f32 * 0.5);
                        let [u, v] = snap.gps.world_to_uv(wx, wy);
                        if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, zoom, heading_up, snap.player_yaw_deg, rect) {
                            let r = 2.5 + (dens as f32).min(5.0) * 0.7;
                            ctx.fill_circle(sx, sy, r, 12, fill);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_btn(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        let hover = self.is_cursor_active()
            && self.cursor[0] >= x
            && self.cursor[0] <= x + w
            && self.cursor[1] >= y
            && self.cursor[1] <= y + h;
        let st = if active {
            ArkBtnState::Pressed
        } else if hover {
            ArkBtnState::Hover
        } else {
            ArkBtnState::Normal
        };
        draw_ark_button(ctx, x, y, w, h, label, st, false, 0.72);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_list_row(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        let hover = self.is_cursor_active()
            && self.cursor[0] >= x
            && self.cursor[0] <= x + w
            && self.cursor[1] >= y
            && self.cursor[1] <= y + h;
        if active {
            ctx.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.92), tex_ref(ArkUiTex::StatsBtnPressed));
        } else if hover {
            ctx.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.85), tex_ref(ArkUiTex::StatsBtnHover));
        }
        let fg = if active { palette::ARK_HEADER_TEXT } else { palette::ARK_UI_TEXT };
        ctx.draw_styled_text(x + 6.0, y + h * 0.5, label, TextStyle::UiSemiBold, FontKind::Small, 0.75, fg, TextAlign::Left, true);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_toggle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, on: bool, id: HitId) {
        ctx.draw_text(x, *cy + 2.0, label, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 54.0, *cy, 54.0, 18.0, if on { "On" } else { "Off" }, on, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cycle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, val: &str, id: HitId) {
        ctx.draw_text(x, *cy + 2.0, label, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 82.0, *cy, 82.0, 18.0, val, false, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stepper_row(
        &mut self,
        ctx: &mut DrawList,
        x: f32,
        cy: &mut f32,
        w: f32,
        label: &str,
        val: &str,
        minus_id: HitId,
        plus_id: HitId,
    ) {
        ctx.draw_text(x, *cy + 2.0, label, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 86.0, *cy, 20.0, 18.0, "-", false, minus_id);
        ctx.draw_text_centered(x + w - 43.0, *cy + 9.0, val, FontKind::Small, 0.74, palette::TEXT_PRIMARY, true, true);
        self.draw_btn(ctx, x + w - 20.0, *cy, 20.0, 18.0, "+", false, plus_id);
        *cy += 21.0;
    }
}

/// Bulletproof drawing ownership predicate used by Undo, Clear, Eraser, and right-click delete.
/// Allows editing own strokes (by Steam64 or `drw_<tail>_` ID prefix to heal legacy `owner_steam64 == 0`
/// drawings already in `map-shared.json`), same-tribe drawings (`tribe_id >= 50_000`), and any stroke as admin.
pub fn can_edit_stroke(s: &DrawStroke, snap: &WorldHudSnapshot, is_admin: bool) -> bool {
    if is_admin || snap.is_admin {
        return true;
    }
    if snap.steam_id != 0 && s.owner_steam_id == snap.steam_id {
        return true;
    }
    if snap.steam_id != 0 {
        let prefix = format!("drw_{:05}_", snap.steam_id % 100_000);
        if s.id.starts_with(&prefix) {
            return true;
        }
    }
    if s.owner_steam_id == 0
        && (s.owner_name == "You" || (snap.tribe_id >= 50_000 && s.tribe_id == snap.tribe_id))
    {
        return true;
    }
    snap.tribe_id >= 50_000 && s.tribe_id == snap.tribe_id
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn project_to_minimap_unclamped(
    u: f32,
    v: f32,
    pu: f32,
    pv: f32,
    zoom: f32,
    heading_up: bool,
    yaw_deg: f32,
    rect: MinimapRect,
) -> [f32; 2] {
    let uv_half = (0.5 / zoom.max(1.0)).min(0.5).max(1e-5);
    let rot_rad = if heading_up { coords::heading_up_rot_rad(yaw_deg) } else { 0.0 };
    let du = (u - pu) / uv_half;
    let dv = (v - pv) / uv_half;
    let (s, c) = (-rot_rad).sin_cos();
    let rx = du * c - dv * s;
    let ry = du * s + dv * c;
    [rect.cx + rx * rect.half_size, rect.cy + ry * rect.half_size]
}

fn clip_segment_to_circle(
    a: [f32; 2],
    b: [f32; 2],
    cx: f32,
    cy: f32,
    r: f32,
) -> Option<([f32; 2], [f32; 2])> {
    if r <= 0.0 {
        return None;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let fx = a[0] - cx;
    let fy = a[1] - cy;
    let aq = dx * dx + dy * dy;
    let r2 = r * r;
    if aq < 1e-6 {
        return (fx * fx + fy * fy <= r2).then_some((a, b));
    }
    let bq = 2.0 * (fx * dx + fy * dy);
    let cq = fx * fx + fy * fy - r2;
    let disc = bq * bq - 4.0 * aq * cq;
    if disc < 0.0 {
        return None;
    }
    let sd = disc.sqrt();
    let t0 = ((-bq - sd) / (2.0 * aq)).max(0.0);
    let t1 = ((-bq + sd) / (2.0 * aq)).min(1.0);
    if t0 > t1 {
        return None;
    }
    Some(([a[0] + t0 * dx, a[1] + t0 * dy], [a[0] + t1 * dx, a[1] + t1 * dy]))
}

/// Renders a smooth, high-contrast polyline with a dark casing, round interior joins, and round
/// endcaps, optionally clipped cleanly to `[min_x, min_y, max_x, max_y]`.
fn draw_styled_stroke(
    ctx: &mut DrawList,
    screen_pts: &[[f32; 2]],
    clip_rect: Option<[f32; 4]>,
    width: f32,
    col: Color,
    casing_alpha: f32,
) {
    if screen_pts.is_empty() {
        return;
    }
    if screen_pts.len() == 1 {
        let p = screen_pts[0];
        let inside = clip_rect.is_none_or(|[x0, y0, x1, y1]| {
            p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1
        });
        if inside {
            let r = (width * 0.5).max(1.0);
            let casing_col = Color::hex(0x00080D, casing_alpha);
            ctx.fill_circle(p[0], p[1], r + 1.1, 10, casing_col);
            ctx.fill_circle(p[0], p[1], r, 10, col);
        }
        return;
    }
    let mut chains: Vec<Vec<[f32; 2]>> = Vec::new();
    if let Some([min_x, min_y, max_x, max_y]) = clip_rect {
        let mut cur: Vec<[f32; 2]> = Vec::new();
        for w in screen_pts.windows(2) {
            if let Some((ca, cb)) = clip_segment_to_rect(w[0], w[1], min_x, min_y, max_x, max_y) {
                let cont = cur.last().is_some_and(|p| (p[0] - ca[0]).hypot(p[1] - ca[1]) <= 0.5);
                if cont {
                    cur.push(cb);
                } else {
                    if cur.len() >= 2 {
                        chains.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    cur.push(ca);
                    cur.push(cb);
                }
            } else if cur.len() >= 2 {
                chains.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
        if cur.len() >= 2 {
            chains.push(cur);
        }
    } else {
        chains.push(screen_pts.to_vec());
    }

    let casing_col = Color::hex(0x00080D, casing_alpha);
    let casing_w = width + 2.2;
    let casing_r = casing_w * 0.5;
    let main_r = width * 0.5;
    for chain in &chains {
        ctx.draw_polyline(chain, casing_w, casing_col);
        for pt in chain {
            ctx.fill_circle(pt[0], pt[1], casing_r, 8, casing_col);
        }
        ctx.draw_polyline(chain, width, col);
        for pt in chain {
            ctx.fill_circle(pt[0], pt[1], main_r, 8, col);
        }
    }
}

/// Shared per-player visibility & color predicate used identically by minimap, full map,
/// condensed glance map, and right-click picking.
/// - Dead/respawning friends with valid coordinates -> muted stone (`FRIEND_DEAD_COLOR`)
/// - Tribe members -> `layers.tribe`, soft tribe green (`FRIEND_TRIBE_COLOR`)
/// - Allied tribe -> `layers.tribe || layers.players`, soft sky-blue (`FRIEND_SKY_COLOR`)
/// - Steam Friends -> `layers.players`, soft sky-blue (`FRIEND_SKY_COLOR`)
/// - Other players -> `layers.players`, muted neutral (`FRIEND_OTHER_COLOR`)
pub fn live_player_color_and_visible(
    p: &LivePlayerEntry,
    snap: &WorldHudSnapshot,
    server_policy: ServerPlayerVisibility,
    layers: LayerFilter,
    is_friend: &dyn Fn(u64) -> bool,
) -> Option<Color> {
    if snap.steam_id != 0 && p.steam_id == snap.steam_id {
        return None;
    }
    if !p.world.iter().all(|v| v.is_finite()) || (!p.alive && p.world == [0.0, 0.0, 0.0]) {
        return None;
    }
    let is_tribe = p.is_tribe || (snap.tribe_id >= 50_000 && p.tribe_id == snap.tribe_id);
    let is_ally = p.is_ally;
    let is_steam_fr = p.steam_id != 0 && is_friend(p.steam_id);
    if server_policy == ServerPlayerVisibility::Tribe && !is_tribe && !is_ally {
        return None;
    }
    let layer_on = if is_tribe {
        layers.tribe
    } else if is_ally {
        layers.tribe || layers.players
    } else {
        layers.players
    };
    if !layer_on {
        return None;
    }
    if !p.alive {
        Some(FRIEND_DEAD_COLOR)
    } else if is_tribe {
        Some(FRIEND_TRIBE_COLOR)
    } else if is_steam_fr || is_ally {
        Some(FRIEND_SKY_COLOR)
    } else {
        Some(FRIEND_OTHER_COLOR)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn remap_tile_uv(u: f32, v: f32, uv_half: f32, meta: TileMeta) -> (f32, f32, f32, f32) {
    let [tu, tv] = tiles::map_gps_uv_to_tile_uv(u, v, meta);
    let su = meta.uv_max[0] - meta.uv_min[0];
    let sv = meta.uv_max[1] - meta.uv_min[1];
    (tu, tv, uv_half * su, uv_half * sv)
}

fn entity_visible(ent: &MapEntityPin, layers: LayerFilter) -> bool {
    match ent.kind {
        EntityPinKind::TribeMember => layers.tribe || layers.players,
        EntityPinKind::Player => {
            if ent.is_tribe {
                layers.tribe || layers.players
            } else {
                layers.players
            }
        }
        EntityPinKind::Tame => layers.tames,
        EntityPinKind::Bed => layers.beds,
    }
}

fn draw_entity_pin(ctx: &mut DrawList, sx: f32, sy: f32, ent: &MapEntityPin, show_label: bool) {
    match ent.kind {
        EntityPinKind::Player | EntityPinKind::TribeMember => {
            let col = if ent.is_tribe || ent.kind == EntityPinKind::TribeMember {
                palette::TRIBE
            } else {
                palette::ALLY
            };
            ctx.draw_chevron(sx, sy, ent.yaw_deg.to_radians(), 5.5, col, palette::OUTLINE);
            if show_label && !ent.name.is_empty() {
                ctx.draw_text_centered(sx, sy - 11.0, &ent.name, FontKind::Small, 0.72, col, true, false);
            }
        }
        EntityPinKind::Tame => {
            ctx.draw_marker_shape(sx, sy, 4.5, MarkerShape::Tame, palette::TAME, palette::OUTLINE);
            if show_label && !ent.name.is_empty() {
                ctx.draw_text_centered(sx, sy + 9.0, &ent.name, FontKind::Small, 0.68, palette::TAME, true, false);
            }
        }
        EntityPinKind::Bed => {
            ctx.draw_marker_shape(sx, sy, 4.5, MarkerShape::Bed, palette::BED, palette::OUTLINE);
            if show_label && !ent.name.is_empty() {
                ctx.draw_text_centered(sx, sy + 9.0, &ent.name, FontKind::Small, 0.68, palette::BED, true, false);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_minimap_vector_grid(
    ctx: &mut DrawList,
    rect: MinimapRect,
    pu: f32,
    pv: f32,
    uv_half: f32,
    heading_up: bool,
    yaw_deg: f32,
    alpha: f32,
) {
    let grid_col = palette::BORDER.with_alpha(alpha * 0.55);
    let step = 0.1f32;
    for i in 1..10 {
        let g = i as f32 * step;
        let mut pts_v = Vec::new();
        for s in 0..=8 {
            let vv = (pv - uv_half) + (2.0 * uv_half) * (s as f32 / 8.0);
            if let Some(p) = project_to_minimap(g, vv, pu, pv, 0.5 / uv_half, heading_up, yaw_deg, rect) {
                pts_v.push(p);
            }
        }
        if pts_v.len() >= 2 {
            ctx.draw_polyline(&pts_v, 1.0, grid_col);
        }
        let mut pts_h = Vec::new();
        for s in 0..=8 {
            let uu = (pu - uv_half) + (2.0 * uv_half) * (s as f32 / 8.0);
            if let Some(p) = project_to_minimap(uu, g, pu, pv, 0.5 / uv_half, heading_up, yaw_deg, rect) {
                pts_h.push(p);
            }
        }
        if pts_h.len() >= 2 {
            ctx.draw_polyline(&pts_h, 1.0, grid_col);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_minimap_gps_grid(
    ctx: &mut DrawList,
    rect: MinimapRect,
    snap: &WorldHudSnapshot,
    pu: f32,
    pv: f32,
    uv_half: f32,
    heading_up: bool,
    yaw_deg: f32,
    alpha: f32,
) {
    let grid_col = Color::hex(0xE0F7FF, (alpha * 0.22).clamp(0.08, 0.28));
    let zoom = (0.5 / uv_half.max(1e-4)).max(1.0);
    for g in (10..=90).step_by(10) {
        let gf = g as f32;
        let [gu, gv] = snap.gps.lat_lon_to_uv(gf, gf);
        let mut pts_v = Vec::new();
        for s in 0..=10 {
            let vv = (pv - uv_half) + (2.0 * uv_half) * (s as f32 / 10.0);
            if let Some(p) = project_to_minimap(gu, vv, pu, pv, zoom, heading_up, yaw_deg, rect) {
                pts_v.push(p);
            }
        }
        if pts_v.len() >= 2 {
            ctx.draw_polyline(&pts_v, 1.0, grid_col);
        }
        let mut pts_h = Vec::new();
        for s in 0..=10 {
            let uu = (pu - uv_half) + (2.0 * uv_half) * (s as f32 / 10.0);
            if let Some(p) = project_to_minimap(uu, gv, pu, pv, zoom, heading_up, yaw_deg, rect) {
                pts_h.push(p);
            }
        }
        if pts_h.len() >= 2 {
            ctx.draw_polyline(&pts_h, 1.0, grid_col);
        }
    }
}

fn draw_fullmap_vector_grid(ctx: &mut DrawList, vp: FullMapViewport) {
    ctx.fill_rect(vp.x, vp.y, vp.w, vp.h, palette::MAP_FALLBACK_BG);
}

fn draw_fullmap_gps_ticks(ctx: &mut DrawList, vp: FullMapViewport, snap: &WorldHudSnapshot) {
    let major_line = Color::hex(0xE0F7FF, 0.24);
    let center_line = Color::hex(0xE0F7FF, 0.36);
    let major_tick = Color::hex(0xD8F6FF, 0.85);
    let minor_tick = Color::hex(0xB8F2FF, 0.45);
    let label_fg = Color::hex(0xD8F6FF, 0.94);
    let label_out = Color::hex(0x000000, 0.82);

    // Subtle 5-degree intermediate edge ticks along left & bottom axes
    for g in (15..=85).step_by(10) {
        let gf = g as f32;
        let [u, v] = snap.gps.lat_lon_to_uv(gf, gf);
        let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
        if sx > vp.x + 28.0 && sx < vp.x + vp.w - 8.0 {
            ctx.draw_line(sx, vp.y + vp.h - 3.5, sx, vp.y + vp.h, 1.0, minor_tick);
        }
        if sy > vp.y + 18.0 && sy < vp.y + vp.h - 20.0 {
            ctx.draw_line(vp.x, sy, vp.x + 3.5, sy, 1.0, minor_tick);
        }
    }

    // Crisp 10..90 grid lines + left Lat & bottom Lon axis numerals
    for g in (10..=90).step_by(10) {
        let gf = g as f32;
        let [u, v] = snap.gps.lat_lon_to_uv(gf, gf);
        let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
        let is_center = g == 50;
        let col = if is_center { center_line } else { major_line };
        let thick = if is_center { 1.2 } else { 1.0 };

        if sx > vp.x + 1.0 && sx < vp.x + vp.w - 1.0 {
            ctx.draw_line(sx, vp.y, sx, vp.y + vp.h, thick, col);
            ctx.draw_line(sx, vp.y + vp.h - 6.0, sx, vp.y + vp.h, 1.2, major_tick);
            if sx > vp.x + 42.0 && sx < vp.x + vp.w - 14.0 {
                regions::draw_outlined_label(
                    ctx,
                    sx,
                    vp.y + vp.h - 12.0,
                    &format!("{g}"),
                    TextStyle::StatValue,
                    FontKind::Small,
                    0.70,
                    label_fg,
                    label_out,
                    TextAlign::Center,
                    true,
                );
            }
        }
        if sy > vp.y + 1.0 && sy < vp.y + vp.h - 1.0 {
            ctx.draw_line(vp.x, sy, vp.x + vp.w, sy, thick, col);
            ctx.draw_line(vp.x, sy, vp.x + 6.0, sy, 1.2, major_tick);
            if sy > vp.y + 24.0 && sy < vp.y + vp.h - 24.0 {
                regions::draw_outlined_label(
                    ctx,
                    vp.x + 9.0,
                    sy,
                    &format!("{g}"),
                    TextStyle::StatValue,
                    FontKind::Small,
                    0.70,
                    label_fg,
                    label_out,
                    TextAlign::Left,
                    true,
                );
            }
        }
    }

    // Corner `Lat` (top-left with cyan down-triangle) and `Lon` (bottom-left with cyan right-triangle)
    let tri_col = Color::hex(0x52E8FF, 0.95);
    let corner_tris = vec![
        // Downward Lat triangle at top-left
        solid_tri(
            [vp.x + 7.0, vp.y + 7.0],
            [vp.x + 15.0, vp.y + 7.0],
            [vp.x + 11.0, vp.y + 14.0],
            tri_col,
        ),
        // Rightward Lon triangle at bottom-left
        solid_tri(
            [vp.x + 31.0, vp.y + vp.h - 16.0],
            [vp.x + 31.0, vp.y + vp.h - 8.0],
            [vp.x + 38.0, vp.y + vp.h - 12.0],
            tri_col,
        ),
    ];
    ctx.draw_fcanvas_tris(corner_tris, TextureRef::White, BlendMode::Translucent);
    regions::draw_outlined_label(
        ctx,
        vp.x + 18.0,
        vp.y + 10.5,
        "Lat",
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.68,
        Color::hex(0xE8FAFF, 0.95),
        label_out,
        TextAlign::Left,
        true,
    );
    regions::draw_outlined_label(
        ctx,
        vp.x + 7.0,
        vp.y + vp.h - 12.0,
        "Lon",
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.68,
        Color::hex(0xE8FAFF, 0.95),
        label_out,
        TextAlign::Left,
        true,
    );
}

fn draw_custom_cursor(ctx: &mut DrawList, x: f32, y: f32) {
    let tris = vec![
        solid_tri([x - 1.0, y - 1.0], [x + 14.0, y + 6.0], [x + 5.0, y + 14.0], palette::OUTLINE),
        solid_tri([x, y], [x + 12.0, y + 5.5], [x + 4.8, y + 12.0], palette::TEXT_PRIMARY),
    ];
    ctx.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
}

/// Chooses the map label for a ping: creature species/level when tracking a dino, else sender name.
pub fn ping_map_label(ping: &crate::pings::Ping, creature_label: Option<&str>) -> String {
    if let Some(cl) = creature_label.map(str::trim).filter(|s| !s.is_empty()) {
        cl.to_string()
    } else {
        ping.by.clone()
    }
}

/// Renders a ground or live moving creature ping pin on minimap, glance map, or full map.
/// Creature pins draw crisp hairline corner ticks + compact downward chevron (ZERO solid box / glow).
fn draw_map_ping_pin(
    ctx: &mut DrawList,
    sx: f32,
    sy: f32,
    scale: f32,
    fade: f32,
    p: &ActivePing,
    show_label: bool,
) {
    let creature = crate::pings::creature_summary(p.ping.id);
    let accent_hex = creature
        .as_ref()
        .map_or(p.ping.color_hex.as_str(), |(_, k)| k.accent_hex());
    let col = Color::from_hex(accent_hex, 0.96 * fade);
    let out = palette::OUTLINE.with_alpha(fade);

    if creature.is_some() {
        let r = 7.5 * scale;
        let arm = (3.4 * scale).max(2.2);
        let x0 = sx - r;
        let x1 = sx + r;
        let y0 = sy - r;
        let y1 = sy + r;
        for (ax, ay, bx, by) in [
            (x0, y0, x0 + arm, y0),
            (x0, y0, x0, y0 + arm),
            (x1, y0, x1 - arm, y0),
            (x1, y0, x1, y0 + arm),
            (x0, y1, x0 + arm, y1),
            (x0, y1, x0, y1 - arm),
            (x1, y1, x1 - arm, y1),
            (x1, y1, x1, y1 - arm),
        ] {
            ctx.draw_line(ax, ay, bx, by, 1.4, col);
        }
        ctx.draw_ping_arrow(sx, sy - r - 1.0, scale * 0.72, col, out);
    } else {
        ctx.draw_ping_arrow(sx, sy, scale, col, out);
    }

    if show_label {
        let lbl = ping_map_label(&p.ping, creature.as_ref().map(|(l, _)| l.as_str()));
        if !lbl.is_empty() {
            let lbl_y = if creature.is_some() { sy - 24.0 } else { sy - 20.0 };
            ctx.draw_text_centered(
                sx,
                lbl_y,
                &lbl,
                FontKind::Small,
                0.75,
                if creature.is_some() { col } else { palette::TEXT_PRIMARY },
                true,
                false,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_rect(
    ctx: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    dash: f32,
    gap: f32,
    thickness: f32,
    color: Color,
) {
    let step = (dash + gap).max(2.0);
    let mut t = 0.0f32;
    while t < w {
        let end = (t + dash).min(w);
        ctx.draw_line(x + t, y, x + end, y, thickness, color);
        ctx.draw_line(x + t, y + h, x + end, y + h, thickness, color);
        t += step;
    }
    let mut ty = 0.0f32;
    while ty < h {
        let end = (ty + dash).min(h);
        ctx.draw_line(x, y + ty, x, y + end, thickness, color);
        ctx.draw_line(x + w, y + ty, x + w, y + end, thickness, color);
        ty += step;
    }
}

#[inline]
fn point_in_rect(x: f32, y: f32, rx: f32, ry: f32, rw: f32, rh: f32) -> bool {
    x >= rx && x <= rx + rw && y >= ry && y <= ry + rh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::atlas::builtin_fallback_atlas;

    #[test]
    fn right_click_on_full_map_creates_waypoint_and_emits_wire_msg() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_scope = ShareScope::Tribe;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50000, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let actions = ui.handle_event(UiEvent::RightDown { x: 350.0, y: 350.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(wps.len(), 1);
        assert!(ui.selected_wp_id.is_some());
        assert!(actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapwp "))));
        assert!(actions.iter().any(|a| matches!(a, UiAction::PersistLocalData)));
    }

    #[test]
    fn draw_drag_creates_rdp_stroke_and_undo_removes_it() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.draw_scope = ShareScope::Friends;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50000, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        ui.handle_event(UiEvent::LeftDown { x: 150.0, y: 150.0, shift: false }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event(UiEvent::MouseMove { x: 250.0, y: 200.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event(UiEvent::MouseMove { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        let actions = ui.handle_event(UiEvent::LeftUp { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 1);
        assert!(actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw "))));

        let mut undo_actions = Vec::new();
        let mut cfg = MapSettings::default();
        ui.apply_hit(HitId::DrawUndo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut undo_actions);
        assert!(strokes.is_empty());
        assert!(undo_actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw_del "))));
    }

    #[test]
    fn clicking_bed_opens_wakeup_modal_and_right_clicking_player_opens_context_menu() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let cfg = MapSettings::default();
        let beds = vec![MapBedPin {
            bed_id: 55,
            name: "Redwoods Outpost".into(),
            world: [0.0, 0.0, 100.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        }];
        let players = vec![LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 99,
            name: "Sam".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [80000.0, 0.0, 100.0],
            yaw_deg: 0.0,
            hp_pct: 90.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        }];
        let mut wps = Vec::new();
        let mut strokes = Vec::new();
        let extras = MapDrawExtras {
            beds: &beds,
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            is_admin: true,
            inspect_rt_res: 0,
            force_map_tile_tex: None,
        };

        // Render once so `last_viewport` is populated accurately.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);

        // Left-click bed at (0, 0) -> UV (0.5, 0.5) -> center of viewport
        let bed_pt = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);
        ui.handle_event(UiEvent::LeftDown { x: bed_pt[0], y: bed_pt[1], shift: false }, &snap, &atlas, &mut wps, &mut strokes, &beds, &players);
        assert!(ui.bed_modal.is_open());
        assert_eq!(ui.bed_modal.target.as_ref().unwrap().name, "Redwoods Outpost");
        ui.bed_modal.close();

        // Right-click Sam at (80000, 0) -> UV (0.6, 0.5) -> opens context menu instead of creating a pin
        let [pu, pv] = snap.gps.world_to_uv(80000.0, 0.0);
        let p_pt = uv_to_fullmap_screen(pu, pv, ui.last_viewport);
        ui.handle_event(UiEvent::RightDown { x: p_pt[0], y: p_pt[1] }, &snap, &atlas, &mut wps, &mut strokes, &beds, &players);
        assert!(ui.player_menu.open);
        assert_eq!(ui.player_menu.target.as_ref().unwrap().name, "Sam");
        assert!(wps.is_empty());
    }

    #[test]
    fn zoom_clamps_within_bounds_and_pan_stays_valid() {
        let mut ui = MapUiState::default();
        ui.zoom_fullmap(100.0);
        assert!((ui.zoom - 12.0).abs() < 1e-5);
        ui.pan_u = 2.0;
        ui.clamp_pan();
        assert!(ui.pan_u < 1.0);
        ui.zoom_fullmap(0.01);
        assert!((ui.zoom - 1.0).abs() < 1e-5);
        assert!((ui.pan_u - 0.5).abs() < 1e-5);
    }

    #[test]
    fn minimap_circle_vs_square_emits_correct_draw_cmds_and_clamps_circular_markers() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        assert!(!ui.minimap_unlocked, "minimap must start locked on launch");

        let snap = WorldHudSnapshot {
            lat: 50.0,
            lon: 50.0,
            biome_name: "Redwoods".into(),
            temp_c: Some(22.0),
            steam_id: 76561198000000001,
            tribe_id: 50001,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras {
            force_map_tile_tex: Some(TextureRef::MapTile { native_res: 0x20000 }),
            ..Default::default()
        };

        // Place a waypoint right near the edge of the minimap (zoom = 3.0 -> uv_half = 0.1667).
        let (wx, wy) = snap.gps.uv_to_world(0.5 + 0.160, 0.5);
        let wps = vec![Waypoint {
            id: "wp_edge".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "Jon".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Edge".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [wx, wy, 0.0],
            show_3d: false,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        }];

        // Square mode: emits non-circular TexturedQuad + ARK BorderBg/BaseBorderNormal NineSlices + zero edit pills.
        let mut cfg = MapSettings::default();
        cfg.minimap.shape = MinimapShape::Square;
        let mut sq_list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut sq_list, &snap, &cfg, &atlas, &[], &wps, &[], &[], &extras, &|_| false);
        assert!(sq_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { circular: false, tex: TextureRef::MapTile { .. }, .. }
        )));
        assert!(sq_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::NineSlice { tex: TextureRef::ArkUi { tex: ArkUiTex::BorderBg, .. }, .. }
        )));
        assert!(!sq_list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "LOCK")));
        assert!(ui.hit_boxes.is_empty(), "locked minimap must be 100% click-through");

        // Circle mode: emits circular TexturedQuad + 64-seg circular compass ring + clamps edge icon inside `r <= radius - margin`.
        cfg.minimap.shape = MinimapShape::Circle;
        let mut ci_list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut ci_list, &snap, &cfg, &atlas, &[], &wps, &[], &[], &extras, &|_| false);
        assert!(ci_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { circular: true, tex: TextureRef::MapTile { .. }, .. }
        )));
        assert!(ci_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::Text { text, .. } if text.contains("50.0, 50.0") && text.contains("Redwoods")
        )));

        let [mx, my, msize, _] = ui.last_minimap_rect;
        let mcx = mx + msize * 0.5;
        let mcy = my + msize * 0.5;
        let radius = msize * 0.5;
        let marker = ci_list.cmds.iter().find_map(|c| match c {
            DrawCmd::TexturedQuad { x, y, w, h, tex: TextureRef::ArkUi { tex: ArkUiTex::IconMapMarker, .. }, .. } => {
                Some([x + w * 0.5, y + h * 0.5])
            }
            _ => None,
        }).expect("waypoint marker should be drawn on circular minimap");
        let dist = (marker[0] - mcx).hypot(marker[1] - mcy);
        assert!(dist <= radius - 8.9, "circular marker spilled past margin: {dist} > {}", radius - 9.0);
    }

    #[test]
    fn minimap_unlock_drag_move_resize_shape_toggle_and_lock_roundtrips_ini() {
        let mut ui = MapUiState::default();
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Unlock minimap -> emits edit border, `SQUARE`/`CIRCLE` pill, `LOCK` pill, and resize grip.
        ui.unlock_minimap();
        assert!(ui.minimap_unlocked && ui.is_cursor_active());
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(ui.hit_boxes.iter().any(|b| b.id == HitId::MiniEditShape));
        assert!(ui.hit_boxes.iter().any(|b| b.id == HitId::MiniEditLock));

        // Click `SQUARE` corner pill -> switches to Circle and requests save.
        let shape_box = ui.hit_boxes.iter().find(|b| b.id == HitId::MiniEditShape).copied().unwrap();
        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: shape_box.x + 5.0, y: shape_box.y + 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.minimap.shape, MinimapShape::Circle);
        assert!(acts.contains(&UiAction::SaveMinimapSettings));

        // Drag minimap body to extreme top-left (-500, -500) -> clamped strictly to (margin, margin).
        let [mx, my, ms, _] = ui.last_minimap_rect;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: mx + ms * 0.5, y: my + ms * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.dragging_minimap);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: -500.0, y: -500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((ui.last_minimap_rect[0] - cfg.minimap.margin_px).abs() < 1e-2);
        assert!((ui.last_minimap_rect[1] - cfg.minimap.margin_px).abs() < 1e-2);
        assert!((cfg.minimap.x_frac - 0.0).abs() < 1e-4 && (cfg.minimap.y_frac - 0.0).abs() < 1e-4);

        // Move to a mid-screen custom position and release drag.
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: 400.0 + ms * 0.5, y: 260.0 + ms * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        let up_acts = ui.handle_event_with_settings(
            UiEvent::LeftUp { x: 400.0 + ms * 0.5, y: 260.0 + ms * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_minimap);
        assert!(up_acts.contains(&UiAction::SaveMinimapSettings));

        // Re-render to refresh resize grip coordinates, then drag bottom-right corner past max (420px) and min (140px).
        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let [gx, gy, gw, gh] = ui.last_minimap_resize_hit;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: gx + gw * 0.5, y: gy + gh * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.resizing_minimap);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx + 500.0, y: gy + 500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - MINIMAP_MAX_SIZE).abs() < 1e-3);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx - 500.0, y: gy - 500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - MINIMAP_MIN_SIZE).abs() < 1e-3);
        // Settle at +80px from 210px = 290px and release.
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx + gw * 0.5 + 80.0, y: gy + gh * 0.5 + 80.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        ui.handle_event_with_settings(
            UiEvent::LeftUp { x: gx + gw * 0.5 + 80.0, y: gy + gh * 0.5 + 80.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - 290.0).abs() < 1e-2);

        // Re-render and click `LOCK` pill -> locks immediately and emits SaveMinimapSettings.
        let mut list3 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list3, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let lock_box = ui.hit_boxes.iter().find(|b| b.id == HitId::MiniEditLock).copied().unwrap();
        let lock_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: lock_box.x + 5.0, y: lock_box.y + 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.minimap_unlocked && !ui.is_cursor_active());
        assert!(lock_acts.contains(&UiAction::SaveMinimapSettings));

        // Persist to `ark-map-settings.ini` and prove round-trip of shape, size, x, y.
        let dir = std::env::temp_dir().join(format!("ark-minimap-lock-test-{}", std::process::id()));
        let ini_path = dir.join("ark-map-settings.ini");
        cfg.save_ini_to(&ini_path).unwrap();
        let reloaded = MapSettings::load_with_ini(&dir.join("none.json"), &ini_path);
        assert_eq!(reloaded.minimap.shape, MinimapShape::Circle);
        assert!((reloaded.minimap.size_px - 290.0).abs() < 0.1);
        assert!((reloaded.minimap.x_frac - cfg.minimap.x_frac).abs() < 1e-3);
        assert!((reloaded.minimap.y_frac - cfg.minimap.y_frac).abs() < 1e-3);
        let _ = std::fs::remove_dir_all(&dir);

        // Esc also locks an unlocked minimap, and Reset Minimap snaps back to top-right 210px.
        ui.unlock_minimap();
        assert!(ui.handle_escape());
        assert!(!ui.minimap_unlocked);
        let mut reset_acts = Vec::new();
        ui.apply_hit(HitId::SetMinimapReset, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut reset_acts);
        assert!((cfg.minimap.size_px - 210.0).abs() < 1e-3);
        assert!((cfg.minimap.x_frac - 1.0).abs() < 1e-5 && (cfg.minimap.y_frac - 0.0).abs() < 1e-5);
        assert!(reset_acts.contains(&UiAction::SaveMinimapSettings));
    }

    #[test]
    fn fullmap_and_minimap_toggle_region_labels_and_gps_grid_cleanly() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot {
            map_name: "TheIsland".into(),
            lat: 63.0,
            lon: 40.5,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();

        // Default full map: show_regions = true, show_grid = true -> emits Island regions + Lat/Lon + 10..90 ticks
        let mut list_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_on, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Whitesky Peak")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lat")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lon")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "50")));

        // Toggle both layers OFF on full map -> neither regions nor Lat/Lon grid ticks appear
        cfg.fullmap_layers.show_regions = false;
        cfg.fullmap_layers.show_grid = false;
        let mut list_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_off, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Whitesky Peak")));
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lat")));
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lon")));

        // Minimap defaults show_regions = false; toggling ON displays local region around player
        ui.full_open = false;
        let mut mm_snap = snap.clone();
        let (rx, ry) = mm_snap.gps.lat_lon_to_world(63.0, 40.5);
        mm_snap.player_pos = [rx, ry, 100.0];
        let mut mm_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mm_off, &mm_snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(!mm_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));

        cfg.minimap_layers.show_regions = true;
        let mut mm_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mm_on, &mm_snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(mm_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));
    }

    #[test]
    fn settings_and_spawns_drawers_do_not_shift_fullmap_viewport_or_toolbar() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();

        let mut list0 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list0, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        let vp_base = ui.last_viewport;
        let panel_base = ui.last_panel_rect;

        ui.settings_open = true;
        let mut list1 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list1, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!((ui.last_viewport.x - vp_base.x).abs() < 1e-3, "opening Settings shifted map X");
        assert!((ui.last_viewport.w - vp_base.w).abs() < 1e-3, "opening Settings changed map W");
        assert!((ui.last_panel_rect[0] - panel_base[0]).abs() < 1e-3, "opening Settings shifted toolbar X");

        ui.spawns_open = true;
        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!((ui.last_viewport.x - vp_base.x).abs() < 1e-3, "opening Spawns shifted map X");
        assert!((ui.last_viewport.w - vp_base.w).abs() < 1e-3, "opening Spawns changed map W");
        assert!(ui.last_spawns_rect[2] >= 200.0 && ui.last_spawns_rect[0] + ui.last_spawns_rect[2] <= vp_base.x);
    }

    #[test]
    fn modal_barrier_blocks_right_click_and_wheel_and_respects_layer_visibility() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let beds = vec![MapBedPin {
            bed_id: 12,
            name: "Hidden Bed".into(),
            world: [0.0, 0.0, 100.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        }];
        let extras = MapDrawExtras { beds: &beds, ..Default::default() };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let center = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);

        // Hide beds layer -> clicking center must NOT open the hidden bed modal!
        cfg.fullmap_layers.beds = false;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: center[0], y: center[1], shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(!ui.bed_modal.is_open(), "hidden bed layer must not be pickable");

        // Open inspect panel -> RightDown, MiddleDown, Wheel outside panel must NOT bleed through!
        ui.inspect.open_for("123".into(), "Shane".into());
        let zoom_before = ui.zoom;
        let acts_r = ui.handle_event_with_settings(
            UiEvent::RightDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(wps.is_empty() && acts_r.is_empty(), "RightDown must not drop waypoints behind Inspect");
        let acts_m = ui.handle_event_with_settings(
            UiEvent::MiddleDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(acts_m.is_empty(), "MiddleDown must not queue pings behind Inspect");
        ui.handle_event_with_settings(
            UiEvent::Wheel { x: center[0], y: center[1], delta: 120 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!((ui.zoom - zoom_before).abs() < 1e-5, "Wheel must not zoom map behind Inspect");

        // Left-clicking outside Inspect closes Inspect cleanly and emits CloseInspect.
        let acts_close = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: 5.0, y: 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(!ui.inspect.open);
        assert!(acts_close.contains(&UiAction::CloseInspect));
    }

    #[test]
    fn live_player_layer_filter_and_steam_friend_coloring() {
        let snap = WorldHudSnapshot { steam_id: 1, tribe_id: 50001, ..Default::default() };
        let tribe_mate = LivePlayerEntry {
            steam_id: 2,
            pid: 2,
            name: "Shane".into(),
            tribe: "Ours".into(),
            tribe_id: 50001,
            world: [0.0; 3],
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let steam_friend = LivePlayerEntry {
            steam_id: 3,
            pid: 3,
            name: "Buddy".into(),
            tribe: "Other".into(),
            tribe_id: 50002,
            is_tribe: false,
            ..tribe_mate.clone()
        };
        let stranger = LivePlayerEntry {
            steam_id: 4,
            pid: 4,
            name: "Bob".into(),
            tribe: "Other".into(),
            tribe_id: 50003,
            is_tribe: false,
            ..tribe_mate.clone()
        };
        let is_fr = |id: u64| id == 3;
        let all_on = LayerFilter::default_fullmap();
        assert_eq!(
            live_player_color_and_visible(&tribe_mate, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_TRIBE_COLOR)
        );
        assert_eq!(
            live_player_color_and_visible(&steam_friend, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_SKY_COLOR)
        );
        assert_eq!(
            live_player_color_and_visible(&stranger, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_OTHER_COLOR)
        );

        // Turning off `players` hides non-tribe friends & strangers while keeping `tribe` visible.
        let mut tribe_only = all_on;
        tribe_only.players = false;
        assert!(live_player_color_and_visible(&tribe_mate, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_some());
        assert!(live_player_color_and_visible(&steam_friend, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_none());
        assert!(live_player_color_and_visible(&stranger, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_none());

        // Dead tribe friend with valid coordinates stays visible in muted stone instead of vanishing;
        // unspawned `(0,0,0)` dead entries and non-finite coordinates are skipped.
        let dead_valid = LivePlayerEntry {
            alive: false,
            world: [1200.0, -800.0, 150.0],
            ..tribe_mate.clone()
        };
        assert_eq!(
            live_player_color_and_visible(&dead_valid, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr),
            Some(FRIEND_DEAD_COLOR)
        );
        let dead_origin = LivePlayerEntry { alive: false, world: [0.0, 0.0, 0.0], ..tribe_mate.clone() };
        assert!(live_player_color_and_visible(&dead_origin, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr).is_none());
        let nan_pos = LivePlayerEntry { world: [f32::NAN, 0.0, 0.0], ..tribe_mate };
        assert!(live_player_color_and_visible(&nan_pos, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr).is_none());
    }

    #[test]
    fn toggling_esp_top_bar_never_hides_map_or_minimap_friends_or_blocks_right_click() {
        use crate::hud::draw_cmd::DrawCmd;
        use crate::hud::esp::ClientPlayerMode;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let players = vec![LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 99,
            name: "Shane".into(),
            tribe: "Ours".into(),
            tribe_id: 50001,
            world: [40_000.0, 0.0, 150.0],
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: true,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        }];
        let extras = MapDrawExtras {
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            ..Default::default()
        };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Click top bar ESP toggle once: switches cleanly to MapOnly (NEVER Off!).
        let mut acts = Vec::new();
        ui.apply_hit(HitId::TopPlayersMode, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(cfg.player_overlay_mode, ClientPlayerMode::MapOnly);

        // Full map and minimap STILL draw Shane, and right-clicking Shane still opens player menu!
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "ESP: Off")));

        let [pu, pv] = snap.gps.world_to_uv(40_000.0, 0.0);
        let pt = uv_to_fullmap_screen(pu, pv, ui.last_viewport);
        ui.handle_event_with_settings(
            UiEvent::RightDown { x: pt[0], y: pt[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &players,
        );
        assert!(ui.player_menu.open, "right-clicking a friend on full map must work when 3D ESP is Off");
        assert_eq!(ui.player_menu.target.as_ref().unwrap().name, "Shane");
        ui.player_menu.close();

        // Even with legacy `ClientPlayerMode::Off`, both full map and minimap keep friends visible,
        // and clicking toggles cleanly back to MapAndEsp!
        cfg.player_overlay_mode = ClientPlayerMode::Off;
        let mut list_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_off, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));
        ui.full_open = false;
        let mut mini_only = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mini_only, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(mini_only.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));
        ui.apply_hit(HitId::TopPlayersMode, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(cfg.player_overlay_mode, ClientPlayerMode::MapAndEsp);
    }

    #[test]
    fn condensed_glance_map_is_compact_and_non_interactive() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.glance_mode = true;
        ui.interactive = true; // Glance mode must still force cursor inactive!
        assert!(!ui.is_cursor_active(), "glance map must never capture cursor");
        assert!(!ui.wants_text_input());

        let cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);

        assert!(ui.last_viewport.h <= 1080.0 * 0.55, "glance map should be compact (~52% height)");
        assert!(ui.hit_boxes.is_empty(), "glance map must have zero toolbar hitboxes");
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Release M to close")));
        assert!(!list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Settings")));
    }

    #[test]
    fn admin_right_click_opens_map_menu_and_emits_maptp_xy() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.is_admin_session = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, is_admin: true, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras { is_admin: true, ..Default::default() };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let center = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);

        ui.handle_event_with_settings(
            UiEvent::RightDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.map_menu.open, "admin right-click on empty map should open MapContextMenu");
        assert!(wps.is_empty());

        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let tp_row = ui
            .last_map_menu_hit
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, a)| *a == MapContextAction::AdminTeleportHere)
            .map(|(r, _)| *r)
            .expect("AdminTeleportHere row must be present");

        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tp_row.x + 10.0, y: tp_row.y + 8.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.map_menu.open);
        assert!(acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("maptp_xy "))));
        assert!(acts.contains(&UiAction::CloseFullMap));
    }

    #[test]
    fn multi_death_bags_render_and_dismiss_individually_and_creature_ping_labels_format() {
        use crate::hud::beacons::DeathWaypointState;

        let mut death = DeathWaypointState::default();
        let now = 1_700_000_000u64;
        death.on_death("bag_a".into(), [0.0, 0.0, 100.0], 10.0, 1, now + 840);
        death.on_death("bag_b".into(), [120_000.0, -80_000.0, 100.0], 20.0, 1, now + 45);
        let mut wps = death.as_waypoints_at(1, 50001, now);
        assert_eq!(wps.len(), 2);

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.selected_wp_id = Some("bag_a".into());
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);

        // Clicking 1-click Dismiss on bag_a removes ONLY bag_a and leaves bag_b intact!
        let dismiss_hb = ui
            .hit_boxes
            .iter()
            .find(|b| matches!(b.id, HitId::DismissDeathBag(_)))
            .copied()
            .expect("selected death bag should expose 1-click dismiss hitbox");
        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: dismiss_hb.x + 4.0, y: dismiss_hb.y + 4.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(acts.contains(&UiAction::DismissDeathWaypoint("bag_a".into())));
        assert_eq!(wps.len(), 1);
        assert_eq!(wps[0].id, "bag_b");

        // Creature ping label helper prefers creature species/level over plain sender name.
        let p = crate::pings::Ping {
            id: 7,
            pos: [0.0; 3],
            by: "Jon".into(),
            color_hex: "D9A441".into(),
            duration_s: 20.0,
        };
        assert_eq!(ping_map_label(&p, Some("Lv 145 Rex")), "Lv 145 Rex");
        assert_eq!(ping_map_label(&p, None), "Jon");
    }

    #[test]
    fn minimap_edge_pins_far_friend_and_respects_names_zoom_and_independent_layers() {
        use crate::hud::draw_cmd::DrawCmd;
        use crate::map::atlas::ResourceHotspot;

        let mut ui = MapUiState::default();
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot {
            steam_id: 76561198000000001,
            tribe_id: 50001,
            player_pos: [0.0, 0.0, 100.0], // UV (0.5, 0.5)
            ..Default::default()
        };
        // Shane (`Sismeel`) far across the island (outside 3x zoom crop!).
        let far_friend = LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Sismeel".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [300_000.0, -240_000.0, 100.0],
            yaw_deg: 90.0,
            hp_pct: 100.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let players = vec![far_friend];
        let mut atlas = builtin_fallback_atlas("TheIsland");
        atlas.loaded_from_server = true;
        atlas.resources[0].id = "rich_metal".into();
        atlas.resources[0].total_nodes = 1482;
        atlas.resources[0].hotspots = vec![ResourceHotspot { lat: 50.0, lon: 50.0, count: 25, radius_deg: 0.5 }];

        let death_wp = Waypoint {
            id: "death_far".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Death Bag".into(),
            icon: WaypointIcon::Skull,
            color_hex: "FF7979".into(),
            world: [-320_000.0, 280_000.0, 100.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::DEATH_DEFAULT,
            is_death: true,
        };
        let normal_wp = Waypoint {
            id: "wp_near".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Base".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [10_000.0, 0.0, 100.0],
            show_3d: false,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let mut wps = vec![death_wp, normal_wp];
        let mut strokes = Vec::new();
        let extras = MapDrawExtras {
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            ..Default::default()
        };

        // 1. Default minimap (show_edge_pins=true, show_player_names=true):
        // Far friend `Sismeel` is rim-pinned with compact 6-char tag `"Sismee"`, and far death bag is rim-pinned too!
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Sismee")));
        assert!(list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { tex: TextureRef::ArkUi { tex: ArkUiTex::IconPlayerCorpse, .. }, .. }
        )));

        // 2. Toggle Mini Names OFF -> name tag disappears while edge pin remains.
        let mut acts = Vec::new();
        ui.apply_hit(HitId::SetMinimapNamesToggle, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!(!cfg.minimap.show_player_names);
        let mut list_no_names = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_no_names, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(!list_no_names.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Sismee")));

        // 3. Independent Death Bags vs Waypoints layer: turning waypoints OFF keeps death bag visible;
        // turning death_bags OFF hides death bag while keeping normal waypoint visible!
        cfg.minimap_layers.waypoints = false;
        cfg.minimap_layers.death_bags = true;
        let mut list_db_only = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_db_only, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list_db_only.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { tex: TextureRef::ArkUi { tex: ArkUiTex::IconPlayerCorpse, .. }, .. }
        )));
        assert!(!list_db_only.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { tex: TextureRef::ArkUi { tex: ArkUiTex::IconMapMarker, .. }, .. }
        )));

        // 4. Independent Resources vs Spawns layer: with spawns=false and resources=true, active resource
        // hotspots render on minimap!
        cfg.minimap_layers.spawns = false;
        cfg.minimap_layers.resources = true;
        ui.active_resources.insert("rich_metal".into());
        let mut list_res_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_res_on, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        cfg.minimap_layers.resources = false;
        let mut list_res_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_res_off, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        assert!(list_res_on.cmds.len() > list_res_off.cmds.len(), "active resource hotspot should render independently of spawns layer");

        // 5. Minimap Zoom stepper + Customize Minimap Layers button.
        let zoom0 = cfg.minimap.zoom;
        ui.apply_hit(HitId::SetMinimapZoomPlus, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!((cfg.minimap.zoom - (zoom0 + 0.5)).abs() < 1e-3);
        ui.apply_hit(HitId::SetMinimapZoomMinus, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!((cfg.minimap.zoom - zoom0).abs() < 1e-3);
        ui.settings_tab = SettingsTab::Map;
        ui.apply_hit(HitId::SetOpenLayersTab, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(ui.settings_tab, SettingsTab::Layers);

        // 6. Settings Layers tab renders all 14 Mini + Full layer buttons cleanly.
        ui.full_open = true;
        ui.interactive = true;
        ui.settings_open = true;
        let mut list_layers = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_layers, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        let mini_btns = ui.hit_boxes.iter().filter(|b| matches!(b.id, HitId::SetLayerMini(_))).count();
        let full_btns = ui.hit_boxes.iter().filter(|b| matches!(b.id, HitId::SetLayerFull(_))).count();
        assert_eq!(mini_btns, 14);
        assert_eq!(full_btns, 14);
    }

    #[test]
    fn legacy_zero_steam64_strokes_support_undo_redo_clear_and_eraser() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot {
            steam_id: 76561198090749127,
            tribe_id: 100_001,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let legacy_a = DrawStroke {
            id: "drw_49127_1".into(),
            owner_steam_id: 0,
            owner_name: "Jon".into(),
            tribe_id: 100_001,
            scope: ShareScope::Everyone,
            color_hex: "FFB020".into(),
            width_px: 3.0,
            points: vec![[2000, 2000], [8000, 2000]],
        };
        let legacy_b = DrawStroke {
            id: "drw_49127_2".into(),
            owner_steam_id: 0,
            owner_name: "Jon".into(),
            tribe_id: 100_001,
            scope: ShareScope::Everyone,
            color_hex: "3DA66B".into(),
            width_px: 3.0,
            points: vec![[2000, 5000], [8000, 5000]],
        };
        let rival_stroke = DrawStroke {
            id: "drw_99999_1".into(),
            owner_steam_id: 76561198000099999,
            owner_name: "Rival".into(),
            tribe_id: 200_002,
            scope: ShareScope::Everyone,
            color_hex: "D95848".into(),
            width_px: 3.0,
            points: vec![[2000, 8000], [8000, 8000]],
        };
        let mut strokes = vec![rival_stroke.clone(), legacy_a.clone(), legacy_b.clone()];

        // 1. Undo removes legacy_b (NOT rival), pushes onto redo_strokes, emits mapdraw_del!
        let mut undo_acts = Vec::new();
        ui.apply_hit(HitId::DrawUndo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut undo_acts);
        assert_eq!(strokes.len(), 2);
        assert!(!strokes.iter().any(|s| s.id == "drw_49127_2"));
        assert_eq!(ui.redo_strokes.len(), 1);
        assert!(undo_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_2")));

        // 2. Redo restores legacy_b and re-syncs mapdraw!
        let mut redo_acts = Vec::new();
        ui.apply_hit(HitId::DrawRedo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut redo_acts);
        assert_eq!(strokes.len(), 3);
        assert!(strokes.iter().any(|s| s.id == "drw_49127_2"));
        assert!(ui.redo_strokes.is_empty());
        assert!(redo_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw drw_49127_2|"))));

        // 3. Eraser hovers and erases legacy_a at midpoint UV (0.5, 0.2) -> screen (350, 200), pushing to redo_strokes!
        ui.draw_tool = DrawTool::Eraser;
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: 350.0, y: 200.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(ui.hovered_stroke_id.as_deref(), Some("drw_49127_1"));
        let erase_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: 350.0, y: 200.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        ui.handle_event_with_settings(
            UiEvent::LeftUp { x: 350.0, y: 200.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!strokes.iter().any(|s| s.id == "drw_49127_1"));
        assert_eq!(ui.redo_strokes.len(), 1);
        assert!(erase_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_1")));

        // 4. Ctrl+Y restores erased stroke, then Clear deletes BOTH legacy strokes while keeping rival's untouched!
        let ky_acts = ui.handle_event_with_settings(
            UiEvent::KeyRedo,
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(strokes.iter().any(|s| s.id == "drw_49127_1"));
        assert!(ky_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw drw_49127_1|"))));

        let mut clear_acts = Vec::new();
        ui.apply_hit(HitId::DrawClear, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut clear_acts);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].id, "drw_99999_1");
        assert!(clear_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_1")));
        assert!(clear_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_2")));
        assert!(ui.toast.as_ref().is_some_and(|(m, _, _)| m == "Cleared 2 drawing(s)"));
    }

    #[test]
    fn line_tool_pen_full_length_and_right_drag_pan_in_draw_mode() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.zoom = 2.0;
        ui.pan_u = 0.5;
        ui.pan_v = 0.5;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 2.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // 1. Line tool commits a crisp 2-point straight stroke from start to end.
        ui.draw_tool = DrawTool::Line;
        ui.handle_event_with_settings(UiEvent::LeftDown { x: 150.0, y: 150.0, shift: false }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 300.0, y: 250.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 550.0, y: 450.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::LeftUp { x: 550.0, y: 450.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points.len(), 2);

        // 2. Pen tool draws a long wavy curve (>150 sampled points) and preserves the tail without truncating!
        ui.draw_tool = DrawTool::Pen;
        ui.handle_event_with_settings(UiEvent::LeftDown { x: 120.0, y: 300.0, shift: false }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        for i in 1..=180 {
            let x = 120.0 + (i as f32) * 2.5;
            let y = 300.0 + ((i as f32) * 0.55).sin() * 40.0;
            ui.handle_event_with_settings(UiEvent::MouseMove { x, y }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        }
        let end_x = 120.0 + 180.0 * 2.5;
        let end_y = 300.0 + (180.0f32 * 0.55).sin() * 40.0;
        ui.handle_event_with_settings(UiEvent::LeftUp { x: end_x, y: end_y }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 2);
        let pen_stroke = &strokes[1];
        assert!(pen_stroke.points.len() <= MAX_WIRE_DRAW_POINTS);
        let (exp_u, exp_v) = fullmap_screen_to_uv(end_x, end_y, ui.last_viewport).unwrap();
        let last = pen_stroke.points.last().unwrap();
        assert!((last[0] as f32 - exp_u * 10_000.0).abs() <= 5.0, "pen tail was truncated: {last:?}");
        assert!((last[1] as f32 - exp_v * 10_000.0).abs() <= 5.0, "pen tail was truncated: {last:?}");

        // 3. Right-drag in draw_mode pans cleanly without creating a stroke or waypoint!
        let pan_u_before = ui.pan_u;
        let pan_v_before = ui.pan_v;
        ui.handle_event_with_settings(UiEvent::RightDown { x: 350.0, y: 350.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(ui.right_dragging_pan);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 420.0, y: 390.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::RightUp { x: 420.0, y: 390.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(!ui.right_dragging_pan);
        assert!(ui.pan_u < pan_u_before && ui.pan_v < pan_v_before, "right-drag should pan map");
        assert_eq!(strokes.len(), 2, "right-drag pan must not create a stroke");
        assert!(wps.is_empty(), "right-drag pan must not create a waypoint");

        // 4. Drawing toolbar fits cleanly inside a narrow map panel without clipping past its right edge!
        let mut narrow_list = DrawList::new(640.0, 480.0);
        ui.draw_to_list(&mut narrow_list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        let panel_right = ui.last_panel_rect[0] + ui.last_panel_rect[2];
        for hb in &ui.hit_boxes {
            if matches!(
                hb.id,
                HitId::DrawToolPen
                    | HitId::DrawToolLine
                    | HitId::DrawToolEraser
                    | HitId::DrawColor(_)
                    | HitId::DrawWidthMinus
                    | HitId::DrawWidthPlus
                    | HitId::DrawScope
                    | HitId::DrawUndo
                    | HitId::DrawRedo
                    | HitId::DrawClear
            ) {
                assert!(
                    hb.x + hb.w <= panel_right + 1.0,
                    "draw toolbar button {:?} overflowed panel right edge ({} > {panel_right})",
                    hb.id,
                    hb.x + hb.w
                );
            }
        }
    }

    #[test]
    fn fps_cap_slider_click_drag_release_presets_and_focus_cancel() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.settings_open = true;
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Render Settings drawer at 1080p and verify slider + all 6 preset hit boxes exist cleanly.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        let [tx, ty, tw, th] = ui.last_fps_slider_rect;
        assert!(tw > 100.0 && th >= 16.0, "expected valid FPS slider track rect, got {:?}", ui.last_fps_slider_rect);
        let preset_hits: Vec<HitBox> = ui
            .hit_boxes
            .iter()
            .copied()
            .filter(|b| matches!(b.id, HitId::SetFpsPreset(_)))
            .collect();
        assert_eq!(preset_hits.len(), FPS_CAP_PRESETS.len());

        // 1. Clicking left edge of slider starts dragging, sets 30 FPS in-memory (no disk write yet),
        //    and does NOT pan the map.
        let pan_before = (ui.pan_u, ui.pan_v);
        let down_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tx, y: ty + th * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.dragging_fps_slider);
        assert!(!ui.dragging_pan);
        assert_eq!(cfg.fps_cap, Some(30));
        assert!(down_acts.contains(&UiAction::MinimapSettingsChanged));
        assert!(!down_acts.contains(&UiAction::SaveMinimapSettings));

        // 2. Dragging horizontally to exact fraction for 144 FPS updates live in-memory without saving disk.
        let x144 = tx + tw * fps_cap_to_slider_frac(Some(144));
        let move_acts = ui.handle_event_with_settings(
            UiEvent::MouseMove { x: x144, y: ty + th * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(144));
        assert!(move_acts.contains(&UiAction::MinimapSettingsChanged));
        assert!(!move_acts.contains(&UiAction::SaveMinimapSettings));
        assert_eq!((ui.pan_u, ui.pan_v), pan_before);

        // 3. Releasing mouse stops dragging and emits atomic disk save.
        let up_acts = ui.handle_event_with_settings(
            UiEvent::LeftUp { x: x144, y: ty + th * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_fps_slider);
        assert_eq!(cfg.fps_cap, Some(144));
        assert!(up_acts.contains(&UiAction::SaveMinimapSettings));

        // 4. Dragging to far right snaps cleanly to Unlimited (`Some(0)`).
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tx + tw, y: ty + th * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(0));
        let cancel_acts = ui.handle_event_with_settings(
            UiEvent::CancelDrags,
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_fps_slider);
        assert!(cancel_acts.contains(&UiAction::SaveMinimapSettings));

        // 5. Clicking a preset button (`165`, then `Unl`) applies immediately and saves atomically.
        let hit_165 = preset_hits.iter().find(|b| b.id == HitId::SetFpsPreset(165)).unwrap();
        let p_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: hit_165.x + hit_165.w * 0.5, y: hit_165.y + hit_165.h * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(165));
        assert!(p_acts.contains(&UiAction::SaveMinimapSettings));

        let hit_unl = preset_hits.iter().find(|b| b.id == HitId::SetFpsPreset(0)).unwrap();
        let u_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: hit_unl.x + hit_unl.w * 0.5, y: hit_unl.y + hit_unl.h * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(0));
        assert!(u_acts.contains(&UiAction::SaveMinimapSettings));

        // 6. Verify Settings drawer fits cleanly inside 720p viewport without overlapping or clipping presets.
        let mut list_720 = DrawList::new(1280.0, 720.0);
        ui.draw_to_list(&mut list_720, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        assert!(ui.last_fps_slider_rect[2] > 100.0);
        let drawer_right = ui.last_panel_rect[0] + ui.last_panel_rect[2] + 4.0 + 244.0;
        for hb in &ui.hit_boxes {
            if matches!(hb.id, HitId::SetFpsSlider | HitId::SetFpsPreset(_)) {
                assert!(hb.x + hb.w <= drawer_right + 1.0, "FPS control {:?} overflowed drawer", hb.id);
            }
        }
    }
}
