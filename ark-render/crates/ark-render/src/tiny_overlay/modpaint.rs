//! Painting for the mod download panel, reusing the Tiny panel's painter
//! (surfaces, fonts, palette) so both panels look identical in format.

use super::window::{CYAN, CYAN_DONE, DIM, INK, INK_MUTED, LEFT, LINE, MUTED, Painter, RIGHT, paint_bar, round_rect};
use crate::mod_panel::ModView;
use crate::mod_panel::{MAX_ROWS, STATUS_FAILED, STATUS_READY, overall_captions};

const AMBER: u32 = 0xe8b44a;

/// Panel height in base units for this frame.
pub fn height_units(v: &ModView) -> f32 {
    let rows = v.rows.len().min(MAX_ROWS);
    152.0 + rows as f32 * 22.0
}

pub(super) fn paint_mods(p: &mut Painter, v: &ModView, anim_ms: u64) {
    let w = super::window::BASE_W as f32;
    let h = p.units_h();
    let sc = p.scale;
    p.clear_panel(w, h);
    let (caps, small, body, title) = (p.fonts.caps, p.fonts.small, p.fonts.body, p.fonts.title);

    p.text(caps, "MOD DOWNLOADS  ·  STEAM WORKSHOP", p.rect(28.0, 16.0, 440.0, 38.0), LEFT, CYAN);
    p.text(small, &crate::tiny_overlay::fmt_duration(v.elapsed_s), p.rect(480.0, 16.0, w - 28.0, 38.0), RIGHT, MUTED);
    p.text(title, &v.title, p.rect(28.0, 44.0, w - 28.0, 78.0), LEFT, INK);

    paint_bar(p, 28.0, 86.0, w - 56.0, 14.0, v.frac, v.finished, anim_ms);
    let footer_right_c = if v.stalled { AMBER } else { MUTED };
    let (left, right) = overall_captions(v);
    p.text(body, &left, p.rect(28.0, 106.0, 400.0, 128.0), LEFT, INK);
    p.text(body, &right, p.rect(360.0, 106.0, w - 28.0, 128.0), RIGHT, footer_right_c);

    round_rect(p.surface_mut(), 28.0 * sc, 136.0 * sc, (w - 56.0) * sc, sc, 0.0, LINE, 255);
    let shown = v.rows.len().min(MAX_ROWS);
    for (i, row) in v.rows.iter().take(shown).enumerate() {
        let y = 144.0 + i as f32 * 22.0;
        let (name_c, right_c) = match row.status {
            STATUS_READY => (MUTED, CYAN_DONE),
            STATUS_FAILED => (INK_MUTED, AMBER),
            _ if row.stalled => (INK, AMBER),
            _ => (INK, CYAN),
        };
        p.text(small, &row.title, p.rect(28.0, y, 380.0, y + 20.0), LEFT, name_c);
        p.text(small, &row.status_text(), p.rect(360.0, y, w - 28.0, y + 20.0), RIGHT, right_c);
    }
    if v.rows.len() > shown {
        let y = 144.0 + shown as f32 * 22.0;
        p.text(small, &format!("+{} more", v.rows.len() - shown), p.rect(28.0, y, w - 28.0, y + 20.0), LEFT, DIM);
    }
}
