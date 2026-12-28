//! The minimap and the glance map, and the resource marks every map shares.

use super::*;
use ::ark_ui::paper_map::{self, INK, INK_SOFT, RED_INK, marks};
use crate::map::atlas::ResourceHotspot;

const GLANCE_MARGIN: f32 = 14.0;

/// The small sheet held up while M is down.
pub(super) fn glance_sheet(clip: [f32; 2]) -> [f32; 4] {
    let side = (clip[1] * 0.52).min(clip[0] * 0.48).clamp(300.0, 580.0);
    let [x, y] = clip.map(|c| ((c - side) * 0.5).floor() - GLANCE_MARGIN);
    [x, y, side + 2.0 * GLANCE_MARGIN, side + 2.0 * GLANCE_MARGIN]
}

impl MapUiState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_minimap(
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
        if circular {
            paper_map::disc(ctx, cx, cy, radius + 6.0, alpha);
        } else {
            paper_map::slip(ctx, [x - 8.0, y - 8.0, size + 16.0, size + 16.0], alpha);
        }

        let [pu, pv] = snap.gps.world_to_uv(snap.player_pos[0], snap.player_pos[1]);
        let uv_half = (0.5 / cfg.minimap.zoom.clamp(1.0, 12.0)).min(0.5);
        let rot_rad = if cfg.minimap.heading_up {
            (snap.player_yaw_deg + 90.0).to_radians()
        } else {
            0.0
        };

        let picture = [x, y, size, size];
        let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.minimap.imagery, snap.native_map_tex_res);
        if let Some(tex) = extras.force_map_tile_tex {
            wash_with_strength(ctx, picture, [pu, pv], [uv_half; 2], rot_rad, circular, alpha, tex);
        } else if tile.tex_res >= 0x10000 {
            let (tu, tv, thw, thh) = remap_tile_uv(pu, pv, uv_half, tile.meta);
            let half = if circular { [thw.min(thh); 2] } else { [thw, thh] };
            wash_with_strength(ctx, picture, [tu, tv], half, rot_rad, circular, alpha, TextureRef::MapTile { native_res: tile.tex_res });
        }

        let layers = cfg.minimap_layers;

        if layers.show_grid {
            draw_minimap_gps_grid(ctx, rect, snap, pu, pv, uv_half, cfg.minimap.heading_up, snap.player_yaw_deg, alpha);
        }

        if layers.spawns {
            self.draw_heat_minimap(ctx, snap, rect, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up);
        }
        if layers.resources {
            self.draw_resources_minimap(ctx, snap, atlas, extras.known_notes, rect, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up);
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
                    draw_landmark_pin(ctx, sx, sy, 15.0, lm);
                }
            }
        }

        // Beds on minimap (real ARK `IconBedSelected` / `IconBedUnavailable`)
        if layers.beds {
            for b in extras.beds {
                let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
                if let Some([sx, sy]) = project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 9.0) {
                    draw_bed_pin(ctx, [sx, sy], 6.5, b.is_ready(), is_below(atlas, b.world));
                }
            }
        }

        // Tribe tames (ARK species icon + gender, merged when overlapping)
        if layers.tames {
            let project = |w: [f32; 3]| {
                let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
                project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 9.0)
            };
            tame_pins::draw_tame_pins(ctx, tames, project, |w| is_below(atlas, w), tame_pins::MINIMAP_PINS);
        }

        // Live players on minimap (per-player tribe/ally/friend filtering, rim edge pins, & names)
        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else {
                    continue;
                };
                let col = if is_below(atlas, p.world) { marks::buried(col) } else { col };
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
                        ctx.draw_chevron(sx, sy, bearing_rad, 5.2, col, INK);
                        if cfg.minimap.show_player_names && !pname.is_empty() {
                            let (lx, ly) = edge_label_pos(sx, sy, rect, 14.0);
                            let tag = short_tag(pname, 6);
                            paper_map::letter_on_map(ctx, lx, ly, &tag, TextStyle::UiSemiBold, 0.60 + 0.06, paper_map::dye(col), TextAlign::Center);
                        }
                    } else {
                        ctx.draw_chevron(
                            sx,
                            sy,
                            coords::yaw_to_screen_angle_rad(p.yaw_deg, rot_rad),
                            5.4,
                            col,
                            INK,
                        );
                        if cfg.minimap.show_player_names && !pname.is_empty() {
                            let tag = short_tag(pname, 10);
                            let ly = (sy - 10.0).clamp(y + 10.0, y + size - 10.0);
                            paper_map::letter_on_map(ctx, sx, ly, &tag, TextStyle::UiSemiBold, 0.62 + 0.06, paper_map::dye(col), TextAlign::Center);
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
                let below = is_below(atlas, wp.world);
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
                            ctx.fill_circle(sx, sy, 6.2, 16, RED_INK.with_alpha(0.28));
                            ctx.stroke_circle(sx, sy, 6.2, 1.0, 16, RED_INK.with_alpha(0.80));
                            ctx.draw_chevron(sx, sy, bearing_rad, 4.8, RED_INK, INK);
                            let (ix, iy) = edge_label_pos(sx, sy, rect, 11.0);
                            draw_waypoint_pin(ctx, ix, iy, wp, 5.5, below);
                        } else {
                            draw_waypoint_pin(ctx, sx, sy, wp, 7.0, below);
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
                    draw_waypoint_pin(ctx, sx, sy, wp, 7.0, below);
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
                            ctx.draw_chevron(sx, sy, bearing_rad, 4.8, col, INK.with_alpha(fade));
                        } else {
                            draw_map_ping_pin(ctx, sx, sy, 0.65, fade, p, false, is_below(atlas, p.ping.pos));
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
                    draw_map_ping_pin(ctx, sx, sy, 0.65, fade, p, false, is_below(atlas, p.ping.pos));
                }
            }
        }

        // Local player heading & look line
        let arrow_rad = coords::yaw_to_screen_angle_rad(snap.player_yaw_deg, rot_rad);
        let cam_rad = coords::yaw_to_screen_angle_rad(snap.camera_yaw_deg, rot_rad);
        ctx.draw_line(cx, cy, cx + cam_rad.cos() * 14.0, cy + cam_rad.sin() * 14.0, 1.5, INK.with_alpha(0.55));
        draw_you(ctx, cx, cy, arrow_rad, 7.0);

        let base_rot = if cfg.minimap.heading_up {
            -(snap.player_yaw_deg + 90.0).to_radians()
        } else {
            0.0
        };
        if circular {
            ctx.stroke_circle(cx, cy, radius, 1.6, 64, INK.with_alpha(0.85));
            ctx.stroke_circle(cx, cy, radius + 3.5, 1.0, 64, INK.with_alpha(0.45));
        } else {
            ctx.stroke_rect(x - 1.0, y - 1.0, size + 2.0, size + 2.0, 1.4, INK.with_alpha(0.80));
        }
        for (label, ang) in [("N", -std::f32::consts::FRAC_PI_2), ("E", 0.0), ("S", std::f32::consts::FRAC_PI_2), ("W", std::f32::consts::PI)] {
            let (s, c) = (ang + base_rot).sin_cos();
            let out = radius - 11.0;
            let ink = if label == "N" { RED_INK } else { INK_SOFT };
            paper_map::letter_on_map(ctx, cx + c * out, cy + s * out, label, TextStyle::UiSemiBold, 0.70, ink, TextAlign::Center);
        }

        // Runtime-only unlocked minimap edit chrome (0 extra widgets while locked!)
        if self.minimap_unlocked {
            draw_dashed_rect(ctx, x - 10.0, y - 10.0, size + 20.0, size + 20.0, 8.0, 5.0, 1.6, RED_INK);

            // Two compact ARK-styled corner pills on the edit frame (`SQUARE`/`CIRCLE` + `LOCK`)
            let shape_lbl = if circular { "Circle" } else { "Square" };
            self.draw_btn(ctx, x + 4.0, y + 4.0, 52.0, 18.0, shape_lbl, circular, HitId::MiniEditShape);
            self.draw_btn(ctx, x + size - 46.0, y + 4.0, 42.0, 18.0, "Lock", false, HitId::MiniEditLock);

            // Subtle size readout at bottom-left
            paper_map::letter_on_map(ctx, x + 6.0, y + size - 11.0, &format!("{size:.0}px"), TextStyle::StatValue, 0.68, INK, TextAlign::Left);

            // Bottom-right corner resize grip handle (`18x18 px`)
            let grip = 18.0;
            let gx = x + size - grip;
            let gy = y + size - grip;
            self.last_minimap_resize_hit = [gx, gy, grip, grip];
            let grip_hover = self.resizing_minimap || point_in_rect(self.cursor[0], self.cursor[1], gx, gy, grip, grip);
            let grip_fg = if grip_hover { RED_INK } else { INK };
            ctx.fill_rect(gx, gy, grip, grip, paper_map::PAPER.with_alpha(0.75));
            ctx.stroke_rect(gx, gy, grip, grip, 1.0, grip_fg);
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
    pub(super) fn draw_glance_map(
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
        let sheet = glance_sheet([ctx.clip_x, ctx.clip_y]);
        let [map_x, map_y, side] = [sheet[0] + GLANCE_MARGIN, sheet[1] + GLANCE_MARGIN, sheet[2] - 2.0 * GLANCE_MARGIN];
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

        // Thinner paper than the open map: the player is still walking.
        let alpha = (cfg.fullmap.opacity * 0.88).clamp(0.40, 0.88);
        paper_map::slip(ctx, sheet, alpha);
        let picture = [map_x, map_y, side, side];
        if let Some(tex) = extras.force_map_tile_tex {
            wash_with_strength(ctx, picture, [0.5; 2], [0.5; 2], 0.0, false, alpha, tex);
        } else {
            let tile = tiles::resolve_texture_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res);
            if tile.tex_res >= 0x10000 {
                let (tu, tv, thw, thh) = remap_tile_uv(0.5, 0.5, 0.5, tile.meta);
                wash_with_strength(ctx, picture, [tu, tv], [thw, thh], 0.0, false, alpha, TextureRef::MapTile { native_res: tile.tex_res });
            }
        }
        paper_map::neatline(ctx, picture);

        let layers = cfg.fullmap_layers;
        if layers.show_grid {
            draw_fullmap_gps_ticks(ctx, vp, snap, cfg.fullmap.imagery == MapImageryMode::Terrain);
        }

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
                    draw_landmark_pin(ctx, sx, sy, 15.0, lm);
                }
            }
        }
        if layers.beds {
            for b in extras.beds {
                let [u, v] = snap.gps.world_to_uv(b.world[0], b.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 6.0, map_y + 6.0, side - 12.0, side - 12.0) {
                    draw_bed_pin(ctx, [sx, sy], 7.0, b.is_ready(), is_below(atlas, b.world));
                }
            }
        }
        if layers.tames {
            let project = |w: [f32; 3]| {
                let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
                Some(uv_to_fullmap_screen(u, v, vp)).filter(|&[sx, sy]| point_in_rect(sx, sy, map_x + 8.0, map_y + 8.0, side - 16.0, side - 16.0))
            };
            tame_pins::draw_tame_pins(ctx, tames, project, |w| is_below(atlas, w), tame_pins::GLANCE_PINS);
        }
        if show_players_on_map(extras.server_policy, cfg.player_overlay_mode) && (layers.players || layers.tribe) {
            for p in extras.live_players {
                let Some(col) = live_player_color_and_visible(p, snap, extras.server_policy, layers, is_friend) else {
                    continue;
                };
                let col = if is_below(atlas, p.world) { marks::buried(col) } else { col };
                let [u, v] = snap.gps.world_to_uv(p.world[0], p.world[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    ctx.draw_chevron(sx, sy, p.yaw_deg.to_radians(), 5.5, col, INK);
                    paper_map::letter_on_map(ctx, sx, sy - 12.0, &p.name, TextStyle::UiSemiBold, 0.70, paper_map::dye(col), TextAlign::Center);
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
                let below = is_below(atlas, wp.world);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    draw_waypoint_pin(ctx, sx, sy, wp, 8.0, below);
                }
            }
        }
        if layers.pings {
            for p in pings {
                let [u, v] = snap.gps.world_to_uv(p.ping.pos[0], p.ping.pos[1]);
                let [sx, sy] = uv_to_fullmap_screen(u, v, vp);
                if point_in_rect(sx, sy, map_x + 4.0, map_y + 4.0, side - 8.0, side - 8.0) {
                    let fade = ((p.ping.duration_s - p.age_s) / 2.0).clamp(0.15, 1.0);
                    draw_map_ping_pin(ctx, sx, sy, 0.78, fade, p, false, is_below(atlas, p.ping.pos));
                }
            }
        }

        // Local player chevron
        let [psx, psy] = uv_to_fullmap_screen(pu, pv, vp);
        if point_in_rect(psx, psy, map_x, map_y, side, side) {
            draw_you(ctx, psx, psy, snap.player_yaw_deg.to_radians(), 8.0);
        }

        let title = format!("{}   {:.1}, {:.1}", page::map_title(&snap.map_name).to_ascii_uppercase(), snap.lat, snap.lon);
        paper_map::letter_on_map(ctx, map_x + side * 0.5, map_y + 14.0, &title, TextStyle::HeaderGoBold, 0.78, INK, TextAlign::Center);
        paper_map::letter_on_map(ctx, map_x + side - 10.0, map_y + side - 28.0, "Release M to close", TextStyle::UiSemiBold, 0.66, INK_SOFT, TextAlign::Right);
    }

    pub(super) fn draw_heat_fullmap(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, vp: FullMapViewport) {
        let Some((_, _, field)) = self.heat.shown(Instant::now()) else { return };
        heat::draw(ctx, field, [vp.x, vp.y, vp.w, vp.h], (vp.w / 150.0).max(4.0), |sx, sy| {
            fullmap_screen_to_uv(sx, sy, vp).map(|(u, v)| snap.gps.uv_to_world(u, v))
        });
    }

    pub(super) fn draw_resources_fullmap(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, atlas: &MapAtlas, known: &HashSet<i32>, vp: FullMapViewport) {
        // Marks grow a little as the map comes nearer, and their squares move with it.
        let cell = 14.0 + (vp.zoom - 1.0).min(4.0) * 1.5;
        let origin = uv_to_fullmap_screen(0.0, 0.0, vp);
        let on_map = |[x, y]: [f32; 2]| point_in_rect(x, y, vp.x + 7.0, vp.y + 7.0, vp.w - 14.0, vp.h - 14.0);
        self.draw_resources(ctx, snap, atlas, known, cell, origin, |u, v| uv_to_fullmap_screen(u, v, vp), on_map);
    }

    /// Every chosen resource as its own mark, with none on top of another.
    #[allow(clippy::too_many_arguments)]
    fn draw_resources(
        &self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        known: &HashSet<i32>,
        cell: f32,
        origin: [f32; 2],
        project: impl Fn(f32, f32) -> [f32; 2],
        on_map: impl Fn([f32; 2]) -> bool,
    ) {
        let mut spots = Vec::new();
        for (kind, res) in atlas.resources.iter().enumerate().filter(|(_, r)| self.active_resources.contains(&r.id)) {
            let mut add = |lat: f32, lon: f32, count: u32, look: marks::Look| {
                let (wx, wy) = snap.gps.lat_lon_to_world(lat, lon);
                let [u, v] = snap.gps.world_to_uv(wx, wy);
                let at = project(u, v);
                if on_map(at) {
                    spots.push(marks::Spot { kind, at, count, look });
                }
            };
            for h in &res.hotspots {
                add(h.lat, h.lon, h.count, look_of(h, known));
            }
            if res.hotspots.is_empty() {
                for &[lat2, lon2, count] in &res.cells {
                    add(lat2 as f32 * 0.5, lon2 as f32 * 0.5, count as u32, marks::Look::Open);
                }
            }
        }
        // A mark that stepped aside may have left the map.
        for s in marks::settle(&spots, cell, origin).into_iter().filter(|s| on_map(s.at)) {
            marks::draw(ctx, &atlas.resources[s.kind].id, s.at[0], s.at[1], marks::radius(s.count, cell), s.look);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_heat_minimap(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, rect: MinimapRect, pu: f32, pv: f32, zoom: f32, heading_up: bool) {
        let Some((_, _, field)) = self.heat.shown(Instant::now()) else { return };
        let uv_half = (0.5 / zoom.max(1.0)).min(0.5);
        let rot = if heading_up { coords::heading_up_rot_rad(snap.player_yaw_deg) } else { 0.0 };
        let (sin, cos) = rot.sin_cos();
        let half = rect.half_size.max(1.0);
        heat::draw(ctx, field, [rect.cx - half, rect.cy - half, half * 2.0, half * 2.0], 4.0, |sx, sy| {
            // `project_to_minimap` backwards: screen offset to map UV.
            let (rx, ry) = ((sx - rect.cx) / half, (sy - rect.cy) / half);
            let inside = if rect.circular { rx * rx + ry * ry <= 0.99 } else { rx.abs() <= 0.99 && ry.abs() <= 0.99 };
            inside.then(|| snap.gps.uv_to_world(pu + (rx * cos - ry * sin) * uv_half, pv + (rx * sin + ry * cos) * uv_half))
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_resources_minimap(
        &self,
        ctx: &mut DrawList,
        snap: &WorldHudSnapshot,
        atlas: &MapAtlas,
        known: &HashSet<i32>,
        rect: MinimapRect,
        pu: f32,
        pv: f32,
        zoom: f32,
        heading_up: bool,
    ) {
        let origin = project_to_minimap_unclamped(0.0, 0.0, pu, pv, zoom, heading_up, snap.player_yaw_deg, rect);
        let room = rect.half_size - 7.0;
        let on_map = |[x, y]: [f32; 2]| {
            let (dx, dy) = (x - rect.cx, y - rect.cy);
            if rect.circular { dx.hypot(dy) <= room } else { dx.abs() <= room && dy.abs() <= room }
        };
        self.draw_resources(ctx, snap, atlas, known, 13.0, origin, |u, v| project_to_minimap_unclamped(u, v, pu, pv, zoom, heading_up, snap.player_yaw_deg, rect), on_map);
    }
}

fn look_of(h: &ResourceHotspot, known: &HashSet<i32>) -> marks::Look {
    if h.note.is_some_and(|n| known.contains(&n)) {
        marks::Look::Had
    } else if h.below {
        marks::Look::Below
    } else {
        marks::Look::Open
    }
}
