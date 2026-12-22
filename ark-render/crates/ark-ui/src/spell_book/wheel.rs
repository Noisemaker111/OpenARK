//! Hold-right-click radial slot picker for Dino Books (pure UI: plain data in, `DrawList` out).
//! Shows the 3, 5, or 7 slots the held book carries right now on a glowing rune ring, with each
//! carried dino's rune, name, level, stage, and Shiny marker. Release picks the hovered slot; Esc cancels.

use super::glyph_draw::draw_glyph_2d;
use super::rune::{DEFAULT_STAGE_LEVELS, stage_for_level};
use super::{GlyphDirection, SpellEntry};
use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::FontKind;
use crate::tex::{ArkUiTex, tex_ref};
use std::f32::consts::{FRAC_PI_2, TAU};

/// Minimum cursor offset from center before a sector highlights (prevents jitter picking).
pub const WHEEL_DEADZONE_PX: f32 = 34.0;

/// Returns the slot index (`0..capacity`) under cursor offset `(dx, dy)` from screen center.
pub fn slot_wheel_hover(dx: f32, dy: f32, capacity: usize) -> Option<usize> {
    if capacity == 0 {
        return None;
    }
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist < WHEEL_DEADZONE_PX {
        return None;
    }
    // Slot 0 sits at the top (-90 deg) and sweeps clockwise.
    let mut ang = dy.atan2(dx) + FRAC_PI_2;
    if ang < 0.0 {
        ang += TAU;
    }
    let step = TAU / capacity as f32;
    let idx = ((ang + step * 0.5) / step).floor() as usize % capacity;
    Some(idx)
}

fn tier_name(tier: u8) -> &'static str {
    match tier {
        2 => "Fabricator Book",
        3 => "Tek Book",
        _ => "Metal Book",
    }
}

fn ring_stroke(list: &mut DrawList, cx: f32, cy: f32, r: f32, thick: f32, segs: usize, a0: f32, a1: f32, col: Color, blend: BlendMode) {
    let mut tris = Vec::with_capacity(segs * 2);
    let h = thick * 0.5;
    for i in 0..segs {
        let t0 = a0 + (a1 - a0) * (i as f32 / segs as f32);
        let t1 = a0 + (a1 - a0) * ((i + 1) as f32 / segs as f32);
        let (s0, c0) = t0.sin_cos();
        let (s1, c1) = t1.sin_cos();
        let i0 = TriVert::new(cx + c0 * (r - h), cy + s0 * (r - h), 0.5, 0.5, col);
        let o0 = TriVert::new(cx + c0 * (r + h), cy + s0 * (r + h), 0.5, 0.5, col);
        let i1 = TriVert::new(cx + c1 * (r - h), cy + s1 * (r - h), 0.5, 0.5, col);
        let o1 = TriVert::new(cx + c1 * (r + h), cy + s1 * (r + h), 0.5, 0.5, col);
        tris.push([i0, o0, o1]);
        tris.push([i0, o1, i1]);
    }
    list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend, tris });
}

fn line_seg(list: &mut DrawList, p0: [f32; 2], p1: [f32; 2], thick: f32, col: Color, blend: BlendMode) {
    let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
    let len = dx.hypot(dy).max(1e-4);
    let (nx, ny) = (-dy / len * thick * 0.5, dx / len * thick * 0.5);
    let a = TriVert::new(p0[0] + nx, p0[1] + ny, 0.5, 0.5, col);
    let b = TriVert::new(p0[0] - nx, p0[1] - ny, 0.5, 0.5, col);
    let c = TriVert::new(p1[0] - nx, p1[1] - ny, 0.5, 0.5, col);
    let d = TriVert::new(p1[0] + nx, p1[1] + ny, 0.5, 0.5, col);
    list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend, tris: vec![[a, b, c], [a, c, d]] });
}

/// Draws plain text centered with NO background box (used for `"Clear a slot in your dino book"`
/// and discovery progress cues requested without dark cards).
pub fn draw_hud_notice(list: &mut DrawList, text: &str, y_frac: f32, color: Color) {
    if text.trim().is_empty() {
        return;
    }
    let k = (list.clip_x / 1920.0).min(list.clip_y / 1080.0).max(0.5);
    let scale = 24.0 * k / (30.0 * TextStyle::HudShadowed.ue4_font_scalar());
    list.cmds.push(DrawCmd::Text {
        x: list.clip_x * 0.5,
        y: list.clip_y * y_frac,
        text: text.to_string(),
        font: FontKind::Big,
        style: TextStyle::HudShadowed,
        scale,
        color,
        align: TextAlign::Center,
        center_y: true,
        shadow: true,
    });
}

/// Draws the radial slot selector for the held Dino Book around the screen center.
pub fn draw_slot_wheel(
    list: &mut DrawList,
    carried: &[&SpellEntry],
    selected_id: u64,
    hovered: Option<usize>,
    book_tier: u8,
    max_capacity: usize,
    anim_time_s: f32,
) {
    let cap = max_capacity.clamp(1, 7);
    let k = (list.clip_x / 1920.0).min(list.clip_y / 1080.0).max(0.5);
    let (cx, cy) = (list.clip_x * 0.5, list.clip_y * 0.5);
    let ring_r = 268.0 * k;
    let hub_r = 112.0 * k;
    let card_w = 236.0 * k;
    let card_h = 104.0 * k;

    // Gentle vignette & carved rune guide ring tying every slot together.
    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::rgba(0.0, 0.0, 0.0, 0.34));
    ring_stroke(list, cx, cy, ring_r, 3.0 * k, 72, 0.0, TAU, Color::rgba(0.45, 0.85, 0.98, 0.28), BlendMode::Translucent);
    ring_stroke(list, cx, cy, hub_r, 2.0 * k, 48, 0.0, TAU, Color::rgba(0.95, 0.78, 0.42, 0.38), BlendMode::Translucent);

    // Inner hub glow disc + active sector highlight wedge.
    if let Some(h) = hovered.filter(|&i| i < cap) {
        let step = TAU / cap as f32;
        let a0 = -FRAC_PI_2 + h as f32 * step - step * 0.46;
        let a1 = a0 + step * 0.92;
        ring_stroke(list, cx, cy, ring_r, 12.0 * k, 20, a0, a1, Color::rgba(0.42, 0.92, 1.0, 0.55), BlendMode::Additive);
    }

    // Center hub plate.
    list.draw_nine_slice(cx - 102.0 * k, cy - 38.0 * k, 204.0 * k, 76.0 * k, 6.0 * k, Color::rgba(1.0, 1.0, 1.0, 0.86), tex_ref(ArkUiTex::ToolTipBg));
    list.draw_nine_slice(cx - 102.0 * k, cy - 38.0 * k, 204.0 * k, 76.0 * k, 3.0 * k, Color::rgba(1.0, 1.0, 1.0, 0.75), tex_ref(ArkUiTex::BaseBorderNormal));
    let hub = format!("{}  ({}/{cap})", tier_name(book_tier), carried.len().min(cap));
    let hub_scale = 19.0 * k / (30.0 * TextStyle::UiSemiBold.ue4_font_scalar());
    list.cmds.push(DrawCmd::Text {
        x: cx,
        y: cy - 11.0 * k,
        text: hub,
        font: FontKind::Small,
        style: TextStyle::UiSemiBold,
        scale: hub_scale,
        color: palette::ARK_HEADER_TEXT,
        align: TextAlign::Center,
        center_y: true,
        shadow: true,
    });
    let hint_scale = 15.0 * k / (30.0 * TextStyle::UiSemiBold.ue4_font_scalar());
    list.cmds.push(DrawCmd::Text {
        x: cx,
        y: cy + 15.0 * k,
        text: "Release RMB to equip".into(),
        font: FontKind::Small,
        style: TextStyle::UiSemiBold,
        scale: hint_scale,
        color: Color::hex(0xBCF4FF, 0.92),
        align: TextAlign::Center,
        center_y: true,
        shadow: true,
    });

    // Subtle spokes connecting hub to each slot card.
    for slot in 0..cap {
        let ang = -FRAC_PI_2 + slot as f32 * (TAU / cap as f32);
        let is_hover = hovered == Some(slot);
        let p0 = [cx + ang.cos() * hub_r, cy + ang.sin() * hub_r];
        let p1 = [cx + ang.cos() * (ring_r - card_h * 0.52), cy + ang.sin() * (ring_r - card_h * 0.52)];
        let col = if is_hover { Color::rgba(0.55, 0.95, 1.0, 0.85) } else { Color::rgba(0.85, 0.78, 0.62, 0.28) };
        line_seg(list, p0, p1, (if is_hover { 3.0 } else { 1.5 }) * k, col, BlendMode::Translucent);
    }

    for slot in 0..cap {
        let ang = -FRAC_PI_2 + slot as f32 * (TAU / cap as f32);
        let sx = cx + ang.cos() * ring_r;
        let sy = cy + ang.sin() * ring_r;
        let x = sx - card_w * 0.5;
        let y = sy - card_h * 0.5;
        let is_hover = hovered == Some(slot);
        let entry = carried.get(slot).copied();
        let is_selected = entry.is_some_and(|e| e.spell_id == selected_id);
        let bg_alpha = if is_hover { 0.98 } else if entry.is_some() { 0.92 } else { 0.70 };
        list.draw_nine_slice(x, y, card_w, card_h, 8.0 * k, Color::rgba(1.0, 1.0, 1.0, bg_alpha), tex_ref(ArkUiTex::ToolTipBg));
        let border = if is_hover || is_selected { ArkUiTex::ItemSelectedBox } else { ArkUiTex::BaseBorderNormal };
        list.draw_nine_slice(x, y, card_w, card_h, 4.0 * k, Color::rgba(1.0, 1.0, 1.0, if is_hover { 1.0 } else { 0.88 }), tex_ref(border));

        let title_scale = 20.0 * k / (30.0 * TextStyle::HeaderGoBold.ue4_font_scalar());
        let sub_scale = 15.0 * k / (30.0 * TextStyle::UiSemiBold.ue4_font_scalar());
        if let Some(e) = entry {
            draw_glyph_2d(list, &e.glyph_spec(), GlyphDirection::RunicGrimoire, x + 44.0 * k, sy, 32.0 * k, anim_time_s, false);
            let title = e.display_title();
            list.cmds.push(DrawCmd::Text {
                x: x + 84.0 * k,
                y: sy - 16.0 * k,
                text: title.to_string(),
                font: FontKind::Big,
                style: TextStyle::HeaderGoBold,
                scale: title_scale,
                color: if is_hover { Color::rgba(1.0, 1.0, 1.0, 1.0) } else { palette::ARK_HEADER_TEXT },
                align: TextAlign::Left,
                center_y: true,
                shadow: true,
            });
            let stage = stage_for_level(e.level, DEFAULT_STAGE_LEVELS);
            let active_tag = if is_selected { " · Active" } else { "" };
            let sub = if e.is_shiny {
                format!("Lvl {} · Shiny{active_tag}", e.level)
            } else {
                format!("Lvl {} · S{stage}{active_tag}", e.level)
            };
            list.cmds.push(DrawCmd::Text {
                x: x + 84.0 * k,
                y: sy + 16.0 * k,
                text: sub,
                font: FontKind::Small,
                style: TextStyle::UiSemiBold,
                scale: sub_scale,
                color: if e.is_shiny { Color::hex(0xE8D2FF, 1.0) } else { Color::hex(0xBCF4FF, 1.0) },
                align: TextAlign::Left,
                center_y: true,
                shadow: true,
            });
        } else {
            list.cmds.push(DrawCmd::Text {
                x: sx,
                y: sy,
                text: format!("Empty Slot {}", slot + 1),
                font: FontKind::Small,
                style: TextStyle::UiSemiBold,
                scale: sub_scale,
                color: Color::rgba(0.88, 0.92, 0.95, 0.88),
                align: TextAlign::Center,
                center_y: true,
                shadow: true,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spell_book::sample_entries;

    #[test]
    fn wheel_hover_maps_clockwise_from_top_and_respects_deadzone() {
        assert_eq!(slot_wheel_hover(0.0, 0.0, 5), None);
        assert_eq!(slot_wheel_hover(0.0, -100.0, 5), Some(0));
        assert_eq!(slot_wheel_hover(100.0, -20.0, 5), Some(1));
        assert_eq!(slot_wheel_hover(-100.0, -20.0, 5), Some(4));
    }

    #[test]
    fn wheel_draws_carried_and_empty_slots() {
        let entries = sample_entries();
        let carried: Vec<&SpellEntry> = entries.iter().filter(|e| e.in_book).collect();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_slot_wheel(&mut list, &carried, carried[0].spell_id, Some(1), 2, 5, 1.2);
        let text: String = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join(" ");
        assert!(text.contains("Cinderjaw") && text.contains("Empty Slot 5") && text.contains("Fabricator Book") && text.contains("Active"), "{text}");
    }
}
