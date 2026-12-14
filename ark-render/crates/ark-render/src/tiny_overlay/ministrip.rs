//! The Tiny panel's compact form (Jon, Dec 14 2026: "it should be small and minimal up
//! top"): one slim row at the top edge of the game window with a status dot, what is
//! happening, one short number, and a hairline bar along the bottom. Drawn whenever the world
//! is on screen and for every finished step (`View::compact`), in the top layer.

use super::window::{BG, CYAN, CYAN_DONE, INK, LEFT, MUTED, Painter, RIGHT, circle, paint_bar_in, round_rect};
use super::{View, fmt_mb};

/// Strip size and distance from the game window's top edge, in base units (1080p = 1.0).
pub const MINI_W: f32 = 380.0;
pub const MINI_H: f32 = 34.0;
pub const MINI_TOP: f32 = 10.0;

const PAD: f32 = 14.0;
const BORDER: u32 = 0x2b4d59;

/// The one number on the right: percent of a known size, bytes so far, or `Done`.
pub fn mini_caption(v: &View) -> String {
    let p = &v.progress;
    if v.finished {
        return "Done".to_string();
    }
    match (p.expected, p.frac) {
        (Some(e), Some(f)) if p.done < e => format!("{:.0}%", f * 100.0),
        (Some(_), Some(_)) => "almost done".to_string(),
        _ => fmt_mb(p.done),
    }
}

pub(super) fn paint_mini(p: &mut Painter, v: &View, anim_ms: u64) {
    let (w, h, sc) = (MINI_W, MINI_H, p.scale);
    p.surface_mut().px().fill(0);
    round_rect(p.surface_mut(), 0.0, 0.0, w * sc, h * sc, (h / 2.0) * sc, BORDER, 235);
    round_rect(p.surface_mut(), sc, sc, (w - 2.0) * sc, (h - 2.0) * sc, (h / 2.0 - 1.0) * sc, BG, 225);

    let dot = if v.finished { CYAN_DONE } else { CYAN };
    if !v.finished {
        let pulse = 0.5 + 0.5 * ((anim_ms % 1600) as f32 / 1600.0 * std::f32::consts::TAU).sin();
        circle(p.surface_mut(), (PAD + 4.0) * sc, (h / 2.0 - 1.0) * sc, 8.0 * sc, CYAN, (25.0 + 50.0 * pulse) as u32);
    }
    circle(p.surface_mut(), (PAD + 4.0) * sc, (h / 2.0 - 1.0) * sc, 4.0 * sc, dot, 255);

    let (title_font, small) = (p.fonts.body_bold, p.fonts.small);
    let caption = mini_caption(v);
    let cw = p.text_width(small, &caption).ceil();
    p.text(title_font, &v.title, p.rect(PAD + 16.0, 3.0, w - PAD - cw - 10.0, h - 5.0), LEFT, INK);
    p.text(small, &caption, p.rect(w - PAD - cw - 4.0, 3.0, w - PAD, h - 5.0), RIGHT, MUTED);

    // Hairline progress along the bottom edge, inside the rounded ends.
    let bar = (h / 2.0, h - 6.0, w - h, 2.0);
    paint_bar_in(p, bar, if v.finished { Some(1.0) } else { v.progress.frac }, v.finished, anim_ms, if v.finished { CYAN_DONE } else { CYAN });
}
