//! Pure Rust in-game ARK settings visualizer & in-world overlays (`DrawList` out, zero game memory).
//!
//! Uses the exact same verified catalog and formulas (`crate::settings_math`) as the web panel:
//! 1. **In-world cliff/ledge fall-damage HUD**: shows exact drop height in meters & ARK walls,
//!    damage you would take NOW vs AFTER for your current HP, and an interactive cliff diagram.
//! 2. **In-world base regrow boundary overlay**: draws the projected server no-regrow boundary
//!    around the structure you're standing near (NOW vs AFTER), resource regrowth markers, and
//!    a top-down mini base map + plain-words proposal panel.
//! 3. **Compact admin-only Apply Live / Undo controls** (hidden/disabled for non-admins).

use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::geom::{FCanvasUVTri, FontKind};
use crate::settings_math::{
    FALL_ZERO_DAMAGE_MULT, WALL_HEIGHT_M, day_cycle_profile, fall_damage_at_height, fall_profile,
    regrow_profile,
};
use crate::widgets::{
    ArkBtnState, draw_ark_button, draw_ark_divider, draw_ark_header_centered, draw_ark_panel,
    draw_ark_tooltip_frame,
};

const C_SAFE: Color = Color::rgba(0.28, 0.86, 0.56, 1.0);
const C_HURT: Color = Color::rgba(0.96, 0.72, 0.24, 1.0);
const C_FATAL: Color = Color::rgba(0.95, 0.34, 0.36, 1.0);
const C_ACCENT: Color = Color::rgba(0.18, 0.78, 0.86, 1.0);
const C_MUTED: Color = Color::rgba(0.56, 0.63, 0.70, 0.95);
const C_SUBTLE: Color = Color::rgba(0.38, 0.44, 0.50, 0.9);
const C_BG_DARK: Color = Color::rgba(0.04, 0.06, 0.08, 0.86);

fn fmt_m(m: f64) -> String {
    if !m.is_finite() {
        "Never".into()
    } else if m < 20.0 {
        let s = format!("{m:.1}");
        format!("{} m", s.trim_end_matches(".0"))
    } else {
        format!("{:.0} m", m)
    }
}

fn fmt_min(min: f64) -> String {
    if min < 1.0 {
        format!("{:.0}s", min * 60.0)
    } else if min < 60.0 {
        format!("{:.0}m", min)
    } else {
        let h = (min / 60.0).floor() as u32;
        let rem = (min % 60.0).round() as u32;
        if rem == 0 { format!("{h}h") } else { format!("{h}h {rem}m") }
    }
}

fn fill_convex_poly(list: &mut DrawList, pts: &[[f32; 2]], col: Color) {
    if pts.len() < 3 || col.a <= 0.001 {
        return;
    }
    let c = [col.r, col.g, col.b, col.a];
    let mut tris = Vec::with_capacity(pts.len() - 2);
    for i in 1..(pts.len() - 1) {
        tris.push(FCanvasUVTri {
            v0_pos: pts[0],
            v0_uv: [0.0, 0.0],
            v0_color: c,
            v1_pos: pts[i],
            v1_uv: [0.0, 0.0],
            v1_color: c,
            v2_pos: pts[i + 1],
            v2_uv: [0.0, 0.0],
            v2_color: c,
        });
    }
    list.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
}

fn draw_line(list: &mut DrawList, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, col: Color) {
    list.draw_polyline(&[[x0, y0], [x1, y1]], thickness, col);
}

fn draw_arc(list: &mut DrawList, cx: f32, cy: f32, r: f32, thickness: f32, a0: f32, a1: f32, col: Color) {
    let steps = 32;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = a0 + (a1 - a0) * t;
        pts.push([cx + a.cos() * r, cy + a.sin() * r]);
    }
    list.draw_polyline(&pts, thickness, col);
}

fn draw_dashed_line(list: &mut DrawList, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, dash: f32, gap: f32, col: Color) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let mut t = 0.0;
    while t < len {
        let t1 = (t + dash).min(len);
        draw_line(list, x0 + ux * t, y0 + uy * t, x0 + ux * t1, y0 + uy * t1, thickness, col);
        t += dash + gap;
    }
}

fn draw_rect_outline(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, t: f32, col: Color) {
    list.fill_rect(x, y, w, t, col);
    list.fill_rect(x, y + h - t, w, t, col);
    list.fill_rect(x, y, t, h, col);
    list.fill_rect(x + w - t, y, t, h, col);
}

// === 1. IN-WORLD CLIFF / LEDGE FALL-DAMAGE OVERLAY + SETTINGS PANEL ===

pub struct FallOverlayModel {
    /// Raytraced drop height at the cliff/ledge the survivor is looking over (meters).
    pub ledge_drop_m: f64,
    /// Projected screen coordinates of the ledge impact point (0..w, 0..h).
    pub ledge_screen: [f32; 2],
    /// Survivor's current max HP.
    pub player_hp: f64,
    /// Current saved server `MaxFallSpeedMultiplier`.
    pub now_fall_mult: f64,
    /// Draft / proposed `MaxFallSpeedMultiplier`.
    pub after_fall_mult: f64,
    /// `PlayerResistanceMultiplier`.
    pub resistance_mult: f64,
    /// True only when the local player's Steam64 is in server admins.
    pub is_admin: bool,
    /// Optional plain-words ask shown in the panel header.
    pub ask_text: String,
}

pub fn draw_fall_overlay(list: &mut DrawList, m: &FallOverlayModel) {
    let now_p = fall_profile(m.now_fall_mult, m.player_hp, m.resistance_mult);
    let after_p = fall_profile(m.after_fall_mult, m.player_hp, m.resistance_mult);
    let dmg_now = fall_damage_at_height(m.ledge_drop_m, m.now_fall_mult, m.resistance_mult);
    let dmg_after = fall_damage_at_height(m.ledge_drop_m, m.after_fall_mult, m.resistance_mult);

    // --- A. In-world ledge drop marker (left / center viewport) ---
    let [lx, ly] = m.ledge_screen;
    let top_y = (ly - 180.0).max(90.0);
    // Vertical plumb line from ledge edge to impact spot
    draw_dashed_line(list, lx, top_y, lx, ly, 2.5, 8.0, 5.0, C_ACCENT.with_alpha(0.9));
    // Impact target ring
    list.stroke_circle(lx, ly, 16.0, 2.5, 24, C_ACCENT);
    list.fill_circle(lx, ly, 4.5, 16, C_ACCENT);

    // Floating ledge HUD card beside impact point
    let card_x = (lx + 26.0).min(list.clip_x - 760.0);
    let card_y = (top_y + 16.0).max(80.0);
    let card_w = 320.0;
    let card_h = 152.0;
    draw_ark_tooltip_frame(list, card_x, card_y, card_w, card_h);
    let walls = m.ledge_drop_m / WALL_HEIGHT_M;
    list.draw_styled_text(
        card_x + 14.0,
        card_y + 18.0,
        &format!("LEDGE DROP  {:.1} m  ({:.1} walls)", m.ledge_drop_m, walls),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.92,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    draw_ark_divider(list, card_x + 14.0, card_y + 42.0, card_w - 28.0);

    let fmt_outcome = |dmg: f64| -> (String, Color) {
        if dmg <= 0.5 {
            ("0 dmg  (SAFE)".into(), C_SAFE)
        } else if dmg >= m.player_hp {
            (format!("{:.0} dmg  (FATAL at {:.0} HP)", dmg, m.player_hp), C_FATAL)
        } else {
            (format!("{:.0} dmg  ({:.0} HP left)", dmg, m.player_hp - dmg), C_HURT)
        }
    };
    let (now_txt, now_col) = fmt_outcome(dmg_now);
    let (after_txt, after_col) = fmt_outcome(dmg_after);

    list.draw_styled_text(
        card_x + 14.0,
        card_y + 56.0,
        &format!("NOW ({:.2}x):", m.now_fall_mult),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.85,
        C_MUTED,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        card_x + 110.0,
        card_y + 56.0,
        &now_txt,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.88,
        now_col,
        TextAlign::Left,
        true,
    );

    list.draw_styled_text(
        card_x + 14.0,
        card_y + 88.0,
        &format!("AFTER ({:.2}x):", m.after_fall_mult),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.88,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        card_x + 110.0,
        card_y + 88.0,
        &after_txt,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.92,
        after_col,
        TextAlign::Left,
        true,
    );

    list.draw_styled_text(
        card_x + 14.0,
        card_y + 122.0,
        "Lower MaxFallSpeed = MORE damage (shorter safe drop)",
        TextStyle::HudShadowed,
        FontKind::Small,
        0.74,
        C_MUTED,
        TextAlign::Left,
        true,
    );

    // --- B. Right-hand ARK Settings Preview Panel with embedded Cliff Diagram ---
    let pw = 520.0;
    let ph = 620.0;
    let px = list.clip_x - pw - 36.0;
    let py = (list.clip_y - ph) * 0.5;
    draw_ark_panel(list, px, py, pw, ph, 0.94, true);
    draw_ark_header_centered(list, px + pw * 0.5, py + 32.0, "SERVER SETTING PREVIEW", 0.95);
    draw_ark_divider(list, px + 22.0, py + 56.0, pw - 44.0);

    // Setting name & ask bar
    list.draw_styled_text(
        px + 24.0,
        py + 70.0,
        &format!("Ask: \"{}\"", m.ask_text),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.82,
        C_ACCENT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        px + 24.0,
        py + 96.0,
        &format!(
            "MaxFallSpeedMultiplier   {:.2}x  ->  {:.2}x   (Survivor {:.0} HP)",
            m.now_fall_mult, m.after_fall_mult, m.player_hp
        ),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.88,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );

    // Embedded cliff diagram box
    let dx = px + 24.0;
    let dy = py + 132.0;
    let dw = pw - 48.0;
    let dh = 318.0;
    list.fill_rect(dx, dy, dw, dh, C_BG_DARK);
    draw_rect_outline(list, dx, dy, dw, dh, 1.5, C_SUBTLE);

    let peak = [
        now_p.safe_height_m,
        now_p.fatal_height_m.unwrap_or(0.0),
        after_p.safe_height_m,
        after_p.fatal_height_m.unwrap_or(0.0),
        m.ledge_drop_m,
    ]
    .into_iter()
    .filter(|v| v.is_finite())
    .fold(24.0_f64, f64::max);
    let max_h = ((peak * 1.18) / 5.0).ceil().mul_add(5.0, 0.0).min(85.0);
    let ground_y = dy + dh - 28.0;
    let top_plot_y = dy + 34.0;
    let y_of = |meters: f64| -> f32 {
        let clamped = meters.clamp(0.0, max_h);
        ground_y - ((clamped / max_h) as f32) * (ground_y - top_plot_y)
    };

    // Ruler lines
    let step = if max_h <= 30.0 { 6.0 } else if max_h <= 60.0 { 12.0 } else { 15.0 };
    let mut hm = 0.0;
    while hm <= max_h + 0.1 {
        let ry = y_of(hm);
        draw_line(list, dx + 56.0, ry, dx + dw - 10.0, ry, 1.0, Color::rgba(1.0, 1.0, 1.0, 0.08));
        list.draw_styled_text(
            dx + 48.0,
            ry - 6.0,
            &format!("{:.0}m", hm),
            TextStyle::HudShadowed,
            FontKind::Small,
            0.72,
            C_MUTED,
            TextAlign::Right,
            true,
        );
        hm += step;
    }

    // Two cliff columns: NOW vs AFTER
    for (idx, (p, title, cx, is_after)) in [
        (now_p, format!("NOW {:.2}x", m.now_fall_mult), dx + 68.0, false),
        (after_p, format!("AFTER {:.2}x", m.after_fall_mult), dx + 272.0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let cw = 186.0;
        let alpha = if is_after { 1.0 } else { 0.65 };
        list.draw_styled_text(
            cx + cw * 0.5,
            dy + 12.0,
            &title,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.84,
            if is_after { palette::ARK_HEADER_TEXT } else { C_MUTED },
            TextAlign::Center,
            true,
        );
        let safe_y = if p.zero_fall_damage { top_plot_y } else { y_of(p.safe_height_m) };
        let fatal_y = p.fatal_height_m.map(y_of).unwrap_or(top_plot_y);
        // Safe zone (green)
        list.fill_rect(cx, safe_y, cw, (ground_y - safe_y).max(0.0), C_SAFE.with_alpha(0.32 * alpha));
        // Hurt zone (amber)
        if !p.zero_fall_damage && safe_y > top_plot_y {
            let hurt_top = if p.fatal_height_m.is_some() { fatal_y } else { top_plot_y };
            list.fill_rect(cx, hurt_top, cw, (safe_y - hurt_top).max(0.0), C_HURT.with_alpha(0.28 * alpha));
        }
        // Fatal zone (red)
        if !p.zero_fall_damage && p.fatal_height_m.is_some() && fatal_y > top_plot_y {
            list.fill_rect(cx, top_plot_y, cw, (fatal_y - top_plot_y).max(0.0), C_FATAL.with_alpha(0.36 * alpha));
        }
        draw_rect_outline(
            list,
            cx,
            top_plot_y,
            cw,
            ground_y - top_plot_y,
            if is_after { 1.8 } else { 1.0 },
            if is_after { C_ACCENT } else { C_SUBTLE },
        );

        if p.zero_fall_damage {
            list.draw_styled_text(
                cx + cw * 0.5,
                (top_plot_y + ground_y) * 0.5 - 8.0,
                "NO FALL DAMAGE",
                TextStyle::UiSemiBold,
                FontKind::Small,
                0.82,
                C_SAFE,
                TextAlign::Center,
                true,
            );
        } else {
            draw_line(list, cx, safe_y, cx + cw, safe_y, 2.2, C_SAFE);
            if p.fatal_height_m.is_some() {
                draw_line(list, cx, fatal_y, cx + cw, fatal_y, 2.2, C_FATAL);
            }
            let tight = p.fatal_height_m.is_some() && (safe_y - fatal_y).abs() < 24.0;
            if tight {
                // Stack both labels cleanly above the fatal line so neither touches a line.
                let fm = p.fatal_height_m.unwrap_or(0.0);
                let top_lbl_y = (fatal_y - 36.0).max(top_plot_y + 4.0);
                list.draw_styled_text(
                    cx + 6.0,
                    top_lbl_y,
                    &format!("Dead: {}  ({:.1}w)", fmt_m(fm), fm / WALL_HEIGHT_M),
                    TextStyle::UiSemiBold,
                    FontKind::Small,
                    0.78,
                    C_FATAL,
                    TextAlign::Left,
                    true,
                );
                list.draw_styled_text(
                    cx + 6.0,
                    top_lbl_y + 17.0,
                    &format!("Safe <= {}  ({:.1}w)", fmt_m(p.safe_height_m), p.safe_height_m / WALL_HEIGHT_M),
                    TextStyle::UiSemiBold,
                    FontKind::Small,
                    0.76,
                    C_SAFE,
                    TextAlign::Left,
                    true,
                );
            } else {
                list.draw_styled_text(
                    cx + 6.0,
                    (safe_y - 17.0).max(top_plot_y + 2.0),
                    &format!("Safe <= {}", fmt_m(p.safe_height_m)),
                    TextStyle::UiSemiBold,
                    FontKind::Small,
                    0.76,
                    C_SAFE,
                    TextAlign::Left,
                    true,
                );
                if let Some(half_m) = p.half_hp_height_m {
                    let hy = y_of(half_m);
                    if (hy - safe_y).abs() > 20.0 && (p.fatal_height_m.map(|_| (hy - fatal_y).abs() > 20.0).unwrap_or(true)) {
                        draw_dashed_line(list, cx, hy, cx + cw, hy, 1.5, 5.0, 4.0, C_HURT);
                        list.draw_styled_text(
                            cx + 6.0,
                            (hy - 16.0).max(top_plot_y + 2.0),
                            &format!("Half HP: {}", fmt_m(half_m)),
                            TextStyle::HudShadowed,
                            FontKind::Small,
                            0.72,
                            C_HURT,
                            TextAlign::Left,
                            true,
                        );
                    }
                }
                if let Some(fm) = p.fatal_height_m {
                    list.draw_styled_text(
                        cx + 6.0,
                        (fatal_y - 17.0).max(top_plot_y + 2.0),
                        &format!("Dead: {}", fmt_m(fm)),
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        0.78,
                        C_FATAL,
                        TextAlign::Left,
                        true,
                    );
                } else {
                    list.draw_styled_text(
                        cx + cw * 0.5,
                        top_plot_y + 8.0,
                        &format!("Survives any drop (max {:.0})", p.max_possible_damage),
                        TextStyle::HudShadowed,
                        FontKind::Small,
                        0.70,
                        C_HURT,
                        TextAlign::Center,
                        true,
                    );
                }
            }
        }
        // Overlay current ledge drop height marker across both bars
        if m.ledge_drop_m > 0.5 && m.ledge_drop_m <= max_h {
            let ly_bar = y_of(m.ledge_drop_m);
            draw_dashed_line(list, cx, ly_bar, cx + cw, ly_bar, 1.8, 4.0, 3.0, C_ACCENT);
            if is_after {
                list.draw_styled_text(
                    cx + cw - 6.0,
                    (ly_bar - 16.0).max(top_plot_y + 2.0),
                    &format!("This ledge ({:.0}m)", m.ledge_drop_m),
                    TextStyle::UiSemiBold,
                    FontKind::Small,
                    0.72,
                    C_ACCENT,
                    TextAlign::Right,
                    true,
                );
            }
        }
        let _ = idx;
    }

    // Bottom info + admin action buttons
    list.draw_styled_text(
        px + 24.0,
        dy + dh + 14.0,
        &format!(
            "Direction: Lower = MORE fall damage · Higher = SAFER · Zero dmg >= {:.2}x",
            FALL_ZERO_DAMAGE_MULT
        ),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.78,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        px + 24.0,
        dy + dh + 38.0,
        "Applies live on The Island with zero restart. Full history & 1-tap Undo.",
        TextStyle::HudShadowed,
        FontKind::Small,
        0.76,
        C_MUTED,
        TextAlign::Left,
        true,
    );

    let btn_y = py + ph - 62.0;
    let apply_state = if m.is_admin { ArkBtnState::Hover } else { ArkBtnState::Disabled };
    draw_ark_button(
        list,
        px + 24.0,
        btn_y,
        228.0,
        40.0,
        if m.is_admin { "APPLY LIVE" } else { "ADMIN ONLY" },
        apply_state,
        false,
        0.9,
    );
    draw_ark_button(list, px + 266.0, btn_y, 110.0, 40.0, "UNDO", if m.is_admin { ArkBtnState::Normal } else { ArkBtnState::Disabled }, false, 0.85);
    draw_ark_button(list, px + 388.0, btn_y, 108.0, 40.0, "CLOSE", ArkBtnState::Normal, false, 0.85);
}

// === 2. IN-WORLD BASE RESOURCE REGROWTH OVERLAY + PROPOSAL PANEL ===

pub struct RegrowOverlayModel {
    pub now_struct_mult: f64,
    pub after_struct_mult: f64,
    pub now_player_mult: f64,
    pub after_player_mult: f64,
    pub now_respawn_mult: f64,
    pub after_respawn_mult: f64,
    pub is_admin: bool,
    pub ask_text: String,
    /// Projected screen-space polygon of the NOW no-regrow ground boundary around the base.
    pub now_world_poly: Vec<[f32; 2]>,
    /// Projected screen-space polygon of the AFTER no-regrow ground boundary around the base.
    pub after_world_poly: Vec<[f32; 2]>,
    /// Projected screen-space resource markers that will start regrowing.
    pub regrow_pins: Vec<([f32; 2], String)>,
}

pub fn draw_regrow_overlay(list: &mut DrawList, m: &RegrowOverlayModel) {
    let now_p = regrow_profile(m.now_struct_mult, 1.0, m.now_player_mult, m.now_respawn_mult);
    let after_p = regrow_profile(m.after_struct_mult, 1.0, m.after_player_mult, m.after_respawn_mult);

    // --- A. In-world ground boundary polygons (NOW dashed gray vs AFTER glowing teal) ---
    if m.now_world_poly.len() >= 3 {
        for i in 0..m.now_world_poly.len() {
            let a = m.now_world_poly[i];
            let b = m.now_world_poly[(i + 1) % m.now_world_poly.len()];
            draw_dashed_line(list, a[0], a[1], b[0], b[1], 2.8, 10.0, 7.0, Color::rgba(0.86, 0.90, 0.94, 0.88));
        }
        let top_v = m.now_world_poly[1];
        list.fill_rect(top_v[0] - 138.0, top_v[1] - 32.0, 276.0, 24.0, C_BG_DARK);
        draw_rect_outline(list, top_v[0] - 138.0, top_v[1] - 32.0, 276.0, 24.0, 1.0, C_MUTED.with_alpha(0.6));
        list.draw_styled_text(
            top_v[0],
            top_v[1] - 27.0,
            &format!("NOW: {} ({:.1} foundations) blocked", fmt_m(now_p.tree.core_radius_m), now_p.tree.core_foundations),
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.78,
            Color::rgba(0.90, 0.93, 0.96, 1.0),
            TextAlign::Center,
            true,
        );
    }
    if m.after_world_poly.len() >= 3 {
        let col = if after_p.trees_inside_base_risk { C_FATAL } else { C_ACCENT };
        fill_convex_poly(list, &m.after_world_poly, col.with_alpha(0.18));
        for i in 0..m.after_world_poly.len() {
            let a = m.after_world_poly[i];
            let b = m.after_world_poly[(i + 1) % m.after_world_poly.len()];
            draw_line(list, a[0], a[1], b[0], b[1], 3.4, col);
        }
        let cx = m.after_world_poly.iter().map(|p| p[0]).sum::<f32>() / m.after_world_poly.len() as f32;
        let cy = m.after_world_poly.iter().map(|p| p[1]).sum::<f32>() / m.after_world_poly.len() as f32;
        list.fill_rect(cx - 190.0, cy - 22.0, 380.0, 44.0, C_BG_DARK);
        draw_rect_outline(list, cx - 190.0, cy - 22.0, 380.0, 44.0, 1.4, col);
        list.draw_styled_text(
            cx,
            cy - 17.0,
            &format!("AFTER: {} ({:.1} foundations)", fmt_m(after_p.tree.core_radius_m), after_p.tree.core_foundations),
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.86,
            col,
            TextAlign::Center,
            true,
        );
        list.draw_styled_text(
            cx,
            cy + 3.0,
            "Trees & rocks regrow outside this cyan line",
            TextStyle::HudShadowed,
            FontKind::Small,
            0.74,
            palette::ARK_UI_TEXT,
            TextAlign::Center,
            true,
        );
    }

    // Regrowing tree/rock world pins
    for (pos, label) in &m.regrow_pins {
        list.fill_circle(pos[0], pos[1], 6.5, 16, C_SAFE);
        list.stroke_circle(pos[0], pos[1], 11.5, 2.0, 20, C_SAFE.with_alpha(0.9));
        let pill_w = (label.len() as f32 * 7.6 + 16.0).max(120.0);
        list.fill_rect(pos[0] + 15.0, pos[1] - 12.0, pill_w, 22.0, C_BG_DARK);
        draw_rect_outline(list, pos[0] + 15.0, pos[1] - 12.0, pill_w, 22.0, 1.0, C_SAFE.with_alpha(0.55));
        list.draw_styled_text(
            pos[0] + 23.0,
            pos[1] - 8.0,
            label,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.76,
            C_SAFE,
            TextAlign::Left,
            true,
        );
    }

    // --- B. Right-hand ARK Settings Preview Panel ---
    let pw = 540.0;
    let ph = 640.0;
    let px = list.clip_x - pw - 36.0;
    let py = (list.clip_y - ph) * 0.5;
    draw_ark_panel(list, px, py, pw, ph, 0.94, true);
    draw_ark_header_centered(list, px + pw * 0.5, py + 32.0, "BASE RESOURCE REGROW PREVIEW", 0.92);
    draw_ark_divider(list, px + 22.0, py + 56.0, pw - 44.0);

    list.draw_styled_text(
        px + 24.0,
        py + 70.0,
        &format!("Ask: \"{}\"", m.ask_text),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.82,
        C_ACCENT,
        TextAlign::Left,
        true,
    );

    // Proposed diff rows
    let rows = [
        ("Structure block radius", format!("{:.2}x ({})", m.now_struct_mult, fmt_m(now_p.tree.core_radius_m)), format!("{:.2}x ({})", m.after_struct_mult, fmt_m(after_p.tree.core_radius_m))),
        ("Player block radius", format!("{:.2}x ({})", m.now_player_mult, fmt_m(now_p.tree.player_radius_m)), format!("{:.2}x ({})", m.after_player_mult, fmt_m(after_p.tree.player_radius_m))),
        ("Tree & rock respawn", format!("{}-{}", fmt_min(now_p.tree.respawn_min_minutes), fmt_min(now_p.tree.respawn_max_minutes)), format!("{}-{}", fmt_min(after_p.tree.respawn_min_minutes), fmt_min(after_p.tree.respawn_max_minutes))),
    ];
    for (i, (label, before, after)) in rows.iter().enumerate() {
        let ry = py + 102.0 + i as f32 * 30.0;
        list.draw_styled_text(px + 24.0, ry, label, TextStyle::HudShadowed, FontKind::Small, 0.82, palette::ARK_UI_TEXT, TextAlign::Left, true);
        list.draw_styled_text(px + 250.0, ry, before, TextStyle::HudShadowed, FontKind::Small, 0.80, C_MUTED, TextAlign::Left, true);
        list.draw_styled_text(px + 372.0, ry, "->", TextStyle::HudShadowed, FontKind::Small, 0.80, C_SUBTLE, TextAlign::Left, true);
        list.draw_styled_text(px + 398.0, ry, after, TextStyle::UiSemiBold, FontKind::Small, 0.84, C_ACCENT, TextAlign::Left, true);
    }

    // Embedded top-down mini base regrow map
    let mx = px + 24.0;
    let my = py + 202.0;
    let mw = pw - 48.0;
    let mh = 266.0;
    list.fill_rect(mx, my, mw, mh, C_BG_DARK);
    draw_rect_outline(list, mx, my, mw, mh, 1.5, C_SUBTLE);
    let mcx = mx + mw * 0.5;
    let mcy = my + mh * 0.46;
    let mscale = 1.65_f32; // fits -60m..+60m with room for legend below

    // NOW square
    let now_half = (now_p.tree.core_radius_m as f32 + 4.5) * mscale;
    draw_dashed_line(list, mcx - now_half, mcy - now_half, mcx + now_half, mcy - now_half, 1.5, 6.0, 4.0, C_MUTED);
    draw_dashed_line(list, mcx + now_half, mcy - now_half, mcx + now_half, mcy + now_half, 1.5, 6.0, 4.0, C_MUTED);
    draw_dashed_line(list, mcx + now_half, mcy + now_half, mcx - now_half, mcy + now_half, 1.5, 6.0, 4.0, C_MUTED);
    draw_dashed_line(list, mcx - now_half, mcy + now_half, mcx - now_half, mcy - now_half, 1.5, 6.0, 4.0, C_MUTED);

    // AFTER square
    let after_half = (after_p.tree.core_radius_m as f32 + 4.5) * mscale;
    let acol = if after_p.trees_inside_base_risk { C_FATAL } else { C_ACCENT };
    list.fill_rect(mcx - after_half, mcy - after_half, after_half * 2.0, after_half * 2.0, acol.with_alpha(0.14));
    draw_rect_outline(list, mcx - after_half, mcy - after_half, after_half * 2.0, after_half * 2.0, 2.0, acol);

    // Base footprint (4x3 foundations in center)
    list.fill_rect(mcx - 14.0, mcy - 10.0, 28.0, 20.0, Color::rgba(0.82, 0.87, 0.92, 0.95));

    // Sample trees & rocks around base showing newly regrowing vs still blocked
    let sample_nodes: &[(f32, f32, bool)] = &[
        (-22.0, -16.0, true), (25.0, -18.0, true), (-20.0, 21.0, true), (24.0, 19.0, true),
        (16.0, -4.0, false), (-28.0, 6.0, false), (4.0, 25.0, false), (-36.0, -28.0, true),
        (38.0, 26.0, true), (-40.0, 22.0, false), (34.0, -30.0, false), (-10.0, -8.0, true),
    ];
    for &(nx, ny, is_tree) in sample_nodes {
        let px_n = mcx + nx * mscale;
        let py_n = mcy + ny * mscale;
        let blocked_after = nx.abs() <= (after_p.tree.core_radius_m as f32 + 4.5) && ny.abs() <= (after_p.tree.core_radius_m as f32 + 4.5);
        let blocked_now = nx.abs() <= (now_p.tree.core_radius_m as f32 + 4.5) && ny.abs() <= (now_p.tree.core_radius_m as f32 + 4.5);
        let col = if blocked_after {
            C_SUBTLE
        } else if blocked_now {
            if is_tree { C_SAFE } else { C_HURT }
        } else {
            C_SAFE.with_alpha(0.45)
        };
        if is_tree {
            list.fill_circle(px_n, py_n, 4.5, 12, col);
        } else {
            list.fill_rect(px_n - 4.0, py_n - 4.0, 8.0, 8.0, col);
        }
    }
    list.draw_styled_text(mx + 10.0, my + 10.0, &format!("NOW: {}", fmt_m(now_p.tree.core_radius_m)), TextStyle::HudShadowed, FontKind::Small, 0.74, C_MUTED, TextAlign::Left, true);
    list.draw_styled_text(mx + 10.0, my + 28.0, &format!("AFTER: {}", fmt_m(after_p.tree.core_radius_m)), TextStyle::UiSemiBold, FontKind::Small, 0.78, acol, TextAlign::Left, true);
    list.draw_styled_text(mx + 10.0, my + mh - 20.0, "Green/Gold = trees & rocks that regrow · Gray = still blocked", TextStyle::HudShadowed, FontKind::Small, 0.72, C_MUTED, TextAlign::Left, true);

    // Side-effect summary
    let note = if after_p.trees_inside_base_risk {
        "Warning: <4.5 m block radius — trees/rocks may grow inside floors."
    } else {
        "Safe yard margin: trees & rocks regrow outside your fence, never inside floors."
    };
    list.draw_styled_text(
        px + 24.0,
        my + mh + 16.0,
        note,
        TextStyle::HudShadowed,
        FontKind::Small,
        0.78,
        if after_p.trees_inside_base_risk { C_FATAL } else { C_SAFE },
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        px + 24.0,
        my + mh + 42.0,
        &format!(
            "Trees: {}-{}  |  Rocks: {}-{}  |  Metal: {}-{}",
            fmt_min(after_p.tree.respawn_min_minutes),
            fmt_min(after_p.tree.respawn_max_minutes),
            fmt_min(after_p.rock.respawn_min_minutes),
            fmt_min(after_p.rock.respawn_max_minutes),
            fmt_min(after_p.metal.respawn_min_minutes),
            fmt_min(after_p.metal.respawn_max_minutes),
        ),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.74,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );

    let btn_y = py + ph - 62.0;
    draw_ark_button(
        list,
        px + 24.0,
        btn_y,
        236.0,
        40.0,
        if m.is_admin { "APPLY LIVE" } else { "ADMIN ONLY" },
        if m.is_admin { ArkBtnState::Hover } else { ArkBtnState::Disabled },
        false,
        0.9,
    );
    draw_ark_button(list, px + 274.0, btn_y, 114.0, 40.0, "UNDO", if m.is_admin { ArkBtnState::Normal } else { ArkBtnState::Disabled }, false, 0.85);
    draw_ark_button(list, px + 402.0, btn_y, 114.0, 40.0, "CLOSE", ArkBtnState::Normal, false, 0.85);
}

// === 3. COMPACT IN-GAME DAY/NIGHT DIAL PREVIEW ===

pub fn draw_day_dial_card(list: &mut DrawList, x: f32, y: f32, now_day: f64, now_night: f64, after_day: f64, after_night: f64) {
    let now_p = day_cycle_profile(1.0, now_day, now_night);
    let after_p = day_cycle_profile(1.0, after_day, after_night);
    draw_ark_panel(list, x, y, 360.0, 148.0, 0.94, true);
    draw_ark_header_centered(list, x + 180.0, y + 26.0, "DAY & NIGHT DIAL", 0.86);
    draw_ark_divider(list, x + 18.0, y + 46.0, 324.0);
    let cx = x + 64.0;
    let cy = y + 96.0;
    list.stroke_circle(cx, cy, 32.0, 6.0, 32, Color::rgba(0.18, 0.24, 0.36, 1.0));
    draw_arc(list, cx, cy, 32.0, 6.0, -std::f32::consts::FRAC_PI_2, -std::f32::consts::FRAC_PI_2 + (after_p.day_fraction as f32) * std::f32::consts::TAU, C_HURT);
    list.draw_styled_text(
        x + 116.0,
        y + 62.0,
        &format!("Day: {} -> {}", fmt_min(now_p.day_minutes), fmt_min(after_p.day_minutes)),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.84,
        C_HURT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + 116.0,
        y + 88.0,
        &format!("Night: {} -> {}", fmt_min(now_p.night_minutes), fmt_min(after_p.night_minutes)),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.84,
        C_ACCENT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + 116.0,
        y + 114.0,
        &format!("Full day: {}", fmt_min(after_p.total_minutes)),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.78,
        C_MUTED,
        TextAlign::Left,
        true,
    );
}
