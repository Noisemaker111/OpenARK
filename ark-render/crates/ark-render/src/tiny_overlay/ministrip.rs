//! Compact slim top strip (`InWorld` confirmation, `Main menu ready`, `SpawnCharacterCreation`,
//! or while the 3D world is already on screen). Drawn in the same single layered window.

use super::strip::{StripFrame, Tone};
use super::window::{BG, CYAN, CYAN_DONE, INK, LEFT, MUTED, Painter, RIGHT, circle, paint_bar_in, round_rect};

/// Strip size and distance from the game window's top edge, in base units (1080p = 1.0).
pub const MINI_W: f32 = 420.0;
pub const MINI_H: f32 = 34.0;
pub const MINI_TOP: f32 = 10.0;

const PAD: f32 = 14.0;
const BORDER: u32 = 0x2b4d59;
const WARN: u32 = 0xf2b949;
const ERR: u32 = 0xf2777a;

pub(super) fn paint_mini(p: &mut Painter, v: &StripFrame, anim_ms: u64) {
    let (w, h, sc) = (MINI_W, MINI_H, p.scale);
    p.surface_mut().px().fill(0);
    round_rect(p.surface_mut(), 0.0, 0.0, w * sc, h * sc, (h / 2.0) * sc, BORDER, 235);
    round_rect(p.surface_mut(), sc, sc, (w - 2.0) * sc, (h - 2.0) * sc, (h / 2.0 - 1.0) * sc, BG, 225);

    let dot = match v.tone {
        Tone::Done => CYAN_DONE,
        Tone::Stuck => WARN,
        Tone::Failed => ERR,
        Tone::Normal => CYAN,
    };
    if !v.finished && v.tone != Tone::Failed {
        let pulse = 0.5 + 0.5 * ((anim_ms % 1600) as f32 / 1600.0 * std::f32::consts::TAU).sin();
        circle(p.surface_mut(), (PAD + 4.0) * sc, (h / 2.0 - 1.0) * sc, 8.0 * sc, dot, (25.0 + 50.0 * pulse) as u32);
    }
    circle(p.surface_mut(), (PAD + 4.0) * sc, (h / 2.0 - 1.0) * sc, 4.0 * sc, dot, 255);

    let (title_font, small) = (p.fonts.body_bold, p.fonts.small);
    let cw = p.text_width(small, &v.mini_caption).ceil();
    p.text(title_font, &v.title, p.rect(PAD + 16.0, 3.0, w - PAD - cw - 10.0, h - 5.0), LEFT, INK);
    p.text(small, &v.mini_caption, p.rect(w - PAD - cw - 4.0, 3.0, w - PAD, h - 5.0), RIGHT, MUTED);

    // Hairline progress along the bottom edge, inside the rounded ends.
    let bar = (h / 2.0, h - 6.0, w - h, 2.0);
    let frac = if v.finished || v.tone == Tone::Failed { Some(1.0) } else { v.fraction };
    paint_bar_in(p, bar, frac, v.finished || v.tone == Tone::Failed, anim_ms, dot);
}
