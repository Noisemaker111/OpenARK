//! Minimal, non-neon FCanvas UI for the compact top-right minimap, transparent full map,
//! interactive drawing & waypoint tools, built-in Dino & Resource Spawn Explorer, and settings drawer.

use crate::hud::canvas::{CanvasCtx, Color, FontKind, MarkerShape, palette};
use crate::hud::widgets::{ButtonRect, QuickButton, WorldHudSnapshot, draw_minimap_widgets};
use crate::map::atlas::{LandmarkKind, MapAtlas};
use crate::map::coords;
use crate::map::protocol::{
    DrawStroke, EntityPinKind, MapEntityPin, ShareScope, Waypoint, WaypointIcon, encode_draw_cmd,
    encode_draw_del_cmd, encode_waypoint_cmd, encode_waypoint_del_cmd, should_display_shared,
    simplify_stroke,
};
use crate::map::settings::{
    self, LayerFilter, MapImageryMode, MapSettings, MinimapAnchor, MinimapShape, next_accent_hex,
    next_ping_vk, vk_label,
};
use crate::map::tiles::{self, TileMeta};
use crate::pings::ActivePing;
use core::ffi::c_void;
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFocus {
    None,
    SpawnSearch,
    WaypointName,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    MouseMove { x: f32, y: f32 },
    LeftDown { x: f32, y: f32, shift: bool },
    LeftUp { x: f32, y: f32 },
    RightDown { x: f32, y: f32 },
    MiddleDown { x: f32, y: f32 },
    Wheel { x: f32, y: f32, delta: i32 },
    Char(char),
    Backspace,
    Enter,
}

#[derive(Clone, Debug)]
pub enum UiAction {
    SendWire(String),
    PersistLocalData,
    QueueWorldPing([f32; 3]),
    CloseFullMap,
    ToggleInteractive,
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
    Quick(QuickButton),
    TopTerrain,
    TopDraw,
    TopSpawns,
    TopSettings,
    TopInteractive,
    TopClose,
    DrawColor(usize),
    DrawWidthMinus,
    DrawWidthPlus,
    DrawScope,
    DrawUndo,
    DrawClear,
    WpNameBox,
    WpIconCycle,
    WpColorCycle,
    WpScopeCycle,
    WpMinimapToggle,
    WpDelete,
    SpawnTabDinos,
    SpawnTabResources,
    SpawnSearchBox,
    SpawnPinMinimap,
    SpawnItem(usize),
    SpawnScrollUp,
    SpawnScrollDown,
    SetTab(SettingsTab),
    // Settings actions
    SetMinimapToggle,
    SetMinimapSizeMinus,
    SetMinimapSizePlus,
    SetMinimapOpacityMinus,
    SetMinimapOpacityPlus,
    SetMinimapShape,
    SetMinimapRotation,
    SetMinimapAnchor,
    SetMinimapImagery,
    SetFullmapToggle,
    SetFullmapOpacityMinus,
    SetFullmapOpacityPlus,
    SetFullmapInteractiveDefault,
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
    SetHudQuickButtons,
}

pub struct MapUiState {
    pub full_open: bool,
    pub interactive: bool,
    pub pan_u: f32,
    pub pan_v: f32,
    pub zoom: f32,
    pub cursor: [f32; 2],
    pub dragging_pan: bool,
    pub last_drag: [f32; 2],
    pub draw_mode: bool,
    pub draw_color_idx: usize,
    pub draw_width: f32,
    pub draw_scope: ShareScope,
    pub active_stroke: Vec<[f32; 2]>,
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
    pub text_focus: TextFocus,
    pub last_viewport: FullMapViewport,
    pub last_panel_rect: [f32; 4],
    hit_boxes: Vec<HitBox>,
    next_id_seq: u64,
}

impl Default for MapUiState {
    fn default() -> Self {
        Self {
            full_open: false,
            interactive: false,
            pan_u: 0.5,
            pan_v: 0.5,
            zoom: 1.0,
            cursor: [640.0, 360.0],
            dragging_pan: false,
            last_drag: [0.0, 0.0],
            draw_mode: false,
            draw_color_idx: 0,
            draw_width: 2.5,
            draw_scope: ShareScope::Tribe,
            active_stroke: Vec::new(),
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
            text_focus: TextFocus::None,
            last_viewport: FullMapViewport { x: 200.0, y: 100.0, w: 600.0, h: 600.0, center_u: 0.5, center_v: 0.5, zoom: 1.0 },
            last_panel_rect: [200.0, 100.0, 600.0, 600.0],
            hit_boxes: Vec::new(),
            next_id_seq: 1,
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

    pub fn wants_text_input(&self) -> bool {
        self.full_open && self.interactive && self.text_focus != TextFocus::None
    }

    /// Processes a single queued input event from `ProcessMessage` and returns side-effect actions.
    pub fn handle_event(
        &mut self,
        ev: UiEvent,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        waypoints: &mut Vec<Waypoint>,
        strokes: &mut Vec<DrawStroke>,
    ) -> Vec<UiAction> {
        let mut actions = Vec::new();
        match ev {
            UiEvent::MouseMove { x, y } => {
                self.cursor = [x, y];
                if self.dragging_pan {
                    let dx = x - self.last_drag[0];
                    let dy = y - self.last_drag[1];
                    self.last_drag = [x, y];
                    let vp = self.last_viewport;
                    if vp.w > 1.0 && vp.h > 1.0 {
                        self.pan_u -= dx / (vp.w * self.zoom.max(1.0));
                        self.pan_v -= dy / (vp.h * self.zoom.max(1.0));
                        self.clamp_pan();
                    }
                } else if self.draw_mode && !self.active_stroke.is_empty() {
                    if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                        let pt = [u * 10_000.0, v * 10_000.0];
                        if let Some(last) = self.active_stroke.last() {
                            let d2 = (pt[0] - last[0]).powi(2) + (pt[1] - last[1]).powi(2);
                            if d2 >= 64.0 {
                                self.active_stroke.push(pt);
                            }
                        }
                    }
                }
            }
            UiEvent::LeftDown { x, y, shift } => {
                self.cursor = [x, y];
                // Hit-test buttons & drawers first (top-most first).
                if let Some(hit) = self.hit_boxes.iter().rev().find(|b| b.contains(x, y)).copied() {
                    self.apply_hit(hit.id, snap, atlas, waypoints, strokes, &mut actions);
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
                        if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                            self.active_stroke.clear();
                            self.active_stroke.push([u * 10_000.0, v * 10_000.0]);
                        }
                    } else {
                        // Check if clicking an existing waypoint to select it.
                        if let Some(wp_id) = self.pick_waypoint(x, y, snap, waypoints) {
                            self.selected_wp_id = Some(wp_id);
                        } else {
                            self.selected_wp_id = None;
                            self.dragging_pan = true;
                            self.last_drag = [x, y];
                        }
                    }
                }
            }
            UiEvent::LeftUp { x, y } => {
                self.cursor = [x, y];
                self.dragging_pan = false;
                if self.draw_mode && self.active_stroke.len() >= 2 {
                    let raw_u16: Vec<[u16; 2]> = self
                        .active_stroke
                        .iter()
                        .map(|p| [p[0].clamp(0.0, 10_000.0) as u16, p[1].clamp(0.0, 10_000.0) as u16])
                        .collect();
                    let mut simplified = simplify_stroke(&raw_u16, 18.0);
                    if simplified.len() > 64 {
                        simplified = simplify_stroke(&raw_u16, 48.0);
                        simplified.truncate(64);
                    }
                    self.active_stroke.clear();
                    if simplified.len() >= 2 {
                        let id = self.alloc_id("drw", snap.steam_id);
                        let stroke = DrawStroke {
                            id,
                            owner_steam_id: snap.steam_id,
                            owner_name: "You".into(),
                            tribe_id: snap.tribe_id,
                            scope: self.draw_scope,
                            color_hex: COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()].into(),
                            width_px: self.draw_width,
                            points: simplified,
                        };
                        if stroke.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_draw_cmd(&stroke)));
                        }
                        strokes.push(stroke);
                        actions.push(UiAction::PersistLocalData);
                    }
                } else {
                    self.active_stroke.clear();
                }
            }
            UiEvent::RightDown { x, y } => {
                self.cursor = [x, y];
                self.text_focus = TextFocus::None;
                if self.full_open && self.point_in_map_canvas(x, y) {
                    if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                        let (wx, wy) = snap.gps.uv_to_world(u, v);
                        let (lat, lon) = snap.gps.world_to_lat_lon(wx, wy);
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
                            world: [wx, wy, snap.player_pos[2]],
                            show_3d: false,
                            show_minimap: true,
                        };
                        if wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(&wp)));
                        }
                        waypoints.push(wp);
                        self.selected_wp_id = Some(id);
                        actions.push(UiAction::PersistLocalData);
                    }
                }
            }
            UiEvent::MiddleDown { x, y } => {
                self.cursor = [x, y];
                if self.full_open && self.point_in_map_canvas(x, y) {
                    if let Some((u, v)) = fullmap_screen_to_uv(x, y, self.last_viewport) {
                        let (wx, wy) = snap.gps.uv_to_world(u, v);
                        actions.push(UiAction::QueueWorldPing([wx, wy, snap.player_pos[2]]));
                    }
                }
            }
            UiEvent::Wheel { x, y, delta } => {
                self.cursor = [x, y];
                if self.spawns_open && x < self.last_viewport.x {
                    if delta > 0 {
                        self.spawn_scroll = self.spawn_scroll.saturating_sub(2);
                    } else {
                        self.spawn_scroll = self.spawn_scroll.saturating_add(2);
                    }
                } else if self.full_open && self.point_in_map_canvas(x, y) {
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
                                if wp.name.len() < 28 {
                                    wp.name.push(ch);
                                    actions.push(UiAction::PersistLocalData);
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
                        wp.name.pop();
                        actions.push(UiAction::PersistLocalData);
                    }
                }
                TextFocus::None => {}
            },
            UiEvent::Enter => {
                if self.text_focus == TextFocus::WaypointName {
                    if let Some(wp) = self.selected_wp_mut(waypoints) {
                        if wp.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
                }
                self.text_focus = TextFocus::None;
            }
        }
        actions
    }

    fn selected_wp_mut<'a>(&self, waypoints: &'a mut [Waypoint]) -> Option<&'a mut Waypoint> {
        let id = self.selected_wp_id.as_deref()?;
        waypoints.iter_mut().find(|w| w.id == id)
    }

    fn point_in_map_canvas(&self, x: f32, y: f32) -> bool {
        let v = self.last_viewport;
        x >= v.x && x <= v.x + v.w && y >= v.y && y <= v.y + v.h
    }

    fn pick_waypoint(&self, x: f32, y: f32, snap: &WorldHudSnapshot, waypoints: &[Waypoint]) -> Option<String> {
        let mut best: Option<(f32, String)> = None;
        for wp in waypoints {
            let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
            let [sx, sy] = uv_to_fullmap_screen(u, v, self.last_viewport);
            let d2 = (sx - x).powi(2) + (sy - y).powi(2);
            if d2 <= 16.0 * 16.0 && best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                best = Some((d2, wp.id.clone()));
            }
        }
        best.map(|(_, id)| id)
    }

    fn apply_hit(
        &mut self,
        id: HitId,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        waypoints: &mut Vec<Waypoint>,
        strokes: &mut Vec<DrawStroke>,
        actions: &mut Vec<UiAction>,
    ) {
        self.text_focus = TextFocus::None;
        match id {
            HitId::Quick(QuickButton::Map) => {
                self.full_open = !self.full_open;
                if self.full_open {
                    self.interactive = true;
                }
            }
            HitId::Quick(QuickButton::Terrain) | HitId::TopTerrain => {
                settings::update(|s| {
                    let next = match s.fullmap.imagery {
                        MapImageryMode::Stylized => MapImageryMode::Terrain,
                        MapImageryMode::Terrain => MapImageryMode::Stylized,
                    };
                    s.fullmap.imagery = next;
                    s.minimap.imagery = next;
                });
            }
            HitId::Quick(QuickButton::Spawns) | HitId::TopSpawns => {
                self.full_open = true;
                self.spawns_open = !self.spawns_open;
            }
            HitId::Quick(QuickButton::Draw) | HitId::TopDraw => {
                self.full_open = true;
                self.draw_mode = !self.draw_mode;
            }
            HitId::Quick(QuickButton::Settings) | HitId::TopSettings => {
                self.full_open = true;
                self.settings_open = !self.settings_open;
            }
            HitId::TopInteractive => actions.push(UiAction::ToggleInteractive),
            HitId::TopClose => actions.push(UiAction::CloseFullMap),
            HitId::DrawColor(i) => self.draw_color_idx = i % COLOR_SWATCHES.len(),
            HitId::DrawWidthMinus => self.draw_width = (self.draw_width - 0.5).clamp(1.0, 8.0),
            HitId::DrawWidthPlus => self.draw_width = (self.draw_width + 0.5).clamp(1.0, 8.0),
            HitId::DrawScope => self.draw_scope = self.draw_scope.next(),
            HitId::DrawUndo => {
                if let Some(pos) = strokes.iter().rposition(|s| s.owner_steam_id == snap.steam_id) {
                    let removed = strokes.remove(pos);
                    if removed.scope != ShareScope::Private {
                        actions.push(UiAction::SendWire(encode_draw_del_cmd(&removed.id)));
                    }
                    actions.push(UiAction::PersistLocalData);
                }
            }
            HitId::DrawClear => {
                let mut i = 0;
                while i < strokes.len() {
                    if strokes[i].owner_steam_id == snap.steam_id {
                        let rem = strokes.remove(i);
                        if rem.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_draw_del_cmd(&rem.id)));
                        }
                    } else {
                        i += 1;
                    }
                }
                actions.push(UiAction::PersistLocalData);
            }
            HitId::WpNameBox => self.text_focus = TextFocus::WaypointName,
            HitId::WpIconCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    wp.icon = wp.icon.next();
                    if wp.scope != ShareScope::Private {
                        actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                    }
                    actions.push(UiAction::PersistLocalData);
                }
            }
            HitId::WpColorCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    let cur = COLOR_SWATCHES.iter().position(|c| c.eq_ignore_ascii_case(&wp.color_hex)).unwrap_or(0);
                    wp.color_hex = COLOR_SWATCHES[(cur + 1) % COLOR_SWATCHES.len()].into();
                    if wp.scope != ShareScope::Private {
                        actions.push(UiAction::SendWire(encode_waypoint_cmd(wp)));
                    }
                    actions.push(UiAction::PersistLocalData);
                }
            }
            HitId::WpScopeCycle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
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
            HitId::WpMinimapToggle => {
                if let Some(wp) = self.selected_wp_mut(waypoints) {
                    wp.show_minimap = !wp.show_minimap;
                    actions.push(UiAction::PersistLocalData);
                }
            }
            HitId::WpDelete => {
                if let Some(id) = self.selected_wp_id.take() {
                    if let Some(pos) = waypoints.iter().position(|w| w.id == id) {
                        let rem = waypoints.remove(pos);
                        if rem.scope != ShareScope::Private {
                            actions.push(UiAction::SendWire(encode_waypoint_del_cmd(&rem.id)));
                        }
                        actions.push(UiAction::PersistLocalData);
                    }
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
                self.pin_spawns_to_minimap = !self.pin_spawns_to_minimap;
                let pinned = self.pin_spawns_to_minimap;
                settings::update(|s| s.minimap_layers.spawns = pinned);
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
            HitId::SetMinimapToggle => settings::update(|s| s.minimap.enabled = !s.minimap.enabled),
            HitId::SetMinimapSizeMinus => settings::update(|s| s.minimap.size_px = (s.minimap.size_px - 15.0).clamp(130.0, 360.0)),
            HitId::SetMinimapSizePlus => settings::update(|s| s.minimap.size_px = (s.minimap.size_px + 15.0).clamp(130.0, 360.0)),
            HitId::SetMinimapOpacityMinus => settings::update(|s| s.minimap.opacity = (s.minimap.opacity - 0.1).clamp(0.25, 1.0)),
            HitId::SetMinimapOpacityPlus => settings::update(|s| s.minimap.opacity = (s.minimap.opacity + 0.1).clamp(0.25, 1.0)),
            HitId::SetMinimapShape => settings::update(|s| {
                s.minimap.shape = match s.minimap.shape {
                    MinimapShape::Square => MinimapShape::Circle,
                    MinimapShape::Circle => MinimapShape::Square,
                };
            }),
            HitId::SetMinimapRotation => settings::update(|s| s.minimap.heading_up = !s.minimap.heading_up),
            HitId::SetMinimapAnchor => settings::update(|s| {
                s.minimap.anchor = match s.minimap.anchor {
                    MinimapAnchor::TopRight => MinimapAnchor::TopLeft,
                    MinimapAnchor::TopLeft => MinimapAnchor::BottomLeft,
                    MinimapAnchor::BottomLeft => MinimapAnchor::BottomRight,
                    MinimapAnchor::BottomRight => MinimapAnchor::TopRight,
                };
            }),
            HitId::SetMinimapImagery => settings::update(|s| {
                s.minimap.imagery = match s.minimap.imagery {
                    MapImageryMode::Stylized => MapImageryMode::Terrain,
                    MapImageryMode::Terrain => MapImageryMode::Stylized,
                };
            }),
            HitId::SetFullmapToggle => settings::update(|s| s.fullmap.enabled = !s.fullmap.enabled),
            HitId::SetFullmapOpacityMinus => settings::update(|s| s.fullmap.opacity = (s.fullmap.opacity - 0.08).clamp(0.30, 0.98)),
            HitId::SetFullmapOpacityPlus => settings::update(|s| s.fullmap.opacity = (s.fullmap.opacity + 0.08).clamp(0.30, 0.98)),
            HitId::SetFullmapInteractiveDefault => settings::update(|s| s.fullmap.open_interactive = !s.fullmap.open_interactive),
            HitId::SetLayerMini(idx) => settings::update(|s| s.minimap_layers.toggle(idx)),
            HitId::SetLayerFull(idx) => settings::update(|s| s.fullmap_layers.toggle(idx)),
            HitId::SetPingEnabled => settings::update(|s| s.ping.enabled = !s.ping.enabled),
            HitId::SetPingKeyCycle => settings::update(|s| s.ping.key_vk = next_ping_vk(s.ping.key_vk)),
            HitId::SetPingColorCycle => settings::update(|s| s.ping.color_hex = next_accent_hex(&s.ping.color_hex).into()),
            HitId::SetPingDurMinus => settings::update(|s| s.ping.duration_s = s.ping.duration_s.saturating_sub(5).clamp(5, 120)),
            HitId::SetPingDurPlus => settings::update(|s| s.ping.duration_s = s.ping.duration_s.saturating_add(5).clamp(5, 120)),
            HitId::SetPingScaleMinus => settings::update(|s| s.ping.scale = (s.ping.scale - 0.1).clamp(0.6, 2.0)),
            HitId::SetPingScalePlus => settings::update(|s| s.ping.scale = (s.ping.scale + 0.1).clamp(0.6, 2.0)),
            HitId::SetPingEdgeToggle => settings::update(|s| s.ping.show_offscreen_edge = !s.ping.show_offscreen_edge),
            HitId::SetHudCoords => settings::update(|s| s.widgets.show_coords = !s.widgets.show_coords),
            HitId::SetHudClock => settings::update(|s| s.widgets.show_clock = !s.widgets.show_clock),
            HitId::SetHudBiome => settings::update(|s| s.widgets.show_biome = !s.widgets.show_biome),
            HitId::SetHudTemp => settings::update(|s| s.widgets.show_temp = !s.widgets.show_temp),
            HitId::SetHudFahrenheit => settings::update(|s| s.widgets.use_fahrenheit = !s.widgets.use_fahrenheit),
            HitId::SetHudQuickButtons => settings::update(|s| s.widgets.show_quick_buttons = !s.widgets.show_quick_buttons),
        }
    }

    /// Renders the compact minimap, docked HUD widgets, optional transparent full map, and cursor.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        ctx: &CanvasCtx,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        self.hit_boxes.clear();

        if cfg.minimap.enabled {
            self.draw_minimap(ctx, snap, cfg, atlas, pings, waypoints, strokes, entities, is_friend);
        }

        if self.full_open {
            self.draw_full_map(ctx, snap, cfg, atlas, pings, waypoints, strokes, entities, is_friend);
            if self.interactive {
                draw_custom_cursor(ctx, self.cursor[0], self.cursor[1]);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_minimap(
        &mut self,
        ctx: &CanvasCtx,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        let size = cfg.minimap.size_px.clamp(130.0, 360.0);
        let margin = cfg.minimap.margin_px.clamp(4.0, 64.0);
        let (x, y) = match cfg.minimap.anchor {
            MinimapAnchor::TopRight => (ctx.clip_x - size - margin, margin),
            MinimapAnchor::TopLeft => (margin, margin),
            MinimapAnchor::BottomRight => (ctx.clip_x - size - margin, ctx.clip_y - size - margin - 74.0),
            MinimapAnchor::BottomLeft => (margin, ctx.clip_y - size - margin - 74.0),
        };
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
        let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.minimap.imagery, snap.native_map_tex_res);
        // Heading-up rotates map opposite to player heading so "forward" points straight up (-90 deg).
        let rot_rad = if cfg.minimap.heading_up {
            (snap.player_yaw_deg + 90.0).to_radians()
        } else {
            0.0
        };

        if tile.tex_res >= 0x10000 {
            let (tu, tv, thw, thh) = remap_tile_uv(pu, pv, uv_half, tile.meta);
            let tint = Color::rgba(1.0, 1.0, 1.0, alpha);
            if circular {
                ctx.draw_textured_circle(cx, cy, radius - 1.0, tu, tv, thw.min(thh), rot_rad, tint, tile.tex_res as *const c_void);
            } else {
                ctx.draw_textured_rect(x + 1.0, y + 1.0, size - 2.0, size - 2.0, tu, tv, thw, thh, rot_rad, tint, tile.tex_res as *const c_void);
            }
        } else {
            draw_minimap_vector_grid(ctx, rect, pu, pv, uv_half, cfg.minimap.heading_up, snap.player_yaw_deg, alpha);
        }

        let layers = cfg.minimap_layers;

        // Spawn Explorer overlay pinned to minimap
        if layers.spawns || self.pin_spawns_to_minimap {
            self.draw_spawn_overlays_minimap(ctx, snap, atlas, rect, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up);
        }

        // Drawings layer
        if layers.drawings {
            for stroke in strokes {
                if !should_display_shared(
                    stroke.scope,
                    stroke.owner_steam_id,
                    stroke.tribe_id,
                    snap.steam_id,
                    snap.tribe_id,
                    is_friend,
                ) {
                    continue;
                }
                let col = Color::from_hex(&stroke.color_hex, 0.85);
                let mut seg = Vec::new();
                for p in &stroke.points {
                    let u = p[0] as f32 / 10_000.0;
                    let v = p[1] as f32 / 10_000.0;
                    if let Some(sp) = project_to_minimap(
                        u,
                        v,
                        pu,
                        pv,
                        cfg.minimap.zoom,
                        cfg.minimap.heading_up,
                        snap.player_yaw_deg,
                        rect,
                    ) {
                        seg.push(sp);
                    } else if seg.len() >= 2 {
                        ctx.draw_polyline(&seg, (stroke.width_px * 0.7).max(1.2), col);
                        seg.clear();
                    } else {
                        seg.clear();
                    }
                }
                if seg.len() >= 2 {
                    ctx.draw_polyline(&seg, (stroke.width_px * 0.7).max(1.2), col);
                }
            }
        }

        // Landmarks (Obelisks / Caves)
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
                if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect) {
                    let shape = if lm.kind == LandmarkKind::Obelisk { MarkerShape::Boss } else { MarkerShape::Cave };
                    ctx.draw_marker_shape(sx, sy, 4.5, shape, Color::from_hex(&lm.color_hex, 0.95), palette::OUTLINE);
                }
            }
        }

        // Server-synced entities (Players / Tribe / Tames / Beds)
        for ent in entities {
            if !entity_visible(ent, layers) {
                continue;
            }
            let [u, v] = snap.gps.world_to_uv(ent.world[0], ent.world[1]);
            if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect) {
                draw_entity_pin(ctx, sx, sy, ent, false);
            }
        }

        // Waypoints
        if layers.waypoints {
            for wp in waypoints {
                if !wp.show_minimap {
                    continue;
                }
                if !should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
                if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect) {
                    ctx.draw_marker_shape(sx, sy, 4.5, wp.icon.shape(), Color::from_hex(&wp.color_hex, 0.96), palette::OUTLINE);
                }
            }
        }

        // Live pings (with smooth end-of-life fade)
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                if let Some([sx, sy]) = project_to_minimap(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect) {
                    let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                    ctx.draw_ping_arrow(sx, sy, 0.65, Color::from_hex(&p.ping.color_hex, 0.98 * fade), palette::OUTLINE.with_alpha(fade));
                }
            }
        }

        // Player heading chevron & subtle camera look direction (instant 0 ms every frame)
        let arrow_rad = coords::yaw_to_screen_angle_rad(snap.player_yaw_deg, rot_rad);
        let cam_rad = coords::yaw_to_screen_angle_rad(snap.camera_yaw_deg, rot_rad);
        ctx.draw_line(cx, cy, cx + cam_rad.cos() * 14.0, cy + cam_rad.sin() * 14.0, 1.5, palette::ACCENT.with_alpha(0.45));
        ctx.draw_chevron(cx, cy, arrow_rad, 6.5, palette::TEXT_PRIMARY, palette::OUTLINE);

        // Crisp subtle 1 px border + minimal North indicator
        if circular {
            ctx.stroke_circle(cx, cy, radius, 1.0, 64, palette::BORDER);
        } else {
            ctx.stroke_rect(x, y, size, size, 1.0, palette::BORDER);
        }
        let n_angle = if cfg.minimap.heading_up {
            -std::f32::consts::FRAC_PI_2 - (snap.player_yaw_deg + 90.0).to_radians()
        } else {
            -std::f32::consts::FRAC_PI_2
        };
        let nx = cx + n_angle.cos() * (radius - 9.0);
        let ny = cy + n_angle.sin() * (radius - 9.0);
        ctx.draw_text_centered(nx, ny, "N", FontKind::Small, 0.72, palette::TEXT_MUTED, true, true);

        // Docked HUD widgets below minimap
        let hover = if self.interactive { Some(self.cursor) } else { None };
        let btns: Vec<ButtonRect> = draw_minimap_widgets(
            ctx,
            snap,
            &cfg.widgets,
            x,
            y + size,
            size,
            cfg.minimap.imagery == MapImageryMode::Terrain,
            self.spawns_open,
            self.draw_mode,
            self.settings_open,
            hover,
        );
        for b in btns {
            self.hit_boxes.push(HitBox { x: b.x, y: b.y, w: b.w, h: b.h, id: HitId::Quick(b.action) });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_full_map(
        &mut self,
        ctx: &CanvasCtx,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        entities: &[MapEntityPin],
        is_friend: &dyn Fn(u64) -> bool,
    ) {
        let frac = cfg.fullmap.screen_fraction.clamp(0.45, 0.90);
        let map_side = (ctx.clip_y * frac).min(ctx.clip_x * 0.62).max(360.0);
        let top_bar_h = 30.0;
        let sub_bar_h = if self.draw_mode || self.selected_wp_id.is_some() { 28.0 } else { 0.0 };
        let left_w = if self.spawns_open { 236.0 } else { 0.0 };
        let right_w = if self.settings_open { 244.0 } else { 0.0 };

        let total_w = (left_w + map_side + right_w).min(ctx.clip_x - 24.0);
        let total_h = (top_bar_h + map_side + sub_bar_h).min(ctx.clip_y - 24.0);
        let px = ((ctx.clip_x - total_w) * 0.5).max(12.0);
        let py = ((ctx.clip_y - total_h) * 0.5).max(12.0);
        let map_x = px + left_w;
        let map_y = py + top_bar_h;
        let map_w = (total_w - left_w - right_w).max(260.0);
        let map_h = (total_h - top_bar_h - sub_bar_h).max(260.0);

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

        let alpha = cfg.fullmap.opacity.clamp(0.30, 0.98);
        ctx.fill_rect(px, py, total_w, total_h, palette::BG_PANEL.with_alpha(alpha));
        ctx.stroke_rect(px, py, total_w, total_h, 1.0, palette::BORDER);

        // Top toolbar (flat, crisp, zero clutter)
        ctx.fill_rect(px, py, total_w, top_bar_h, palette::BG_SURFACE.with_alpha(0.94));
        ctx.draw_line(px, py + top_bar_h, px + total_w, py + top_bar_h, 1.0, palette::BORDER);

        let cursor_label = if let Some((cu, cv)) = fullmap_screen_to_uv(self.cursor[0], self.cursor[1], vp) {
            let (wx, wy) = snap.gps.uv_to_world(cu, cv);
            let (la, lo) = snap.gps.world_to_lat_lon(wx, wy);
            format!("{}   {la:04.1}, {lo:04.1}   {:.1}x", snap.map_name, self.zoom)
        } else {
            format!("{}   {:.1}, {:.1}   {:.1}x", snap.map_name, snap.lat, snap.lon, self.zoom)
        };
        ctx.draw_text(px + 10.0, py + 7.0, &cursor_label, FontKind::Small, 0.86, palette::TEXT_PRIMARY);

        // Right-aligned toolbar buttons
        let buttons = [
            ("Close", HitId::TopClose, false, 48.0),
            (if self.interactive { "Walk (Tab)" } else { "Cursor (Tab)" }, HitId::TopInteractive, !self.interactive, 84.0),
            ("Settings", HitId::TopSettings, self.settings_open, 64.0),
            ("Spawns", HitId::TopSpawns, self.spawns_open, 58.0),
            ("Draw", HitId::TopDraw, self.draw_mode, 48.0),
            (
                if cfg.fullmap.imagery == MapImageryMode::Terrain { "Terrain" } else { "Stylized" },
                HitId::TopTerrain,
                cfg.fullmap.imagery == MapImageryMode::Terrain,
                64.0,
            ),
        ];
        let mut bx = px + total_w - 6.0;
        for (label, hid, active, bw) in buttons {
            bx -= bw;
            self.draw_btn(ctx, bx, py + 4.0, bw, 22.0, label, active, hid);
            bx -= 4.0;
        }

        // Map imagery or clean vector grid
        let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res);
        let uv_half = (0.5 / self.zoom.max(1.0)).min(0.5);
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
                tile.tex_res as *const c_void,
            );
        } else {
            draw_fullmap_vector_grid(ctx, vp);
        }

        // Subtle GPS grid lines every 10 Lat/Lon
        draw_fullmap_gps_ticks(ctx, vp, snap);

        let layers = cfg.fullmap_layers;

        // Spawn Explorer zones & resource heat circles
        if layers.spawns {
            self.draw_spawn_overlays_fullmap(ctx, snap, atlas, vp);
        }

        // Drawings
        if layers.drawings {
            for stroke in strokes {
                if !should_display_shared(stroke.scope, stroke.owner_steam_id, stroke.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let col = Color::from_hex(&stroke.color_hex, 0.92);
                let mut pts = Vec::with_capacity(stroke.points.len());
                for p in &stroke.points {
                    let s = uv_to_fullmap_screen(p[0] as f32 / 10_000.0, p[1] as f32 / 10_000.0, vp);
                    if point_in_rect(s[0], s[1], map_x, map_y, map_w, map_h) {
                        pts.push(s);
                    } else if pts.len() >= 2 {
                        ctx.draw_polyline(&pts, stroke.width_px, col);
                        pts.clear();
                    } else {
                        pts.clear();
                    }
                }
                if pts.len() >= 2 {
                    ctx.draw_polyline(&pts, stroke.width_px, col);
                }
            }
            if self.active_stroke.len() >= 2 {
                let col = Color::from_hex(COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()], 0.95);
                let pts: Vec<[f32; 2]> = self
                    .active_stroke
                    .iter()
                    .map(|p| uv_to_fullmap_screen(p[0] / 10_000.0, p[1] / 10_000.0, vp))
                    .collect();
                ctx.draw_polyline(&pts, self.draw_width, col);
            }
        }

        // Landmarks (Obelisks & Caves)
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

        // Entities (Players / Tribe / Tames / Beds)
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

        // Waypoints
        if layers.waypoints {
            for wp in waypoints {
                if !should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                    continue;
                }
                let [u, v] = snap.gps.world_to_uv(wp.world[0], wp.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if !point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                    continue;
                }
                let selected = self.selected_wp_id.as_deref() == Some(wp.id.as_str());
                if selected {
                    ctx.stroke_circle(sx, sy, 10.0, 1.5, 24, palette::ACCENT);
                }
                ctx.draw_marker_shape(sx, sy, 6.5, wp.icon.shape(), Color::from_hex(&wp.color_hex, 0.98), palette::OUTLINE);
                ctx.draw_text_centered(sx, sy - 14.0, &wp.name, FontKind::Small, 0.76, palette::TEXT_PRIMARY, true, false);
            }
        }

        // Pings
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, map_w - 8.0, map_h - 8.0) {
                    ctx.draw_ping_arrow(sx, sy, 0.9, Color::from_hex(&p.ping.color_hex, 0.98), palette::OUTLINE);
                    if !p.ping.by.is_empty() {
                        ctx.draw_text_centered(sx, sy - 20.0, &p.ping.by, FontKind::Small, 0.75, palette::TEXT_PRIMARY, true, false);
                    }
                }
            }
        }

        // Local player marker
        let [pu, pv] = snap.gps.world_to_uv(snap.player_pos[0], snap.player_pos[1]);
        let [psx, psy] = uv_to_fullmap_screen(pu, pv, vp);
        if point_in_rect(psx, psy, map_x, map_y, map_w, map_h) {
            ctx.draw_chevron(psx, psy, snap.player_yaw_deg.to_radians(), 8.0, palette::TEXT_PRIMARY, palette::OUTLINE);
        }

        // Subtle hint at bottom-left of map canvas
        let hint = if self.draw_mode {
            "Left-drag: draw  |  Wheel: zoom  |  WASD: walk"
        } else {
            "Drag: pan  |  Right-click: waypoint  |  Shift+Click / Middle: ping  |  WASD: walk"
        };
        ctx.draw_text(map_x + 8.0, map_y + map_h - 17.0, hint, FontKind::Small, 0.72, palette::TEXT_MUTED);

        // Optional bottom sub-bar (Draw controls or selected Waypoint editor)
        if sub_bar_h > 0.0 {
            let sy = map_y + map_h;
            ctx.fill_rect(px, sy, total_w, sub_bar_h, palette::BG_SURFACE.with_alpha(0.95));
            ctx.draw_line(px, sy, px + total_w, sy, 1.0, palette::BORDER);
            if self.draw_mode {
                self.draw_drawing_bar(ctx, px + 8.0, sy + 4.0);
            } else if let Some(wp) = self.selected_wp_id.as_deref().and_then(|id| waypoints.iter().find(|w| w.id == id)) {
                self.draw_waypoint_bar(ctx, px + 8.0, sy + 4.0, wp);
            }
        }

        // Left Spawn Explorer drawer
        if self.spawns_open {
            self.draw_spawns_drawer(ctx, px, map_y, left_w, map_h, atlas);
        }

        // Right Settings drawer
        if self.settings_open {
            self.draw_settings_drawer(ctx, map_x + map_w, map_y, right_w, map_h, cfg);
        }
    }

    fn draw_drawing_bar(&mut self, ctx: &CanvasCtx, mut x: f32, y: f32) {
        ctx.draw_text(x, y + 3.0, "Brush:", FontKind::Small, 0.78, palette::TEXT_MUTED);
        x += 44.0;
        for (i, hex) in COLOR_SWATCHES.iter().enumerate() {
            ctx.fill_rect(x, y + 2.0, 16.0, 16.0, Color::from_hex(hex, 1.0));
            let bcol = if i == self.draw_color_idx { palette::TEXT_PRIMARY } else { palette::BORDER };
            ctx.stroke_rect(x, y + 2.0, 16.0, 16.0, if i == self.draw_color_idx { 2.0 } else { 1.0 }, bcol);
            self.hit_boxes.push(HitBox { x, y: y + 2.0, w: 16.0, h: 16.0, id: HitId::DrawColor(i) });
            x += 20.0;
        }
        x += 8.0;
        self.draw_btn(ctx, x, y, 22.0, 20.0, "-", false, HitId::DrawWidthMinus);
        x += 24.0;
        ctx.draw_text_centered(x + 16.0, y + 10.0, &format!("{:.1}", self.draw_width), FontKind::Small, 0.76, palette::TEXT_PRIMARY, true, true);
        x += 34.0;
        self.draw_btn(ctx, x, y, 22.0, 20.0, "+", false, HitId::DrawWidthPlus);
        x += 30.0;
        self.draw_btn(ctx, x, y, 86.0, 20.0, &format!("Share: {}", self.draw_scope.label()), self.draw_scope != ShareScope::Private, HitId::DrawScope);
        x += 92.0;
        self.draw_btn(ctx, x, y, 44.0, 20.0, "Undo", false, HitId::DrawUndo);
        x += 48.0;
        self.draw_btn(ctx, x, y, 48.0, 20.0, "Clear", false, HitId::DrawClear);
    }

    fn draw_waypoint_bar(&mut self, ctx: &CanvasCtx, mut x: f32, y: f32, wp: &Waypoint) {
        let focused = self.text_focus == TextFocus::WaypointName;
        ctx.fill_rect(x, y, 146.0, 20.0, palette::BG_PANEL);
        ctx.stroke_rect(x, y, 146.0, 20.0, 1.0, if focused { palette::ACCENT } else { palette::BORDER });
        let txt = if focused { format!("{}_", wp.name) } else { wp.name.clone() };
        ctx.draw_text(x + 5.0, y + 3.0, &txt, FontKind::Small, 0.78, palette::TEXT_PRIMARY);
        self.hit_boxes.push(HitBox { x, y, w: 146.0, h: 20.0, id: HitId::WpNameBox });
        x += 152.0;

        self.draw_btn(ctx, x, y, 68.0, 20.0, &format!("Icon: {}", wp.icon.wire()), false, HitId::WpIconCycle);
        x += 72.0;
        ctx.fill_rect(x, y + 2.0, 18.0, 16.0, Color::from_hex(&wp.color_hex, 1.0));
        ctx.stroke_rect(x, y + 2.0, 18.0, 16.0, 1.0, palette::BORDER);
        self.hit_boxes.push(HitBox { x, y, w: 18.0, h: 20.0, id: HitId::WpColorCycle });
        x += 24.0;
        self.draw_btn(ctx, x, y, 88.0, 20.0, &format!("Share: {}", wp.scope.label()), wp.scope != ShareScope::Private, HitId::WpScopeCycle);
        x += 92.0;
        self.draw_btn(ctx, x, y, 66.0, 20.0, if wp.show_minimap { "Mini: On" } else { "Mini: Off" }, wp.show_minimap, HitId::WpMinimapToggle);
        x += 70.0;
        self.draw_btn(ctx, x, y, 52.0, 20.0, "Delete", false, HitId::WpDelete);
    }

    fn draw_spawns_drawer(&mut self, ctx: &CanvasCtx, x: f32, y: f32, w: f32, h: f32, atlas: &MapAtlas) {
        ctx.fill_rect(x, y, w, h, palette::BG_SURFACE.with_alpha(0.95));
        ctx.draw_line(x + w, y, x + w, y + h, 1.0, palette::BORDER);

        let pad = 8.0;
        let iw = w - pad * 2.0;
        let mut cy = y + 8.0;

        // Tabs: Dinos | Resources
        let tw = (iw - 4.0) * 0.5;
        self.draw_btn(ctx, x + pad, cy, tw, 20.0, "Dinos", self.spawn_tab == SpawnTab::Dinos, HitId::SpawnTabDinos);
        self.draw_btn(ctx, x + pad + tw + 4.0, cy, tw, 20.0, "Resources", self.spawn_tab == SpawnTab::Resources, HitId::SpawnTabResources);
        cy += 26.0;

        // Search box
        let focused = self.text_focus == TextFocus::SpawnSearch;
        ctx.fill_rect(x + pad, cy, iw, 22.0, palette::BG_PANEL);
        ctx.stroke_rect(x + pad, cy, iw, 22.0, 1.0, if focused { palette::ACCENT } else { palette::BORDER });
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

        // Pin to Minimap toggle
        self.draw_btn(
            ctx,
            x + pad,
            cy,
            iw,
            20.0,
            if self.pin_spawns_to_minimap { "Pinned to Minimap" } else { "Pin to Minimap" },
            self.pin_spawns_to_minimap,
            HitId::SpawnPinMinimap,
        );
        cy += 26.0;

        // Reserve bottom space for selected dino stat strip + scroll controls
        let stat_h = if self.spawn_tab == SpawnTab::Dinos && self.selected_dino.is_some() { 92.0 } else { 24.0 };
        let list_h = (y + h - cy - stat_h - 8.0).max(40.0);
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
                    self.draw_list_row(ctx, x + pad, cy, iw, row_h - 2.0, &label, active, HitId::SpawnItem(idx));
                    cy += row_h;
                }
                if let Some(d) = self.selected_dino.and_then(|i| atlas.dinos.get(i)) {
                    let sy = y + h - stat_h - 4.0;
                    ctx.fill_rect(x + pad, sy, iw, stat_h, palette::BG_PANEL);
                    ctx.stroke_rect(x + pad, sy, iw, stat_h, 1.0, palette::BORDER);
                    ctx.draw_text(x + pad + 6.0, sy + 5.0, &d.name, FontKind::Small, 0.84, palette::TEXT_PRIMARY);
                    let role = match (d.rideable, d.flyer) {
                        (true, true) => "Flyer",
                        (true, false) => "Rideable",
                        _ => "Unrideable",
                    };
                    let l1 = format!("{}  |  {}  |  Max {}", d.diet, role, d.max_level);
                    ctx.draw_text(x + pad + 6.0, sy + 22.0, &l1, FontKind::Small, 0.72, palette::TEXT_MUTED);
                    let l2 = format!("Head x{:.1}  |  {}", d.head_mult, d.taming_method);
                    ctx.draw_text(x + pad + 6.0, sy + 37.0, &l2, FontKind::Small, 0.72, palette::TEXT_MUTED);
                    if !d.traps.is_empty() {
                        ctx.draw_text(x + pad + 6.0, sy + 52.0, &format!("Trap: {}", d.traps), FontKind::Small, 0.72, palette::TEXT_PRIMARY);
                    }
                    if !d.egg_temp.is_empty() {
                        ctx.draw_text(x + pad + 6.0, sy + 67.0, &format!("Egg: {}", d.egg_temp), FontKind::Small, 0.72, palette::TEXT_MUTED);
                    }
                }
            }
            SpawnTab::Resources => {
                let matches = atlas.search_resources(&self.spawn_search);
                let start = self.spawn_scroll.min(matches.len().saturating_sub(1));
                for &idx in matches.iter().skip(start).take(max_rows) {
                    let r = &atlas.resources[idx];
                    let active = self.active_resources.contains(&r.id);
                    self.draw_list_row(ctx, x + pad + 14.0, cy, iw - 14.0, row_h - 2.0, &r.name, active, HitId::SpawnItem(idx));
                    ctx.fill_rect(x + pad, cy + 4.0, 10.0, 10.0, Color::from_hex(&r.color_hex, 0.95));
                    cy += row_h;
                }
            }
        }

        // Scroll up / down buttons
        let sby = y + h - 22.0;
        if !(self.spawn_tab == SpawnTab::Dinos && self.selected_dino.is_some()) {
            self.draw_btn(ctx, x + pad, sby, tw, 18.0, "Up", false, HitId::SpawnScrollUp);
            self.draw_btn(ctx, x + pad + tw + 4.0, sby, tw, 18.0, "Down", false, HitId::SpawnScrollDown);
        }
    }

    fn draw_settings_drawer(&mut self, ctx: &CanvasCtx, x: f32, y: f32, w: f32, h: f32, cfg: &MapSettings) {
        ctx.fill_rect(x, y, w, h, palette::BG_SURFACE.with_alpha(0.95));
        ctx.draw_line(x, y, x, y + h, 1.0, palette::BORDER);

        let pad = 8.0;
        let iw = w - pad * 2.0;
        let mut cy = y + 8.0;

        let tabs = [
            ("Map", SettingsTab::Map),
            ("Layers", SettingsTab::Layers),
            ("Pings", SettingsTab::Pings),
            ("HUD", SettingsTab::Hud),
        ];
        let tw = (iw - 9.0) / 4.0;
        for (i, (lbl, tab)) in tabs.iter().enumerate() {
            self.draw_btn(ctx, x + pad + i as f32 * (tw + 3.0), cy, tw, 20.0, lbl, self.settings_tab == *tab, HitId::SetTab(*tab));
        }
        cy += 28.0;

        match self.settings_tab {
            SettingsTab::Map => {
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Minimap", cfg.minimap.enabled, HitId::SetMinimapToggle);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Mini Size", &format!("{:.0}px", cfg.minimap.size_px), HitId::SetMinimapSizeMinus, HitId::SetMinimapSizePlus);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Mini Opacity", &format!("{:.0}%", cfg.minimap.opacity * 100.0), HitId::SetMinimapOpacityMinus, HitId::SetMinimapOpacityPlus);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Shape", if cfg.minimap.shape == MinimapShape::Circle { "Circle" } else { "Square" }, HitId::SetMinimapShape);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Rotation", if cfg.minimap.heading_up { "Heading" } else { "North-Up" }, HitId::SetMinimapRotation);
                let anchor_lbl = match cfg.minimap.anchor {
                    MinimapAnchor::TopRight => "Top-R",
                    MinimapAnchor::TopLeft => "Top-L",
                    MinimapAnchor::BottomRight => "Bot-R",
                    MinimapAnchor::BottomLeft => "Bot-L",
                };
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Corner", anchor_lbl, HitId::SetMinimapAnchor);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Mini View", if cfg.minimap.imagery == MapImageryMode::Terrain { "Terrain" } else { "Stylized" }, HitId::SetMinimapImagery);
                cy += 6.0;
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Custom M Map", cfg.fullmap.enabled, HitId::SetFullmapToggle);
                self.draw_stepper_row(ctx, x + pad, &mut cy, iw, "Map Opacity", &format!("{:.0}%", cfg.fullmap.opacity * 100.0), HitId::SetFullmapOpacityMinus, HitId::SetFullmapOpacityPlus);
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Open Cursor", cfg.fullmap.open_interactive, HitId::SetFullmapInteractiveDefault);
            }
            SettingsTab::Layers => {
                ctx.draw_text(x + pad, cy, "Layer", FontKind::Small, 0.76, palette::TEXT_MUTED);
                ctx.draw_text(x + pad + iw - 92.0, cy, "Mini", FontKind::Small, 0.76, palette::TEXT_MUTED);
                ctx.draw_text(x + pad + iw - 42.0, cy, "Full", FontKind::Small, 0.76, palette::TEXT_MUTED);
                cy += 18.0;
                for (i, name) in LayerFilter::layer_names().iter().enumerate() {
                    ctx.draw_text(x + pad, cy + 3.0, name, FontKind::Small, 0.78, palette::TEXT_PRIMARY);
                    let m_on = cfg.minimap_layers.get(i);
                    let f_on = cfg.fullmap_layers.get(i);
                    self.draw_btn(ctx, x + pad + iw - 96.0, cy, 42.0, 18.0, if m_on { "On" } else { "Off" }, m_on, HitId::SetLayerMini(i));
                    self.draw_btn(ctx, x + pad + iw - 48.0, cy, 44.0, 18.0, if f_on { "On" } else { "Off" }, f_on, HitId::SetLayerFull(i));
                    cy += 22.0;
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
                self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Quick Bar", cfg.widgets.show_quick_buttons, HitId::SetHudQuickButtons);
            }
        }
    }

    fn draw_spawn_overlays_fullmap(&self, ctx: &CanvasCtx, snap: &WorldHudSnapshot, atlas: &MapAtlas, vp: FullMapViewport) {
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
        for res in &atlas.resources {
            if !self.active_resources.contains(&res.id) {
                continue;
            }
            let base = Color::from_hex(&res.color_hex, 0.35);
            let ring = Color::from_hex(&res.color_hex, 0.85);
            for &[lat2, lon2, dens] in &res.cells {
                let (wx, wy) = snap.gps.lat_lon_to_world(lat2 as f32 * 0.5, lon2 as f32 * 0.5);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, vp.x + 4.0, vp.y + 4.0, vp.w - 8.0, vp.h - 8.0) {
                    let r = (3.0 + (dens as f32).min(8.0) * 1.4) * (vp.zoom.sqrt());
                    ctx.fill_circle(sx, sy, r, 16, base);
                    ctx.stroke_circle(sx, sy, r, 1.0, 16, ring);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_spawn_overlays_minimap(
        &self,
        ctx: &CanvasCtx,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        rect: MinimapRect,
        pu: f32,
        pv: f32,
        zoom: f32,
        heading_up: bool,
    ) {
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
        for res in &atlas.resources {
            if !self.active_resources.contains(&res.id) {
                continue;
            }
            let fill = Color::from_hex(&res.color_hex, 0.50);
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

    fn draw_btn(&mut self, ctx: &CanvasCtx, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        let hover = self.interactive && self.cursor[0] >= x && self.cursor[0] <= x + w && self.cursor[1] >= y && self.cursor[1] <= y + h;
        let bg = if active {
            palette::BG_ACTIVE
        } else if hover {
            palette::BG_HOVER
        } else {
            palette::BG_PANEL
        };
        let border = if active { palette::ACCENT } else { palette::BORDER };
        ctx.fill_rect(x, y, w, h, bg);
        ctx.stroke_rect(x, y, w, h, 1.0, border);
        ctx.draw_text_centered(x + w * 0.5, y + h * 0.5, label, FontKind::Small, 0.74, palette::TEXT_PRIMARY, true, true);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    fn draw_list_row(&mut self, ctx: &CanvasCtx, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        let hover = self.interactive && self.cursor[0] >= x && self.cursor[0] <= x + w && self.cursor[1] >= y && self.cursor[1] <= y + h;
        if active || hover {
            ctx.fill_rect(x, y, w, h, if active { palette::BG_ACTIVE } else { palette::BG_HOVER });
        }
        ctx.draw_text(x + 5.0, y + 3.0, label, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    fn draw_toggle_row(&mut self, ctx: &CanvasCtx, x: f32, cy: &mut f32, w: f32, label: &str, on: bool, id: HitId) {
        ctx.draw_text(x, *cy + 3.0, label, FontKind::Small, 0.78, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 54.0, *cy, 54.0, 20.0, if on { "On" } else { "Off" }, on, id);
        *cy += 24.0;
    }

    fn draw_cycle_row(&mut self, ctx: &CanvasCtx, x: f32, cy: &mut f32, w: f32, label: &str, val: &str, id: HitId) {
        ctx.draw_text(x, *cy + 3.0, label, FontKind::Small, 0.78, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 82.0, *cy, 82.0, 20.0, val, false, id);
        *cy += 24.0;
    }

    fn draw_stepper_row(
        &mut self,
        ctx: &CanvasCtx,
        x: f32,
        cy: &mut f32,
        w: f32,
        label: &str,
        val: &str,
        minus_id: HitId,
        plus_id: HitId,
    ) {
        ctx.draw_text(x, *cy + 3.0, label, FontKind::Small, 0.78, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 86.0, *cy, 20.0, 20.0, "-", false, minus_id);
        ctx.draw_text_centered(x + w - 43.0, *cy + 10.0, val, FontKind::Small, 0.75, palette::TEXT_PRIMARY, true, true);
        self.draw_btn(ctx, x + w - 20.0, *cy, 20.0, 20.0, "+", false, plus_id);
        *cy += 24.0;
    }
}

fn remap_tile_uv(u: f32, v: f32, uv_half: f32, meta: TileMeta) -> (f32, f32, f32, f32) {
    let su = meta.uv_max[0] - meta.uv_min[0];
    let sv = meta.uv_max[1] - meta.uv_min[1];
    (meta.uv_min[0] + u * su, meta.uv_min[1] + v * sv, uv_half * su, uv_half * sv)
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

fn draw_entity_pin(ctx: &CanvasCtx, sx: f32, sy: f32, ent: &MapEntityPin, show_label: bool) {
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
            ctx.draw_marker_shape(sx, sy, 4.5, MarkerShape::Base, palette::BED, palette::OUTLINE);
            if show_label && !ent.name.is_empty() {
                ctx.draw_text_centered(sx, sy + 9.0, &ent.name, FontKind::Small, 0.68, palette::BED, true, false);
            }
        }
    }
}

fn draw_minimap_vector_grid(
    ctx: &CanvasCtx,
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
        // Vertical line u = g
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
        // Horizontal line v = g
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

fn draw_fullmap_vector_grid(ctx: &CanvasCtx, vp: FullMapViewport) {
    ctx.fill_rect(vp.x, vp.y, vp.w, vp.h, palette::MAP_FALLBACK_BG);
}

fn draw_fullmap_gps_ticks(ctx: &CanvasCtx, vp: FullMapViewport, snap: &WorldHudSnapshot) {
    let grid_col = palette::GRID_LINE;
    for g in (10..=90).step_by(10) {
        let gf = g as f32;
        let (wx, wy) = snap.gps.lat_lon_to_world(gf, gf);
        let [u, v] = snap.gps.world_to_uv(wx, wy);
        let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
        if sx > vp.x + 12.0 && sx < vp.x + vp.w - 12.0 {
            ctx.draw_line(sx, vp.y, sx, vp.y + vp.h, 1.0, grid_col);
            ctx.draw_text(sx + 2.0, vp.y + 3.0, &format!("{g}"), FontKind::Small, 0.68, palette::TEXT_MUTED);
        }
        if sy > vp.y + 12.0 && sy < vp.y + vp.h - 12.0 {
            ctx.draw_line(vp.x, sy, vp.x + vp.w, sy, 1.0, grid_col);
            ctx.draw_text(vp.x + 3.0, sy + 2.0, &format!("{g}"), FontKind::Small, 0.68, palette::TEXT_MUTED);
        }
    }
}

fn draw_custom_cursor(ctx: &CanvasCtx, x: f32, y: f32) {
    let mut tris = [
        crate::hud::canvas::solid_tri([x - 1.0, y - 1.0], [x + 14.0, y + 6.0], [x + 5.0, y + 14.0], palette::OUTLINE),
        crate::hud::canvas::solid_tri([x, y], [x + 12.0, y + 5.5], [x + 4.8, y + 12.0], palette::TEXT_PRIMARY),
    ];
    ctx.draw_tris(&mut tris, None);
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

        let actions = ui.handle_event(UiEvent::RightDown { x: 350.0, y: 350.0 }, &snap, &atlas, &mut wps, &mut strokes);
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

        ui.handle_event(UiEvent::LeftDown { x: 150.0, y: 150.0, shift: false }, &snap, &atlas, &mut wps, &mut strokes);
        ui.handle_event(UiEvent::MouseMove { x: 250.0, y: 200.0 }, &snap, &atlas, &mut wps, &mut strokes);
        ui.handle_event(UiEvent::MouseMove { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes);
        let actions = ui.handle_event(UiEvent::LeftUp { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes);
        assert_eq!(strokes.len(), 1);
        assert!(actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw "))));

        // Undo removes our stroke and emits mapdraw_del
        let mut undo_actions = Vec::new();
        ui.apply_hit(HitId::DrawUndo, &snap, &atlas, &mut wps, &mut strokes, &mut undo_actions);
        assert!(strokes.is_empty());
        assert!(undo_actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw_del "))));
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
}
