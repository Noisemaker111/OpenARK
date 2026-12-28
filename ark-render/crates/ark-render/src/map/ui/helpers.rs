use super::*;
use ::ark_ui::paper_map::{self, INK, marks};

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
pub(super) fn project_to_minimap_unclamped(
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

pub(super) fn clip_segment_to_circle(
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
pub(super) fn draw_styled_stroke(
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
            let casing_col = INK.with_alpha(casing_alpha);
            ctx.fill_circle(p[0], p[1], r + 0.8, 10, casing_col);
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

    let casing_col = INK.with_alpha(casing_alpha);
    let casing_w = width + 1.6;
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

pub(super) fn truncate_chars(s: &str, max_chars: usize) -> String {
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

pub(super) fn remap_tile_uv(u: f32, v: f32, uv_half: f32, meta: TileMeta) -> (f32, f32, f32, f32) {
    let [tu, tv] = tiles::map_gps_uv_to_tile_uv(u, v, meta);
    let su = meta.uv_max[0] - meta.uv_min[0];
    let sv = meta.uv_max[1] - meta.uv_min[1];
    (tu, tv, uv_half * su, uv_half * sv)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_minimap_gps_grid(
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
    let grid_col = INK.with_alpha(alpha * 0.20);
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

/// The map picture over paper. At full strength it is multiplied onto it, as ink and wash; a
/// see-through map keeps the picture see-through too, since a multiply cannot fade.
#[allow(clippy::too_many_arguments)]
pub(super) fn wash_with_strength(ctx: &mut DrawList, rect: [f32; 4], centre: [f32; 2], half: [f32; 2], rot: f32, circular: bool, strength: f32, tex: TextureRef) {
    let [x, y, w, h] = rect;
    if strength >= 0.995 {
        paper_map::wash(ctx, rect, centre, half, rot, circular, tex);
    } else if circular {
        ctx.draw_textured_circle(x + w * 0.5, y + h * 0.5, w * 0.5, centre[0], centre[1], half[0], rot, Color::rgba(1.0, 0.96, 0.88, strength), tex);
    } else {
        ctx.draw_textured_rect(x, y, w, h, centre[0], centre[1], half[0], half[1], rot, Color::rgba(1.0, 0.96, 0.88, strength), tex);
    }
}

/// Whether a place is under ground or in a cave; unknown until the server says where the ground is.
pub(super) fn is_below(atlas: &MapAtlas, world: [f32; 3]) -> bool {
    atlas.ground.as_ref().is_some_and(|g| g.below(world))
}

fn pin_look(below: bool) -> marks::Look {
    if below { marks::Look::Below } else { marks::Look::Open }
}

pub(super) fn draw_bed_pin(ctx: &mut DrawList, [x, y]: [f32; 2], r: f32, ready: bool, below: bool) {
    // A bed that cannot be used yet is only outlined.
    marks::draw(ctx, "bed", x, y, r, if ready { pin_look(below) } else { marks::Look::Off });
}

pub(super) fn draw_waypoint_pin(ctx: &mut DrawList, x: f32, y: f32, wp: &Waypoint, r: f32, below: bool) {
    let kind = match wp.icon {
        _ if wp.is_death => return marks::draw(ctx, "skull", x, y, r * 1.15, pin_look(below)),
        WaypointIcon::Pin => "pin",
        WaypointIcon::Skull => "skull",
        WaypointIcon::Cave => "cave",
        WaypointIcon::Metal => "metal",
        WaypointIcon::Crystal => "crystal",
        _ => {
            let col = Color::from_hex(&wp.color_hex, 0.98);
            let col = if below { marks::buried(col) } else { col };
            return ctx.draw_marker_shape(x, y, r * 0.9, wp.icon.shape(), col, INK);
        }
    };
    marks::draw_tinted(ctx, kind, x, y, r, pin_look(below), Some(Color::from_hex(&wp.color_hex, 1.0)));
}

/// An obelisk in its own colour, or a cave's mouth.
pub(super) fn draw_landmark_pin(ctx: &mut DrawList, x: f32, y: f32, side: f32, lm: &crate::map::atlas::LandmarkPin) {
    if lm.kind == LandmarkKind::Obelisk {
        marks::draw_tinted(ctx, "obelisk", x, y, side * 0.62, marks::Look::Open, Some(Color::from_hex(&lm.color_hex, 1.0)));
    } else {
        marks::draw(ctx, "cave", x, y, side * 0.46, marks::Look::Open);
    }
}

/// The player: a red arrow on bare paper, which nothing else on the map is.
pub(super) fn draw_you(ctx: &mut DrawList, x: f32, y: f32, angle: f32, r: f32) {
    ctx.fill_circle(x, y, r + 3.5, 24, paper_map::PAPER.with_alpha(0.55));
    ctx.draw_chevron(x, y, angle, r, paper_map::RED_INK, INK);
}

pub(super) fn draw_fullmap_gps_ticks(ctx: &mut DrawList, vp: FullMapViewport, snap: &WorldHudSnapshot, lines: bool) {
    let major_line = INK.with_alpha(0.17);
    let center_line = INK.with_alpha(0.30);
    let major_tick = INK.with_alpha(0.85);
    let minor_tick = INK.with_alpha(0.55);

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
            if lines {
                ctx.draw_line(sx, vp.y, sx, vp.y + vp.h, thick, col);
            }
            ctx.draw_line(sx, vp.y + vp.h - 6.0, sx, vp.y + vp.h, 1.2, major_tick);
            if sx > vp.x + 42.0 && sx < vp.x + vp.w - 14.0 {
                paper_map::letter_on_map(ctx, sx, vp.y + vp.h - 12.0, &format!("{g}"), TextStyle::UiSemiBold, 0.80, INK, TextAlign::Center);
            }
        }
        if sy > vp.y + 1.0 && sy < vp.y + vp.h - 1.0 {
            if lines {
                ctx.draw_line(vp.x, sy, vp.x + vp.w, sy, thick, col);
            }
            ctx.draw_line(vp.x, sy, vp.x + 6.0, sy, 1.2, major_tick);
            if sy > vp.y + 24.0 && sy < vp.y + vp.h - 24.0 {
                paper_map::letter_on_map(ctx, vp.x + 9.0, sy, &format!("{g}"), TextStyle::UiSemiBold, 0.80, INK, TextAlign::Left);
            }
        }
    }

    // Corner `Lat` (top-left with cyan down-triangle) and `Lon` (bottom-left with cyan right-triangle)
    let tri_col = INK;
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
            [vp.x + 34.0, vp.y + vp.h - 16.0],
            [vp.x + 34.0, vp.y + vp.h - 8.0],
            [vp.x + 41.0, vp.y + vp.h - 12.0],
            tri_col,
        ),
    ];
    ctx.draw_fcanvas_tris(corner_tris, TextureRef::White, BlendMode::Translucent);
    paper_map::letter_on_map(ctx, vp.x + 18.0, vp.y + 10.5, "Lat", TextStyle::UiSemiBold, 0.80, INK, TextAlign::Left);
    paper_map::letter_on_map(ctx, vp.x + 7.0, vp.y + vp.h - 12.0, "Lon", TextStyle::UiSemiBold, 0.80, INK, TextAlign::Left);
}

pub(super) fn draw_custom_cursor(ctx: &mut DrawList, x: f32, y: f32) {
    let tris = vec![
        solid_tri([x - 1.0, y - 1.0], [x + 14.0, y + 6.0], [x + 5.0, y + 14.0], INK),
        solid_tri([x, y], [x + 12.0, y + 5.5], [x + 4.8, y + 12.0], paper_map::PAPER),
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
pub(super) fn draw_map_ping_pin(
    ctx: &mut DrawList,
    sx: f32,
    sy: f32,
    scale: f32,
    fade: f32,
    p: &ActivePing,
    show_label: bool,
    below: bool,
) {
    let creature = crate::pings::creature_summary(p.ping.id);
    let accent_hex = creature
        .as_ref()
        .map_or(p.ping.color_hex.as_str(), |(_, k)| k.accent_hex());
    let col = Color::from_hex(accent_hex, 0.96 * fade);
    let col = if below { marks::buried(col) } else { col };
    let out = INK.with_alpha(fade);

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
            paper_map::letter_on_map(ctx, sx, lbl_y, &lbl, TextStyle::UiSemiBold, 0.75, paper_map::dye(col), TextAlign::Center);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_dashed_rect(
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
pub(super) fn point_in_rect(x: f32, y: f32, rx: f32, ry: f32, rw: f32, rh: f32) -> bool {
    x >= rx && x <= rx + rw && y >= ry && y <= ry + rh
}
