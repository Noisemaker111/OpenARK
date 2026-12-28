use super::*;

/// Width the picker keeps free for its scroll bar.
const SCROLLBAR_W: f32 = 7.0;

struct SpeciesRow<'a> {
    name: &'a str,
    path: &'a str,
    count: u32,
    /// `None` for the every-species row.
    share: Option<f32>,
    active: bool,
}

/// A landmark on the map in ARK's own map art, over a dark halo so it reads on any ground.
fn draw_landmark_pin(ctx: &mut DrawList, x: f32, y: f32, side: f32, lm: &crate::map::atlas::LandmarkPin) {
    let tex = if lm.kind == LandmarkKind::Obelisk { ArkUiTex::PoiLocation } else { ArkUiTex::IconExploration };
    ctx.fill_circle(x, y, side * 0.55, 18, Color::hex(0x02141C, 0.62));
    let half = side * 0.5;
    ctx.draw_ui_icon(x - half, y - half, side, side, Color::from_hex(&lm.color_hex, 1.0), tex);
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

        // The bezel art has a shaded middle, so it goes under the picture, never over it.
        if !circular {
            ctx.draw_nine_slice(x - 2.0, y - 2.0, size + 4.0, size + 4.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.88), tex_ref(ArkUiTex::BorderBg));
            ctx.draw_nine_slice(x - 1.0, y - 1.0, size + 2.0, size + 2.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.78), tex_ref(ArkUiTex::BaseBorderNormal));
        }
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

        if layers.spawns {
            self.draw_heat_minimap(ctx, snap, rect, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up);
        }
        if layers.resources {
            self.draw_resources_minimap(ctx, snap, atlas, rect, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up);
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
                    let btex = if b.is_ready() { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
                    ctx.draw_ui_icon(sx - 7.0, sy - 7.0, 14.0, 14.0, Color::rgba(1.0, 1.0, 1.0, 0.96), btex);
                }
            }
        }

        // Tribe tames (ARK species icon + gender, merged when overlapping)
        if layers.tames {
            let project = |w: [f32; 3]| {
                let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
                project_to_minimap_marker(u, v, pu, pv, cfg.minimap.zoom, cfg.minimap.heading_up, snap.player_yaw_deg, rect, 9.0)
            };
            tame_pins::draw_tame_pins(ctx, tames, project, tame_pins::MINIMAP_PINS);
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

        ctx.draw_nine_slice(map_x - 2.0, map_y - 2.0, side + 4.0, side + 4.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.65), tex_ref(ArkUiTex::BaseBorderNormal));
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
                    let btex = if b.is_ready() { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
                    ctx.draw_ui_icon(sx - 8.0, sy - 8.0, 16.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 0.95), btex);
                }
            }
        }
        if layers.tames {
            let project = |w: [f32; 3]| {
                let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
                Some(uv_to_fullmap_screen(u, v, vp)).filter(|&[sx, sy]| point_in_rect(sx, sy, map_x + 8.0, map_y + 8.0, side - 16.0, side - 16.0))
            };
            tame_pins::draw_tame_pins(ctx, tames, project, tame_pins::GLANCE_PINS);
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
            &format!("{}  |  {:.1}, {:.1}", pretty_map.to_ascii_uppercase(), snap.lat, snap.lon),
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
        let left_w = if self.spawns_open { 236.0f32.min(left_avail) } else { 0.0 };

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
                ("Dinos", HitId::TopSpawns, self.spawns_open, 46.0),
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
            format!("{}  |  {la:04.1}, {lo:04.1}  |  {:.1}x", pretty_map.to_ascii_uppercase(), self.zoom)
        } else if title_avail >= 110.0 {
            format!("{la:04.1}, {lo:04.1}  |  {:.1}x", self.zoom)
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

        // ARK's frame around the canvas, under the picture: its shaded middle would dim the map.
        ctx.draw_nine_slice(map_x - 2.0, map_y - 2.0, map_w + 4.0, map_h + 4.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.72), tex_ref(ArkUiTex::BaseBorderNormal));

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
            let tile = tiles::resolve_zoomed_resource(&snap.map_name, cfg.fullmap.imagery, snap.native_map_tex_res, self.zoom);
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
        if layers.spawns {
            self.draw_heat_fullmap(ctx, snap, vp);
        }
        if layers.resources {
            self.draw_resources_fullmap(ctx, snap, atlas, vp);
        }

        // Dynamic toggleable Region & Landmark Labels (horizontal, crisp shadowed ARK typography,
        // drawn beneath interactive beds/players/waypoints so clickable pins stay unobstructed)
        if layers.show_regions {
            let mut placed = regions::layout_fullmap_regions(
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
            let pins: Vec<[f32; 2]> = atlas
                .landmarks
                .iter()
                .filter(|lm| match lm.kind {
                    LandmarkKind::Obelisk => layers.obelisks,
                    LandmarkKind::Cave => layers.caves,
                })
                .map(|lm| {
                    let (wx, wy) = snap.gps.lat_lon_to_world(lm.lat, lm.lon);
                    let [u, v] = snap.gps.world_to_uv(wx, wy);
                    uv_to_fullmap_screen(u, v, vp)
                })
                .collect();
            regions::clear_of_pins(&mut placed, &pins, 10.0);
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
                draw_landmark_pin(ctx, sx, sy, 18.0, lm);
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

        // Tribe tames: ARK species icon + gender, merged when overlapping, hover card with name/level/status
        if layers.tames {
            let project = |w: [f32; 3]| {
                let [u, v] = snap.gps.world_to_uv(w[0], w[1]);
                Some(uv_to_fullmap_screen(u, v, vp)).filter(|&[sx, sy]| point_in_rect(sx, sy, map_x + 10.0, map_y + 10.0, map_w - 20.0, map_h - 20.0))
            };
            let hover = self.interactive.then_some(self.cursor);
            let hovered = tame_pins::draw_tame_pins(ctx, tames, project, tame_pins::TamePinStyle { icon_px: 22.0, cluster_px: 18.0, hover });
            self.hovered_tames = hovered.map(|(at, members)| {
                let entries = members
                    .iter()
                    .map(|&i| TameMenuEntry { id: tames[i].id, name: tames[i].display_name().to_string(), title: tames[i].title() })
                    .collect();
                (at, entries)
            });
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

        if layers.spawns {
            self.draw_heat_key(ctx, snap, vp);
        }

        let hint = if self.draw_mode {
            match self.draw_tool {
                DrawTool::Pen => "Left-drag: draw  |  Right-drag: pan  |  Right-click stroke: erase  |  Ctrl+Z/Y",
                DrawTool::Line => "Left-drag: line  |  Right-drag: pan  |  Right-click stroke: erase  |  Ctrl+Z/Y",
                DrawTool::Eraser => "Left-click/drag: erase  |  Right-drag: pan  |  Ctrl+Z/Y: undo/redo",
            }
        } else if self.is_admin_session || extras.is_admin || snap.is_admin {
            "Click bed: teleport  |  Right-click map: teleport / pin  |  Right-click player or tame: actions"
        } else {
            "Click bed: wake up  |  Right-click player or tame: actions  |  Right-click map: waypoint  |  WASD: walk"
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
        // Settings drawer is clamped inside the viewport (side slot when it fits,
        // right-edge overlay otherwise) so its toggles stay visible/clickable at
        // any resolution or DPI-scaled logical size.
        let settings_rect = if self.settings_open {
            layout_settings_drawer(
                ctx.clip_x,
                ctx.clip_y,
                map_x,
                map_w,
                map_y,
                map_h,
                settings_drawer::settings_content_min_height(self.settings_tab),
            )
        } else {
            None
        };
        if let Some(rect) = settings_rect {
            let panel_y = if rect.overlay { rect.y } else { py };
            let panel_h = if rect.overlay {
                rect.h
            } else {
                (rect.y + rect.h - panel_y).max(total_h)
            };
            draw_ark_panel(ctx, rect.x, panel_y, rect.w, panel_h, alpha.max(0.86), false);
            self.draw_settings_drawer(ctx, rect.x, rect.y, rect.w, rect.h, cfg);
        } else {
            self.last_fps_slider_rect = [0.0; 4];
        }
    }

    pub(super) fn draw_skull_btn(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, active: bool) {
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

    pub(super) fn draw_drawing_bar(&mut self, ctx: &mut DrawList, mut x: f32, y: f32, avail_w: f32) {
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

    pub(super) fn draw_waypoint_bar(&mut self, ctx: &mut DrawList, mut x: f32, y: f32, avail_w: f32, wp: &Waypoint) {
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
    pub(super) fn draw_spawns_drawer(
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
        self.draw_tab(ctx, x + pad, cy, tw, 22.0, "DINOS", self.spawn_tab == SpawnTab::Dinos, HitId::SpawnTabDinos);
        self.draw_tab(ctx, x + pad + tw + 4.0, cy, tw, 22.0, "RESOURCES", self.spawn_tab == SpawnTab::Resources, HitId::SpawnTabResources);
        cy += 28.0;

        let focused = self.text_focus == TextFocus::SpawnSearch;
        draw_ark_box(ctx, x + pad, cy, iw, 22.0, focused);
        ctx.draw_ui_icon(x + pad + 5.0, cy + 4.0, 14.0, 14.0, palette::ARK_MUTED_TEXT, ArkUiTex::IconSearch);
        let search_txt = if self.spawn_search.is_empty() && !focused {
            "Search...".to_string()
        } else if focused {
            format!("{}_", self.spawn_search)
        } else {
            self.spawn_search.clone()
        };
        let scol = if self.spawn_search.is_empty() && !focused { palette::TEXT_MUTED } else { palette::TEXT_PRIMARY };
        ctx.draw_text(x + pad + 24.0, cy + 4.0, &search_txt, FontKind::Small, 0.78, scol);
        self.hit_boxes.push(HitBox { x: x + pad, y: cy, w: iw, h: 22.0, id: HitId::SpawnSearchBox });
        cy += 28.0;

        self.draw_toggle_row(ctx, x + pad, &mut cy, iw, "Show on minimap", pinned_to_minimap, HitId::SpawnPinMinimap);
        if self.heat.selection.is_some() || !self.active_resources.is_empty() {
            self.draw_btn(ctx, x + pad, cy, iw, 20.0, "Clear the map", false, HitId::SpawnClear);
            cy += 24.0;
        }

        let now = Instant::now();
        let (status_txt, status_col) = match self.spawn_tab {
            SpawnTab::Dinos => match self.heat.status(now) {
                HeatStatus::Counting => ("Counting wild dinos...".to_string(), palette::TEXT_MUTED),
                HeatStatus::NoCounts => ("This server sends no dino counts".to_string(), palette::ACCENT_AMBER),
                HeatStatus::Live { age_s } => {
                    let total: u32 = self.heat.species().iter().map(|s| s.count).sum();
                    (format!("{total} wild alive, counted {age_s}s ago"), palette::TEXT_MUTED)
                }
            },
            SpawnTab::Resources if atlas.loaded_from_server => (format!("{} resources", atlas.resources.len()), palette::TEXT_MUTED),
            SpawnTab::Resources => ("Loading live map data...".to_string(), palette::TEXT_MUTED),
        };
        ctx.draw_text(x + pad + 2.0, cy, &status_txt, FontKind::Small, 0.66, status_col);
        cy += 14.0;

        let card = self
            .heat
            .selection
            .as_deref()
            .filter(|_| self.spawn_tab == SpawnTab::Dinos)
            .and_then(|sel| atlas.dinos.iter().find(|d| d.name == sel && !d.diet.is_empty()));
        let has_stat = card.is_some();
        let stat_h = if has_stat { 92.0 } else { 0.0 };
        let list_top = cy;
        let list_h = (y + h - cy - stat_h - 8.0).max(40.0);
        let row_h = if self.spawn_tab == SpawnTab::Dinos { 30.0 } else { 22.0 };
        let max_rows = (list_h / row_h).floor() as usize;
        let shown_rows;

        match self.spawn_tab {
            SpawnTab::Dinos => {
                let search = self.spawn_search.trim().to_ascii_lowercase();
                let species = if self.heat.status(now) == HeatStatus::NoCounts { &[][..] } else { self.heat.species() };
                let total: u32 = species.iter().map(|s| s.count).sum();
                let most = species.first().map_or(1, |s| s.count).max(1);
                let all = (!species.is_empty() && search.is_empty()).then(|| (ALL.to_string(), total, String::new()));
                let rows: Vec<(String, u32, String)> = all
                    .into_iter()
                    .chain(
                        species
                            .iter()
                            .filter(|s| s.name.to_ascii_lowercase().contains(&search))
                            .map(|s| (s.name.clone(), s.count, s.path.clone())),
                    )
                    .collect();
                shown_rows = rows.len();
                self.spawn_scroll = self.spawn_scroll.min(rows.len().saturating_sub(max_rows));
                self.heat_rows = rows.iter().map(|r| r.0.clone()).collect();
                for (idx, (name, count, path)) in rows.iter().enumerate().skip(self.spawn_scroll).take(max_rows) {
                    let row = SpeciesRow {
                        name: heat::label(name),
                        path,
                        count: *count,
                        // How this species compares with the most numerous one.
                        share: (name != ALL).then(|| *count as f32 / most as f32),
                        active: self.heat.selection.as_deref() == Some(name.as_str()),
                    };
                    self.draw_species_row(ctx, x + pad, cy, iw - SCROLLBAR_W, row_h - 3.0, &row, HitId::SpawnItem(idx));
                    cy += row_h;
                }
                if let Some(d) = card {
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
                shown_rows = matches.len();
                self.spawn_scroll = self.spawn_scroll.min(matches.len().saturating_sub(max_rows));
                for &idx in matches.iter().skip(self.spawn_scroll).take(max_rows) {
                    let r = &atlas.resources[idx];
                    let active = self.active_resources.contains(&r.id);
                    let label = if r.total_nodes > 0 {
                        format!("{} ({})", r.name, r.total_nodes)
                    } else {
                        r.name.clone()
                    };
                    self.draw_list_row(ctx, x + pad + 14.0, cy, iw - 14.0 - SCROLLBAR_W, row_h - 2.0, &truncate_chars(&label, 24), active, HitId::SpawnItem(idx));
                    ctx.fill_rect(x + pad, cy + 4.0, 10.0, 10.0, Color::from_hex(&r.color_hex, 0.95));
                    cy += row_h;
                }
            }
        }

        // The list scrolls with the mouse wheel; the bar says where in it you are.
        if shown_rows > max_rows && max_rows > 0 {
            let track = max_rows as f32 * row_h - 3.0;
            let (bx, thumb) = (x + pad + iw - 3.0, (track * max_rows as f32 / shown_rows as f32).max(12.0));
            let at = self.spawn_scroll as f32 / (shown_rows - max_rows) as f32;
            ctx.fill_rect(bx, list_top, 3.0, track, palette::ARK_HIGHLIGHT.with_alpha(0.16));
            ctx.fill_rect(bx, list_top + (track - thumb) * at, 3.0, thumb, palette::ARK_HIGHLIGHT.with_alpha(0.85));
        }
    }

    /// One species in the picker: its ARK dino icon in an item slot, name, live count and share.
    fn draw_species_row(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, row: &SpeciesRow<'_>, id: HitId) {
        let hover = self.hovering(x, y, w, h);
        if row.active {
            ctx.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.92), tex_ref(ArkUiTex::StatsBtnPressed));
            draw_ark_box(ctx, x, y, w, h, true);
        } else if hover {
            ctx.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.85), tex_ref(ArkUiTex::StatsBtnHover));
        }
        let slot = h - 2.0;
        ctx.draw_nine_slice(x + 2.0, y + 1.0, slot, slot, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.95), tex_ref(ArkUiTex::ItemNormalBox));
        let (ix, iy, side) = (x + 4.0, y + 3.0, slot - 4.0);
        // ARK's silhouettes are dark art: they read on a lit tile.
        ctx.fill_rect(ix, iy, side, side, palette::ARK_HIGHLIGHT.with_alpha(0.30));
        if row.share.is_none() {
            ctx.draw_ui_icon(ix, iy, side, side, palette::ARK_HEADER_TEXT, ArkUiTex::DinoPteroHead);
        } else {
            match species_icon::texture(row.path) {
                // Still loading, or a species with no dossier entry.
                TextureRef::ItemIcon { native_res: 0, .. } => ctx.draw_ui_icon(ix, iy, side, side, palette::ARK_HEADER_TEXT, ArkUiTex::DinoPteroHead),
                icon => ctx.draw_textured_rect(ix, iy, side, side, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), icon),
            }
        }
        let tx = x + slot + 8.0;
        let fg = if row.active { palette::ARK_HEADER_TEXT } else { palette::ARK_UI_TEXT };
        let name_y = y + h * if row.share.is_some() { 0.40 } else { 0.5 };
        ctx.draw_styled_text(tx, name_y, &truncate_chars(row.name, 20), TextStyle::UiSemiBold, FontKind::Small, 0.76, fg, TextAlign::Left, true);
        ctx.draw_styled_text(x + w - 6.0, name_y, &row.count.to_string(), TextStyle::StatValue, FontKind::Small, 0.76, palette::ARK_HEADER_TEXT, TextAlign::Right, true);
        if let Some(share) = row.share {
            let bw = x + w - 6.0 - tx;
            ctx.fill_rect(tx, y + h - 6.0, bw, 2.0, palette::ARK_HIGHLIGHT.with_alpha(0.14));
            ctx.fill_rect(tx, y + h - 6.0, (bw * share).max(2.0), 2.0, palette::ARK_HIGHLIGHT.with_alpha(0.80));
        }
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    fn hovering(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.is_cursor_active() && point_in_rect(self.cursor[0], self.cursor[1], x, y, w, h)
    }

    /// An ARK panel tab: the lit one glows and carries the underline.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_tab(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
        if active {
            ctx.draw_ui_icon_blend(x, y, w, h, Color::rgba(0.65, 0.95, 1.0, 0.45), ArkUiTex::PanelTabTextGlow, BlendMode::Additive);
        }
        let fg = if active {
            palette::ARK_HEADER_TEXT
        } else if self.hovering(x, y, w, h) {
            palette::ARK_UI_TEXT
        } else {
            palette::ARK_MUTED_TEXT
        };
        ctx.draw_styled_text(x + w * 0.5, y + h * 0.5 - 1.0, label, TextStyle::HeaderGoBold, FontKind::Small, if w < 80.0 { 0.66 } else { 0.80 }, fg, TextAlign::Center, true);
        if active {
            draw_ark_divider(ctx, x, y + h - 2.0, w);
        } else {
            ctx.fill_rect(x + 4.0, y + h - 1.0, w - 8.0, 1.0, palette::ARK_MUTED_TEXT.with_alpha(0.30));
        }
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    /// ARK's option checkbox, `side` square.
    pub(super) fn draw_checkbox(&self, ctx: &mut DrawList, x: f32, y: f32, side: f32, on: bool) {
        draw_ark_box(ctx, x, y, side, side, on);
        if on {
            ctx.fill_rect(x + 2.0, y + 2.0, side - 4.0, side - 4.0, palette::ARK_HIGHLIGHT.with_alpha(0.28));
            let at = |u: f32, v: f32| (x + side * u, y + side * v);
            let ((ax, ay), (bx, by), (cx, cy)) = (at(0.22, 0.52), at(0.42, 0.72), at(0.80, 0.28));
            ctx.draw_line(ax, ay, bx, by, 2.0, palette::ARK_HEADER_TEXT);
            ctx.draw_line(bx, by, cx, cy, 2.0, palette::ARK_HEADER_TEXT);
        }
    }

    /// A labelled option the whole row toggles.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_check_row(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, on: bool, id: HitId) {
        let side = (h - 2.0).clamp(10.0, 16.0);
        if self.hovering(x, y, w, h) {
            ctx.fill_rect(x - 2.0, y, w + 4.0, h, palette::ARK_HIGHLIGHT.with_alpha(0.12));
        }
        // Truncate so a narrow drawer never paints the label under the box.
        let avail = (w - side - 8.0).max(0.0);
        let mut shown = label.to_string();
        while shown.chars().count() > 3 && ctx.measure_text(&shown, FontKind::Small, 0.76).0 > avail {
            shown = truncate_chars(&shown, shown.chars().count() - 1);
        }
        let fg = if on { palette::TEXT_PRIMARY } else { palette::ARK_MUTED_TEXT };
        ctx.draw_styled_text(x, y + h * 0.5, &shown, TextStyle::UiSemiBold, FontKind::Small, 0.76, fg, TextAlign::Left, true);
        self.draw_checkbox(ctx, x + w - side, y + (h - side) * 0.5, side, on);
        self.hit_boxes.push(HitBox { x, y, w, h, id });
    }

    fn draw_heat_fullmap(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, vp: FullMapViewport) {
        let Some((_, _, field)) = self.heat.shown(Instant::now()) else { return };
        heat::draw(ctx, field, [vp.x, vp.y, vp.w, vp.h], (vp.w / 150.0).max(4.0), |sx, sy| {
            fullmap_screen_to_uv(sx, sy, vp).map(|(u, v)| snap.gps.uv_to_world(u, v))
        });
    }

    /// The legend, the reason there is no heat, and the count under the cursor.
    fn draw_heat_key(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, vp: FullMapViewport) {
        let Some(selected) = self.heat.selection.as_deref() else { return };
        let now = Instant::now();
        // Clear of the latitude and longitude axis labels.
        let (x, y) = (vp.x + vp.w - heat::LEGEND_W - 8.0, vp.y + vp.h - heat::LEGEND_H - 26.0);
        let Some((name, total, field)) = self.heat.shown(now) else {
            let text = match self.heat.status(now) {
                HeatStatus::NoCounts => "This server sends no dino counts",
                _ => "Counting wild dinos...",
            };
            draw_ark_box(ctx, x, y + heat::LEGEND_H - 24.0, heat::LEGEND_W, 24.0, false);
            ctx.draw_styled_text(x + 9.0, y + heat::LEGEND_H - 12.0, text, TextStyle::UiSemiBold, FontKind::Small, 0.72, palette::ARK_UI_TEXT, TextAlign::Left, true);
            return;
        };
        heat::draw_legend(ctx, x, y, name, total, field.peak);
        if !self.interactive {
            return;
        }
        let [cx, cy] = self.cursor;
        let Some((u, v)) = fullmap_screen_to_uv(cx, cy, vp) else { return };
        let (wx, wy) = snap.gps.uv_to_world(u, v);
        let near = field.count_within(wx, wy);
        if near == 0 {
            return;
        }
        let what = if selected == ALL { "wild dinos" } else { selected };
        let text = format!("{near} {what} within {}", heat::WITHIN_LABEL);
        regions::draw_outlined_label(ctx, cx, cy + 22.0, &text, TextStyle::UiSemiBold, FontKind::Small, 0.80, palette::ARK_HEADER_TEXT, Color::hex(0x000000, 0.90), TextAlign::Center, true);
    }

    fn draw_resources_fullmap(&self, ctx: &mut DrawList, snap: &WorldHudSnapshot, atlas: &MapAtlas, vp: FullMapViewport) {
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
        rect: MinimapRect,
        pu: f32,
        pv: f32,
        zoom: f32,
        heading_up: bool,
    ) {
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_btn(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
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
    pub(super) fn draw_list_row(&mut self, ctx: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, active: bool, id: HitId) {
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
    pub(super) fn draw_toggle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, on: bool, id: HitId) {
        self.draw_check_row(ctx, x, *cy, w, 19.0, label, on, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_cycle_row(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, label: &str, val: &str, id: HitId) {
        ctx.draw_text(x, *cy + 2.0, label, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
        self.draw_btn(ctx, x + w - 82.0, *cy, 82.0, 18.0, val, false, id);
        *cy += 21.0;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_stepper_row(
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
