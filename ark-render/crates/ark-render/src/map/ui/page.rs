//! The open map: one torn sheet of paper with a key on its left, the drawn map in the middle and
//! notes on its right. Everything keeps its place whatever is open. A screen too narrow for the
//! two columns gets a row of words under the map and slips of paper over it instead.

use super::*;
use ::ark_ui::paper_map::{self, INK, INK_FAINT, INK_SOFT, RED_INK, Rect, Word};
use ::ark_ui::paper_map::marks::{self, Look};
use game_toolkit::ptr::{DefaultUserAddr, Validity};

/// Paper left between the sheet's edge, its columns and the map.
const MARGIN: f32 = 16.0;
const GAP: f32 = 24.0;
const COLUMN: f32 = 236.0;
/// A narrower column cannot hold a settings row.
const COLUMN_MIN: f32 = 172.0;
const FOOT: f32 = 26.0;
const SCROLLBAR: f32 = 7.0;

/// Where the parts of the open map lie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Page {
    pub sheet: Rect,
    pub map: Rect,
    /// The key's and the notes' columns, when the screen has room for them.
    pub columns: Option<[Rect; 2]>,
}

pub(super) fn layout(clip_w: f32, clip_h: f32, fraction: f32) -> Page {
    let [_, _, iw, ih] = paper_map::inside([0.0, 0.0, 1.0, 1.0]);
    let (room_w, room_h) = ((clip_w - 8.0) * iw - 2.0 * MARGIN, (clip_h - 8.0) * ih - 2.0 * MARGIN);
    let wanted = clip_h * fraction.clamp(0.45, 0.90);
    let side = wanted.min(room_h).max(120.0);
    let column = ((room_w - side) * 0.5 - GAP).min(COLUMN);
    let (side, column) = if column >= COLUMN_MIN { (side, Some(column)) } else { (wanted.min(room_h - FOOT - 10.0).min(room_w).max(120.0), None) };
    let side = side.floor();
    let inner = [
        side + 2.0 * MARGIN + column.map_or(0.0, |c| 2.0 * (c + GAP)),
        side + 2.0 * MARGIN + if column.is_some() { 0.0 } else { FOOT + 10.0 },
    ];
    let (w, h) = (inner[0] / iw, inner[1] / ih);
    let sheet = [((clip_w - w) * 0.5).floor(), ((clip_h - h) * 0.5).floor(), w, h];
    let [ix, iy, ..] = paper_map::inside(sheet);
    let (x, y) = ((ix + MARGIN).floor(), (iy + MARGIN).floor());
    match column {
        Some(c) => {
            let map_x = (x + c + GAP).floor();
            Page { sheet, map: [map_x, y, side, side], columns: Some([[x, y, c, side], [map_x + side + GAP, y, c, side]]) }
        }
        None => Page { sheet, map: [x, y, side, side], columns: None },
    }
}

/// "ScorchedEarth_P" as a mapmaker would letter it.
pub(super) fn map_title(name: &str) -> String {
    let mut out = String::new();
    let mut last = ' ';
    for c in name.trim_end_matches("_P").chars() {
        if c == '_' {
            out.push(' ');
        } else {
            if c.is_ascii_uppercase() && last.is_ascii_lowercase() {
                out.push(' ');
            }
            out.push(c);
        }
        last = c;
    }
    out
}

/// `text` cut short to fit `room` pixels.
fn fitted(ctx: &DrawList, text: &str, room: f32, scale: f32) -> String {
    let mut shown = text.to_string();
    while shown.chars().count() > 3 && ctx.measure_text(&shown, FontKind::Small, scale).0 > room {
        shown = truncate_chars(text, shown.chars().count() - 1);
    }
    shown
}

fn heading(ctx: &mut DrawList, x: f32, y: f32, text: &str) {
    paper_map::letter(ctx, x, y, text, TextStyle::HeaderGoBold, 0.91, INK, TextAlign::Left);
}

fn line(ctx: &mut DrawList, x: f32, y: f32, text: &str, scale: f32, ink: Color, align: TextAlign) {
    paper_map::letter(ctx, x, y, text, TextStyle::UiSemiBold, scale, ink, align);
}

impl MapUiState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_full_map(
        &mut self,
        ctx: &mut DrawList,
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
        let page = layout(ctx.clip_x, ctx.clip_y, cfg.fullmap.screen_fraction);
        let [map_x, map_y, map_w, map_h] = page.map;
        self.last_panel_rect = page.sheet;
        self.clamp_pan();
        let vp = FullMapViewport { x: map_x, y: map_y, w: map_w, h: map_h, center_u: self.pan_u, center_v: self.pan_v, zoom: self.zoom };
        self.last_viewport = vp;

        paper_map::sheet(ctx, page.sheet);
        self.draw_picture(ctx, snap, cfg, extras, vp);
        self.draw_places(ctx, snap, cfg, atlas, pings, waypoints, strokes, tames, extras, is_friend, vp);
        paper_map::neatline(ctx, page.map);

        let admin = self.is_admin_session || extras.is_admin || snap.is_admin;
        let selected = self.selected_wp_id.as_deref().and_then(|id| waypoints.iter().find(|w| w.id == id));
        self.last_fps_slider_rect = [0.0; 4];
        match page.columns {
            Some([key, notes]) => {
                self.draw_key(ctx, key, snap, atlas, cfg, vp);
                self.draw_notes(ctx, notes, page.map, cfg, selected, admin);
            }
            None => self.draw_slips(ctx, page.map, snap, atlas, cfg, selected, vp),
        }
        self.draw_count_under_cursor(ctx, snap, vp);
    }

    /// ARK's map picture as ink and wash on the sheet.
    fn draw_picture(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, cfg: &MapSettings, extras: &MapDrawExtras<'_>, vp: FullMapViewport) {
        let uv_half = (0.5 / self.zoom.max(1.0)).min(0.5);
        let rect = [vp.x, vp.y, vp.w, vp.h];
        if let Some(tex) = extras.force_map_tile_tex {
            wash_with_strength(ctx, rect, [self.pan_u, self.pan_v], [uv_half; 2], 0.0, false, cfg.fullmap.opacity, tex);
            return;
        }
        let tile = tiles::resolve_zoomed_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res, self.zoom);
        if DefaultUserAddr::is_valid(tile.tex_res) {
            let (tu, tv, thw, thh) = remap_tile_uv(self.pan_u, self.pan_v, uv_half, tile.meta);
            wash_with_strength(ctx, rect, [tu, tv], [thw, thh], 0.0, false, cfg.fullmap.opacity, TextureRef::MapTile { native_res: tile.tex_res });
        }
    }

    /// Everything drawn on the map itself, back to front.
    #[allow(clippy::too_many_arguments)]
    fn draw_places(
        &mut self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        cfg: &MapSettings,
        atlas: &MapAtlas,
        pings: &[ActivePing],
        waypoints: &[Waypoint],
        strokes: &[DrawStroke],
        tames: &[MapTame],
        extras: &MapDrawExtras<'_>,
        is_friend: &dyn Fn(u64) -> bool,
        vp: FullMapViewport,
    ) {
        let layers = cfg.fullmap_layers;
        // Where a world position falls, if that is at least `margin` pixels inside the map.
        let place = |w: [f32; 3], margin: f32| {
            let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
            Some(uv_to_fullmap_screen(u, v, vp)).filter(|&[x, y]| point_in_rect(x, y, vp.x + margin, vp.y + margin, vp.w - margin * 2.0, vp.h - margin * 2.0))
        };
        let below = |w: [f32; 3]| is_below(atlas, w);
        let near = |c: [f32; 2], [x, y]: [f32; 2], r: f32| (c[0] - x).hypot(c[1] - y) <= r;

        if layers.show_grid {
            // ARK's drawn map has its own lines.
            draw_fullmap_gps_ticks(ctx, vp, snap, cfg.fullmap.imagery == MapImageryMode::Terrain);
        }
        if layers.spawns {
            self.draw_heat_fullmap(ctx, snap, vp);
        }
        if layers.resources {
            self.draw_resources_fullmap(ctx, snap, atlas, extras.known_notes, vp);
        }

        let landmarks: Vec<(&crate::map::atlas::LandmarkPin, [f32; 2])> = atlas
            .landmarks
            .iter()
            .filter(|lm| match lm.kind {
                LandmarkKind::Obelisk => layers.obelisks,
                LandmarkKind::Cave => layers.caves,
            })
            .map(|lm| {
                let (wx, wy) = snap.gps.lat_lon_to_world(lm.lat, lm.lon);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                (lm, uv_to_fullmap_screen(u, v, vp))
            })
            .collect();
        if layers.show_regions {
            let mut placed =
                regions::layout_fullmap_regions(&snap.map_name, snap.gps, vp.x, vp.y, vp.w, vp.h, vp.center_u, vp.center_v, vp.zoom);
            let pins: Vec<[f32; 2]> = landmarks.iter().map(|(_, at)| *at).collect();
            regions::clear_of_pins(&mut placed, &pins, 10.0);
            regions::draw_region_labels(ctx, &placed);
        }

        if layers.drawings {
            self.draw_strokes(ctx, snap, strokes, is_friend, vp);
        }

        for (lm, [x, y]) in landmarks {
            if !point_in_rect(x, y, vp.x + 6.0, vp.y + 6.0, vp.w - 12.0, vp.h - 12.0) {
                continue;
            }
            draw_landmark_pin(ctx, x, y, 18.0, lm);
            if lm.kind == LandmarkKind::Obelisk || self.zoom >= 1.6 {
                paper_map::letter_on_map(ctx, x, y + 16.0, &lm.name, TextStyle::UiSemiBold, 0.80, INK, TextAlign::Center);
            }
        }

        if layers.beds {
            for b in extras.beds {
                let Some(at) = place(b.world, 6.0) else { continue };
                if near(self.cursor, at, 15.0) {
                    ctx.stroke_circle(at[0], at[1], 14.0, 1.6, 24, RED_INK);
                }
                draw_bed_pin(ctx, at, 9.5, b.is_ready(), below(b.world));
                let label = if b.is_ready() { b.name.clone() } else { format!("{} ({})", b.name, b.cooldown_label()) };
                let ink = if b.is_ready() { INK } else { INK_SOFT };
                paper_map::letter_on_map(ctx, at[0], at[1] + 17.0, &label, TextStyle::UiSemiBold, 0.80, ink, TextAlign::Center);
            }
        }

        if layers.tames {
            let style = tame_pins::TamePinStyle { icon_px: 22.0, cluster_px: 18.0, hover: self.interactive.then_some(self.cursor) };
            let hovered = tame_pins::draw_tame_pins(ctx, tames, |w| place(w, 10.0), below, style);
            self.hovered_tames = hovered.map(|(at, members)| {
                let entries = members
                    .iter()
                    .map(|&i| TameMenuEntry { id: tames[i].id, name: tames[i].display_name().to_string(), title: tames[i].title() })
                    .collect();
                (at, entries)
            });
        }

        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else { continue };
                let Some([x, y]) = place(p.world, 4.0) else { continue };
                let key = if p.steam_id != 0 { p.steam_id } else { p.pid as u64 };
                if self.following_player_id == Some(key) || self.tracked_player_key == Some(key) {
                    ctx.stroke_circle(x, y, 11.0, 1.6, 24, RED_INK);
                }
                let col = if below(p.world) { marks::buried(col) } else { col };
                ctx.draw_chevron(x, y, p.yaw_deg.to_radians(), 7.0, col, INK);
                paper_map::letter_on_map(ctx, x, y - 14.0, &p.name, TextStyle::UiSemiBold, 0.84, paper_map::dye(col), TextAlign::Center);
            }
        }

        for wp in waypoints {
            let shown = if wp.is_death {
                layers.death_bags
            } else {
                layers.waypoints
                    && wp.display.contains(WaypointDisplay::MAP_ICON)
                    && should_display_shared(wp.scope, wp.owner_steam_id, wp.tribe_id, snap.steam_id, snap.tribe_id, is_friend)
            };
            let Some(at) = place(wp.world, 4.0).filter(|_| shown) else { continue };
            let [x, y] = at;
            let selected = self.selected_wp_id.as_deref() == Some(wp.id.as_str());
            if selected {
                ctx.stroke_circle(x, y, 15.0, 1.6, 24, RED_INK);
            }
            draw_waypoint_pin(ctx, x, y, wp, 9.5, below(wp.world));
            if wp.is_death && self.interactive && (selected || near(self.cursor, at, 30.0)) {
                let [cx, cy, side] = [x + 12.0, y - 12.0, 13.0];
                let ink = if point_in_rect(self.cursor[0], self.cursor[1], cx, cy, side, side) { RED_INK } else { INK };
                ctx.draw_line(cx + 3.0, cy + 3.0, cx + side - 3.0, cy + side - 3.0, 1.8, ink);
                ctx.draw_line(cx + side - 3.0, cy + 3.0, cx + 3.0, cy + side - 3.0, 1.8, ink);
                self.hit_boxes.push(HitBox { x: cx, y: cy, w: side, h: side, id: HitId::DismissDeathBag(self.death_dismiss_ids.len()) });
                self.death_dismiss_ids.push(wp.id.clone());
            }
            let ink = if wp.is_death { RED_INK } else { INK };
            paper_map::letter_on_map(ctx, x, y - 18.0, &wp.name, TextStyle::UiSemiBold, 0.87, ink, TextAlign::Center);
        }

        if layers.pings {
            for p in pings {
                if let Some([x, y]) = place(p.ping.pos, 4.0) {
                    let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                    draw_map_ping_pin(ctx, x, y, 0.9, fade, p, true, below(p.ping.pos));
                }
            }
        }

        if let Some([x, y]) = place(snap.player_pos, 0.0) {
            draw_you(ctx, x, y, snap.player_yaw_deg.to_radians(), 8.5);
        }
    }

    fn draw_strokes(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, strokes: &[DrawStroke], is_friend: &dyn Fn(u64) -> bool, vp: FullMapViewport) {
        let clip = [vp.x + 1.0, vp.y + 1.0, vp.x + vp.w - 1.0, vp.y + vp.h - 1.0];
        let erasing = self.draw_mode && self.draw_tool == DrawTool::Eraser;
        for stroke in strokes {
            if !should_display_shared(stroke.scope, stroke.owner_steam_id, stroke.tribe_id, snap.steam_id, snap.tribe_id, is_friend) {
                continue;
            }
            let hovered = erasing && self.hovered_stroke_id.as_deref() == Some(stroke.id.as_str());
            let (col, width) = if hovered { (RED_INK, stroke.width_px + 1.5) } else { (Color::from_hex(&stroke.color_hex, 0.94), stroke.width_px) };
            let pts: Vec<[f32; 2]> = stroke.points.iter().map(|p| uv_to_fullmap_screen(p[0] as f32 / 10_000.0, p[1] as f32 / 10_000.0, vp)).collect();
            draw_styled_stroke(ctx, &pts, Some(clip), width, col, 0.55);
        }
        if !self.active_stroke.is_empty() {
            let col = Color::from_hex(COLOR_SWATCHES[self.draw_color_idx % COLOR_SWATCHES.len()], 0.96);
            let pts: Vec<[f32; 2]> = self.active_stroke.iter().map(|p| uv_to_fullmap_screen(p[0] / 10_000.0, p[1] / 10_000.0, vp)).collect();
            draw_styled_stroke(ctx, &pts, Some(clip), self.draw_width, col, 0.55);
        }
        let [cx, cy] = self.cursor;
        if erasing && self.is_cursor_active() && self.point_in_map_canvas(cx, cy) {
            ctx.fill_circle(cx, cy, 12.0, 20, RED_INK.with_alpha(0.12));
            ctx.stroke_circle(cx, cy, 12.0, 1.5, 20, RED_INK.with_alpha(0.85));
        }
    }

    /// The left column: which map this is, and what can be marked on it.
    fn draw_key(&mut self, ctx: &mut DrawList, [x, y, w, h]: Rect, snap: &WorldHudSnapshot, atlas: &MapAtlas, cfg: &MapSettings, vp: FullMapViewport) {
        paper_map::letter(ctx, x, y + 11.0, &map_title(&snap.map_name).to_ascii_uppercase(), TextStyle::HeaderGoBold, 1.15, INK, TextAlign::Left);
        line(ctx, x, y + 33.0, &self.position_line(snap, vp), 0.84, INK_SOFT, TextAlign::Left);
        paper_map::rule(ctx, x, y + 45.0, w);
        let foot = if self.interactive { 46.0 } else { 0.0 };
        self.draw_key_list(ctx, [x, y + 54.0, w, h - 54.0 - foot], atlas, cfg);
        if self.interactive {
            self.draw_respawn_seal(ctx, x, y + h - 38.0, w);
        }
    }

    /// Latitude, longitude and zoom, under the cursor when it is over the map.
    fn position_line(&self, snap: &WorldHudSnapshot, vp: FullMapViewport) -> String {
        let (lat, lon) = match fullmap_screen_to_uv(self.cursor[0], self.cursor[1], vp).filter(|_| self.interactive) {
            Some((u, v)) => {
                let (wx, wy) = snap.gps.uv_to_world(u, v);
                snap.gps.world_to_lat_lon(wx, wy)
            }
            None => (snap.lat, snap.lon),
        };
        format!("Lat {lat:04.1}   Lon {lon:04.1}   {:.1}x", self.zoom)
    }

    fn draw_respawn_seal(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32) {
        let lit = self.suicide_modal.open || self.hovering(x, y, w.min(120.0), 38.0);
        paper_map::seal(ctx, [x, y, 41.0, 38.0], lit);
        marks::draw_tinted(ctx, "skull", x + 20.0, y + 19.0, 10.0, Look::Open, Some(Color::hex(0xB4483C, 1.0)));
        line(ctx, x + 50.0, y + 19.0, "Die & respawn", 0.87, if lit { RED_INK } else { INK_SOFT }, TextAlign::Left);
        self.hit_boxes.push(HitBox { x, y, w: w.min(150.0), h: 38.0, id: HitId::TopSuicide });
    }

    /// Resources and wild dinos: pick what the map marks.
    fn draw_key_list(&mut self, ctx: &mut DrawList, [x, y, w, h]: Rect, atlas: &MapAtlas, cfg: &MapSettings) {
        self.last_spawns_rect = [x, y, w, h];
        let dinos = self.spawn_tab == SpawnTab::Dinos;
        let half = (w - 8.0) * 0.5;
        self.draw_tab(ctx, x, y, half, 22.0, "Resources", !dinos, HitId::SpawnTabResources);
        self.draw_tab(ctx, x + half + 8.0, y, half, 22.0, "Wild dinos", dinos, HitId::SpawnTabDinos);
        let mut cy = y + 28.0;

        // A ruled line to write on.
        let focused = self.text_focus == TextFocus::SpawnSearch;
        let (text, ink) = match (self.spawn_search.is_empty(), focused) {
            (_, true) => (format!("{}_", self.spawn_search), INK),
            (true, false) => ("Find...".to_string(), INK_FAINT),
            (false, false) => (self.spawn_search.clone(), INK),
        };
        line(ctx, x + 4.0, cy + 10.0, &text, 0.89, ink, TextAlign::Left);
        ctx.fill_rect(x, cy + 20.0, w, 1.0, if focused { RED_INK } else { INK_FAINT });
        self.hit_boxes.push(HitBox { x, y: cy, w, h: 22.0, id: HitId::SpawnSearchBox });
        cy += 26.0;

        let now = Instant::now();
        let status = if dinos {
            match self.heat.status(now) {
                HeatStatus::Counting => "Counting wild dinos...".to_string(),
                HeatStatus::NoCounts => "This server sends no dino counts".to_string(),
                HeatStatus::Live { age_s } => format!("{} alive, counted {age_s}s ago", self.heat.species().iter().map(|s| s.count).sum::<u32>()),
            }
        } else if atlas.loaded_from_server {
            format!("{} kinds on this map", atlas.resources.len())
        } else {
            "Asking the server where they are...".to_string()
        };
        line(ctx, x, cy + 6.0, &fitted(ctx, &status, w, 0.78), 0.78, INK_SOFT, TextAlign::Left);
        cy += 16.0;

        // From the bottom up: the two switches, then what grey and faded mean or the chosen dino.
        let mut bottom = y + h - 20.0;
        let on_minimap = if dinos { cfg.minimap_layers.spawns } else { cfg.minimap_layers.resources };
        let marked = if dinos { self.heat.selection.is_some() } else { !self.active_resources.is_empty() };
        let clear_w = if marked { 54.0 } else { 0.0 };
        self.draw_check_row(ctx, x, bottom, w - clear_w - if marked { 10.0 } else { 0.0 }, 19.0, "On the minimap too", on_minimap, HitId::SpawnPinMinimap);
        if marked {
            self.draw_btn(ctx, x + w - clear_w, bottom, clear_w, 19.0, "Clear", false, HitId::SpawnClear);
        }
        let card = self
            .heat
            .selection
            .as_deref()
            .filter(|_| dinos)
            .and_then(|sel| atlas.dinos.iter().find(|d| d.name == sel && !d.diet.is_empty()));
        if let Some(d) = card {
            bottom -= 88.0;
            draw_dino_card(ctx, [x, bottom, w, 82.0], d);
        } else if !dinos && h > 260.0 {
            bottom -= 24.0;
            marks::draw(ctx, "metal", x + 8.0, bottom + 9.0, 7.0, Look::Below);
            line(ctx, x + 20.0, bottom + 9.0, "Under ground", 0.78, INK_SOFT, TextAlign::Left);
            marks::draw(ctx, "explorer_note", x + w * 0.52 + 8.0, bottom + 9.0, 7.0, Look::Had);
            line(ctx, x + w * 0.52 + 20.0, bottom + 9.0, "Note you have", 0.78, INK_SOFT, TextAlign::Left);
        }

        let row_h = if dinos { 28.0 } else { 23.0 };
        let max_rows = ((bottom - 6.0 - cy).max(0.0) / row_h) as usize;
        let list_top = cy;
        let row_w = w - SCROLLBAR;
        let shown = if dinos {
            let search = self.spawn_search.trim().to_ascii_lowercase();
            let species = if self.heat.status(now) == HeatStatus::NoCounts { &[][..] } else { self.heat.species() };
            let total: u32 = species.iter().map(|s| s.count).sum();
            let all = (!species.is_empty() && search.is_empty()).then(|| (ALL.to_string(), total, String::new()));
            let rows: Vec<(String, u32, String)> = all
                .into_iter()
                .chain(species.iter().filter(|s| s.name.to_ascii_lowercase().contains(&search)).map(|s| (s.name.clone(), s.count, s.path.clone())))
                .collect();
            self.spawn_scroll = self.spawn_scroll.min(rows.len().saturating_sub(max_rows));
            self.heat_rows = rows.iter().map(|r| r.0.clone()).collect();
            for (idx, (name, count, path)) in rows.iter().enumerate().skip(self.spawn_scroll).take(max_rows) {
                let chosen = self.heat.selection.as_deref() == Some(name.as_str());
                self.draw_species_row(ctx, [x, cy, row_w, row_h - 2.0], name, path, *count, chosen, HitId::SpawnItem(idx));
                cy += row_h;
            }
            rows.len()
        } else {
            let matches = atlas.search_resources(&self.spawn_search);
            self.spawn_scroll = self.spawn_scroll.min(matches.len().saturating_sub(max_rows));
            for &idx in matches.iter().skip(self.spawn_scroll).take(max_rows) {
                let r = &atlas.resources[idx];
                let on = self.active_resources.contains(&r.id);
                let rect = [x, cy, row_w, row_h - 2.0];
                self.draw_list_row(ctx, rect, on, HitId::SpawnItem(idx));
                let mid = cy + rect[3] * 0.5;
                marks::draw(ctx, &r.id, x + 12.0, mid, 8.0, if on { Look::Open } else { Look::Off });
                let count = if r.total_nodes > 0 { r.total_nodes.to_string() } else { String::new() };
                let count_w = ctx.measure_text(&count, FontKind::Small, 0.80).0 + 8.0;
                let name = fitted(ctx, &r.name, row_w - 28.0 - count_w - 4.0, 0.88);
                line(ctx, x + 28.0, mid, &name, 0.88, if on { INK } else { INK_SOFT }, TextAlign::Left);
                line(ctx, x + row_w - 5.0, mid, &count, 0.80, INK_SOFT, TextAlign::Right);
                cy += row_h;
            }
            matches.len()
        };

        // The list scrolls with the mouse wheel; the bar says where in it you are.
        if shown > max_rows && max_rows > 0 {
            let track = max_rows as f32 * row_h - 3.0;
            let thumb = (track * max_rows as f32 / shown as f32).max(12.0);
            let at = self.spawn_scroll as f32 / (shown - max_rows) as f32;
            ctx.fill_rect(x + w - 2.0, list_top, 1.0, track, INK_FAINT);
            ctx.fill_rect(x + w - 3.0, list_top + (track - thumb) * at, 3.0, thumb, INK_SOFT);
        }
    }

    /// One species: ARK's own silhouette of it, which is dark art made for paper, and how many live.
    #[allow(clippy::too_many_arguments)]
    fn draw_species_row(&mut self, ctx: &mut DrawList, rect: Rect, name: &str, path: &str, count: u32, chosen: bool, id: HitId) {
        let [x, y, w, h] = rect;
        self.draw_list_row(ctx, rect, chosen, id);
        let (side, mid) = (h - 2.0, y + h * 0.5);
        if name != ALL {
            let tex = species_icon::texture(path);
            if !matches!(tex, TextureRef::ItemIcon { native_res: 0, .. }) {
                ctx.draw_textured_rect(x + 2.0, y + 1.0, side, side, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), tex);
            }
        }
        let text_x = if name == ALL { x + 6.0 } else { x + side + 8.0 };
        let count = count.to_string();
        let count_w = ctx.measure_text(&count, FontKind::Small, 0.84).0 + 10.0;
        let label = fitted(ctx, heat::label(name), x + w - count_w - text_x, 0.88);
        line(ctx, text_x, mid, &label, 0.88, INK, TextAlign::Left);
        line(ctx, x + w - 5.0, mid, &count, 0.84, INK_SOFT, TextAlign::Right);
    }

    /// The right column: settings, or the pen, or the chosen waypoint, or how to use the map.
    fn draw_notes(&mut self, ctx: &mut DrawList, column: Rect, map: Rect, cfg: &MapSettings, selected: Option<&Waypoint>, admin: bool) {
        let [x, y, w, h] = column;
        let foot = y + h - FOOT;
        let room = h - FOOT - 10.0;
        if self.settings_open && settings_drawer::settings_content_min_height(self.settings_tab) <= room {
            self.draw_settings_drawer(ctx, x - 8.0, y - 8.0, w + 16.0, room + 8.0, cfg);
        } else {
            let r = (w * 0.24).min(52.0);
            paper_map::compass(ctx, x + w * 0.5, y + 16.0 + r, r);
            let cy = y + 36.0 + r * 2.0;
            if self.draw_mode {
                self.draw_pen_tools(ctx, x, cy, w);
            } else if let Some(wp) = selected {
                self.draw_waypoint_note(ctx, x, cy, w, wp);
            } else {
                self.draw_hints(ctx, x, cy, w, admin);
            }
            self.draw_heat_key(ctx, x, foot - 58.0, w);
        }
        self.draw_foot_words(ctx, [x, foot, w, FOOT], false);
        if self.settings_open && self.last_fps_slider_rect[2] <= 0.0 {
            self.draw_settings_slip(ctx, map, cfg);
        }
    }

    /// The words that open the rest, and fold the map away.
    fn draw_foot_words(&mut self, ctx: &mut DrawList, [x, y, w, h]: Rect, with_key: bool) {
        if !self.interactive {
            line(ctx, x + w, y + h * 0.5, "Tab: cursor    M: fold", 0.82, INK_SOFT, TextAlign::Right);
            return;
        }
        let mut words = vec![("Draw", self.draw_mode, HitId::TopDraw), ("Settings", self.settings_open, HitId::TopSettings), ("Fold", false, HitId::TopClose)];
        if with_key {
            words.insert(0, ("Key", self.spawns_open, HitId::TopSpawns));
            words.insert(3, ("Respawn", self.suicide_modal.open, HitId::TopSuicide));
        }
        let gap = 5.0;
        let letters: usize = words.iter().map(|(l, ..)| l.len() + 3).sum();
        let room = w - gap * (words.len() - 1) as f32;
        let mut wx = x;
        for (label, on, id) in words {
            let ww = room * (label.len() + 3) as f32 / letters as f32;
            self.draw_btn(ctx, wx, y, ww, h, label, on, id);
            wx += ww + gap;
        }
    }

    fn draw_hints(&self, ctx: &mut DrawList, x: f32, y: f32, w: f32, admin: bool) {
        if !self.interactive {
            return;
        }
        let bed = if admin { "travel there" } else { "wake up there" };
        let map = if admin { "travel or mark" } else { "set a waypoint" };
        let hints =
            [("Drag", "move the map"), ("Wheel", "nearer, farther"), ("Right-click", map), ("Shift-click", "ping"), ("Click a bed", bed), ("Right-click a pin", "what it can do"), ("Tab", "walk with it open")];
        for (i, (key, what)) in hints.into_iter().enumerate() {
            let cy = y + 8.0 + i as f32 * 22.0;
            line(ctx, x, cy, key, 0.80, INK, TextAlign::Left);
            line(ctx, x + w, cy, what, 0.80, INK_SOFT, TextAlign::Right);
        }
    }

    fn draw_pen_tools(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32) {
        heading(ctx, x, y + 8.0, "DRAW ON THE MAP");
        let mut cy = y + 24.0;
        let third = (w - 8.0) / 3.0;
        for (i, (label, tool, id)) in
            [("Pen", DrawTool::Pen, HitId::DrawToolPen), ("Line", DrawTool::Line, HitId::DrawToolLine), ("Eraser", DrawTool::Eraser, HitId::DrawToolEraser)].into_iter().enumerate()
        {
            self.draw_btn(ctx, x + i as f32 * (third + 4.0), cy, third, 22.0, label, self.draw_tool == tool, id);
        }
        cy += 32.0;
        let step = w / COLOR_SWATCHES.len() as f32;
        for (i, hex) in COLOR_SWATCHES.iter().enumerate() {
            let (sx, chosen) = (x + i as f32 * step, i == self.draw_color_idx && self.draw_tool != DrawTool::Eraser);
            ink_pot(ctx, sx + step * 0.5, cy + 11.0, 9.0, Color::from_hex(hex, 1.0), chosen);
            self.hit_boxes.push(HitBox { x: sx, y: cy, w: step, h: 22.0, id: HitId::DrawColor(i) });
        }
        cy += 30.0;
        self.draw_stepper_row(ctx, x, &mut cy, w, "Width", &format!("{:.1}", self.draw_width), HitId::DrawWidthMinus, HitId::DrawWidthPlus);
        self.draw_cycle_row(ctx, x, &mut cy, w, "Seen by", self.draw_scope.label(), HitId::DrawScope);
        cy += 4.0;
        self.draw_btn(ctx, x, cy, third, 20.0, "Undo", false, HitId::DrawUndo);
        self.draw_btn(ctx, x + third + 4.0, cy, third, 20.0, "Redo", !self.redo_strokes.is_empty(), HitId::DrawRedo);
        self.draw_btn(ctx, x + (third + 4.0) * 2.0, cy, third, 20.0, "Clear", false, HitId::DrawClear);
        cy += 32.0;
        for hint in ["Right-drag moves the map", "Right-click rubs a line out", "Ctrl+Z and Ctrl+Y undo and redo"] {
            line(ctx, x, cy, hint, 0.78, INK_SOFT, TextAlign::Left);
            cy += 17.0;
        }
    }

    fn draw_waypoint_note(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, wp: &Waypoint) {
        heading(ctx, x, y + 8.0, if wp.is_death { "WHERE YOU DIED" } else { "WAYPOINT" });
        let mut cy = y + 22.0;
        let focused = self.text_focus == TextFocus::WaypointName && !wp.is_death;
        let name = if focused { format!("{}_", wp.name) } else { wp.name.clone() };
        line(ctx, x + 2.0, cy + 10.0, &fitted(ctx, &name, w - 4.0, 0.91), 0.91, INK, TextAlign::Left);
        if !wp.is_death {
            ctx.fill_rect(x, cy + 20.0, w, 1.0, if focused { RED_INK } else { INK_FAINT });
            self.hit_boxes.push(HitBox { x, y: cy, w, h: 22.0, id: HitId::WpNameBox });
        }
        cy += 28.0;
        if !wp.is_death {
            self.draw_cycle_row(ctx, x, &mut cy, w, "Mark", wp.icon.wire(), HitId::WpIconCycle);
            line(ctx, x, cy + 9.0, "Ink", 0.87, INK, TextAlign::Left);
            ink_pot(ctx, x + w - 41.0, cy + 9.0, 8.0, Color::from_hex(&wp.color_hex, 1.0), false);
            self.hit_boxes.push(HitBox { x, y: cy, w, h: 19.0, id: HitId::WpColorCycle });
            cy += 21.0;
            self.draw_cycle_row(ctx, x, &mut cy, w, "Seen by", wp.scope.label(), HitId::WpScopeCycle);
        }
        for (label, flag, id) in [
            ("On the map", WaypointDisplay::MAP_ICON, HitId::WpToggleMap),
            ("In the world", WaypointDisplay::WORLD_MARKER, HitId::WpToggleWorld),
            ("Beam of light", WaypointDisplay::LIGHT_BEAM, HitId::WpToggleBeam),
            ("Arrow to it", WaypointDisplay::GUIDING_ARROW, HitId::WpToggleArrow),
        ] {
            self.draw_toggle_row(ctx, x, &mut cy, w, label, wp.display.contains(flag), id);
        }
        cy += 5.0;
        self.draw_btn(ctx, x, cy, w, 21.0, if wp.is_death { "Dismiss" } else { "Rub it out" }, false, HitId::WpDelete);
    }

    /// What the colours mean, or why there are none.
    fn draw_heat_key(&self, ctx: &mut DrawList, x: f32, y: f32, w: f32) {
        let now = Instant::now();
        let Some(_) = self.heat.selection.as_deref() else { return };
        match self.heat.shown(now) {
            Some((name, total, _)) => heat::draw_key(ctx, x, y, w, &fitted(ctx, name, w, 0.87), total),
            None => {
                let text = if self.heat.status(now) == HeatStatus::NoCounts { "This server sends no dino counts" } else { "Counting wild dinos..." };
                line(ctx, x, y + 24.0, text, 0.80, INK_SOFT, TextAlign::Left);
            }
        }
    }

    fn draw_count_under_cursor(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, vp: FullMapViewport) {
        let [cx, cy] = self.cursor;
        let Some(selected) = self.heat.selection.as_deref().filter(|_| self.interactive && self.point_in_map_canvas(cx, cy)) else { return };
        let Some((_, _, field)) = self.heat.shown(Instant::now()) else { return };
        let Some((u, v)) = fullmap_screen_to_uv(cx, cy, vp) else { return };
        let (wx, wy) = snap.gps.uv_to_world(u, v);
        let near = field.count_within(wx, wy);
        if near > 0 {
            let what = if selected == ALL { "wild dinos" } else { selected };
            let text = format!("{near} {what} within {}", heat::WITHIN_LABEL);
            paper_map::letter_on_map(ctx, cx, cy + 24.0, &text, TextStyle::UiSemiBold, 0.91, INK, TextAlign::Center);
        }
    }

    /// A narrow screen: words under the map, and what they open on slips over it.
    #[allow(clippy::too_many_arguments)]
    fn draw_slips(&mut self, ctx: &mut DrawList, map: Rect, snap: &WorldHudSnapshot, atlas: &MapAtlas, cfg: &MapSettings, selected: Option<&Waypoint>, vp: FullMapViewport) {
        let [x, y, w, h] = map;
        paper_map::letter_on_map(ctx, x + w - 8.0, y + 12.0, &self.position_line(snap, vp), TextStyle::UiSemiBold, 0.82, INK, TextAlign::Right);
        self.draw_foot_words(ctx, [x, y + h + 12.0, w, FOOT], true);
        let slip_w = 220.0f32.min(w * 0.5);
        if self.spawns_open {
            let slip = self.lay_slip(ctx, [x + 4.0, y + 4.0, slip_w, h - 8.0]);
            self.draw_key_list(ctx, slip, atlas, cfg);
        }
        if self.settings_open {
            self.draw_settings_slip(ctx, map, cfg);
        } else if self.draw_mode {
            let [sx, sy, sw, _] = self.lay_slip(ctx, [x + w - slip_w - 4.0, y + 24.0, slip_w, 250.0f32.min(h - 28.0)]);
            self.draw_pen_tools(ctx, sx, sy, sw);
        } else if let Some(wp) = selected {
            let [sx, sy, sw, _] = self.lay_slip(ctx, [x + w - slip_w - 4.0, y + 24.0, slip_w, 256.0f32.min(h - 28.0)]);
            self.draw_waypoint_note(ctx, sx, sy, sw, wp);
        } else {
            self.draw_heat_key(ctx, x + 40.0, y + h - 76.0, slip_w);
        }
    }

    /// A slip over the map that takes the clicks on it; gives back its inside.
    fn lay_slip(&mut self, ctx: &mut DrawList, rect: Rect) -> Rect {
        paper_map::slip(ctx, rect, 1.0);
        self.slips.push(rect);
        let [x, y, w, h] = rect;
        [x + 10.0, y + 10.0, w - 20.0, h - 20.0]
    }

    fn draw_settings_slip(&mut self, ctx: &mut DrawList, [x, y, w, h]: Rect, cfg: &MapSettings) {
        let need = settings_drawer::settings_content_min_height(self.settings_tab);
        let Some(r) = layout_settings_drawer(ctx.clip_x, ctx.clip_y, x, w, y, h, need) else { return };
        self.lay_slip(ctx, [r.x, r.y, r.w, r.h]);
        self.draw_settings_drawer(ctx, r.x, r.y, r.w, r.h, cfg);
        // It may lie over the word that opened it.
        self.draw_btn(ctx, (r.x - 44.0).max(2.0), r.y + 6.0, 42.0, 20.0, "Done", false, HitId::TopSettings);
    }

    pub(super) fn hovering(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.is_cursor_active() && point_in_rect(self.cursor[0], self.cursor[1], x, y, w, h)
    }

    /// A heading that can be turned to: the chosen one is underlined in red.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_tab(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        let ink = if active || self.hovering(x, y, w, h) { INK } else { INK_SOFT };
        line(ctx, x + w * 0.5, y + h * 0.5 - 1.0, label, if w < 80.0 { 0.78 } else { 0.82 }, ink, TextAlign::Center);
        let (rule, thick) = if active { (RED_INK, 2.0) } else { (INK_FAINT, 1.0) };
        ctx.fill_rect(x, y + h - thick, w, thick, rule);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    /// A labelled option the whole row toggles.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_check_row(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, on: bool, id: HitId) {
        let side = (h - 5.0).clamp(9.0, 13.0);
        if self.hovering(x, y, w, h) {
            paper_map::row(ctx, [x - 2.0, y, w + 4.0, h], false);
        }
        let shown = fitted(ctx, label, (w - side - 8.0).max(0.0), 0.87);
        line(ctx, x, y + h * 0.5, &shown, 0.87, if on { INK } else { INK_SOFT }, TextAlign::Left);
        paper_map::tick(ctx, x + w - side - 2.0, y + (h - side) * 0.5, side, on);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_btn(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        paper_map::word(ctx, [x, y, w, h], &fitted(ctx, label, w - 4.0, 0.84), Word::of(active, self.hovering(x, y, w, h)), 0.84);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    /// The wash of a line in a list, and its click.
    fn draw_list_row(&mut self, ctx: &mut DrawList, rect: Rect, chosen: bool, id: HitId) {
        let [x, y, w, h] = rect;
        if chosen || self.hovering(x, y, w, h) {
            paper_map::row(ctx, rect, chosen);
        }
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_toggle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, on: bool, id: HitId) {
        self.draw_check_row(ctx, x, *cy, w, 19.0, label, on, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_cycle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, val: &str, id: HitId) {
        line(ctx, x, *cy + 9.0, label, 0.87, INK, TextAlign::Left);
        self.draw_btn(ctx, x + w - 82.0, *cy, 82.0, 18.0, val, false, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_stepper_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, val: &str, minus_id: HitId, plus_id: HitId) {
        line(ctx, x, *cy + 9.0, label, 0.87, INK, TextAlign::Left);
        self.draw_btn(ctx, x + w - 82.0, *cy, 20.0, 18.0, "-", false, minus_id);
        line(ctx, x + w - 41.0, *cy + 9.0, val, 0.84, INK, TextAlign::Center);
        self.draw_btn(ctx, x + w - 20.0, *cy, 20.0, 18.0, "+", false, plus_id);
        *cy += 21.0;
    }
}

/// A blot of one ink; the chosen one is ringed.
fn ink_pot(ctx: &mut DrawList, x: f32, y: f32, r: f32, color: Color, chosen: bool) {
    ctx.fill_circle(x, y, r, 24, INK);
    ctx.fill_circle(x, y, r - 1.2, 24, color);
    if chosen {
        ctx.stroke_circle(x, y, r + 3.0, 1.8, 28, RED_INK);
    }
}

/// What ARK knows of the chosen species, as a note.
fn draw_dino_card(ctx: &mut DrawList, [x, y, w, _]: Rect, d: &crate::map::atlas::DinoSpawnEntry) {
    paper_map::rule(ctx, x, y, w);
    paper_map::letter(ctx, x, y + 14.0, &truncate_chars(&d.name.to_ascii_uppercase(), 26), TextStyle::HeaderGoBold, 0.87, INK, TextAlign::Left);
    let role = match (d.rideable, d.flyer) {
        (true, true) => "Flyer",
        (true, false) => "Rideable",
        _ => "Unrideable",
    };
    let mut lines = vec![format!("{}, {}, up to level {}", d.diet, role, d.max_level), format!("Head x{:.1}, {}", d.head_mult, d.taming_method)];
    if !d.traps.is_empty() {
        lines.push(format!("Trap: {}", d.traps));
    }
    if !d.egg_temp.is_empty() {
        lines.push(format!("Egg: {}", d.egg_temp));
    }
    for (i, text) in lines.iter().enumerate() {
        line(ctx, x, y + 30.0 + i as f32 * 15.0, &fitted(ctx, text, w, 0.78), 0.78, INK_SOFT, TextAlign::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_fits_every_screen_and_nothing_overlaps() {
        for (w, h) in [(3440.0, 1440.0), (2560.0, 1440.0), (1920.0, 1080.0), (1366.0, 768.0), (1280.0, 720.0), (1024.0, 768.0), (800.0, 600.0), (640.0, 480.0)] {
            let p = layout(w, h, 0.74);
            let inside = |[x, y, rw, rh]: Rect, [ox, oy, ow, oh]: Rect| x >= ox - 1.0 && y >= oy - 1.0 && x + rw <= ox + ow + 1.0 && y + rh <= oy + oh + 1.0;
            assert!(inside(p.sheet, [0.0, 0.0, w, h]), "{w}x{h}: {p:?}");
            let paper = paper_map::inside(p.sheet);
            assert!(inside(p.map, paper), "{w}x{h}: {p:?}");
            if let Some([key, notes]) = p.columns {
                assert!(inside(key, paper) && inside(notes, paper), "{w}x{h}: {p:?}");
                assert!(key[0] + key[2] < p.map[0] && p.map[0] + p.map[2] < notes[0]);
            }
        }
        assert!(layout(1920.0, 1080.0, 0.74).columns.is_some() && layout(1280.0, 720.0, 0.74).columns.is_some());
        assert!(layout(800.0, 600.0, 0.74).columns.is_none());
    }

    #[test]
    fn maps_are_lettered_by_their_names() {
        assert_eq!(map_title("TheIsland"), "The Island");
        assert_eq!(map_title("ScorchedEarth_P"), "Scorched Earth");
        assert_eq!(map_title("Ragnarok"), "Ragnarok");
    }
}
