//! Painting for the join strip at the top of the game window: title + step + clock, a
//! Connect › Mods › Map › World stepper with server/map, the byte bar, and one line of
//! numbers (MB, disk vs Steam, speed, ETA). Same painter and palette as the Tiny panel.

use super::strip::{STEP_LABELS, StripView, strip_captions, strip_frac};
use super::window::{CYAN, CYAN_DONE, DIM, INK, LEFT, LINE, MUTED, Painter, RIGHT, circle, paint_bar_in, round_rect};
use super::fmt_duration;

/// Strip size and distance from the game window's top edge, in base units (1080p = 1.0).
pub const STRIP_W: f32 = 640.0;
pub const STRIP_H: f32 = 98.0;
pub const STRIP_TOP: f32 = 24.0;

const ERR: u32 = 0xf2777a;
const ERR_DIM: u32 = 0x8c3a40;
const PAD: f32 = 20.0;
/// Space between one stepper label and the next dot (holds the connector).
const STEP_GAP: f32 = 30.0;

pub(super) fn paint_strip(p: &mut Painter, v: &StripView, anim_ms: u64) {
    let (w, sc) = (STRIP_W, p.scale);
    p.clear_panel(w, STRIP_H);
    let (head, small, caps, body) = (p.fonts.head, p.fonts.small, p.fonts.caps, p.fonts.body);
    let accent = if v.failed { ERR } else { CYAN };

    // Row 1: status dot, what is happening, step and clock.
    let pulse = if v.finished || v.failed { 0.0 } else { 0.5 + 0.5 * ((anim_ms % 1600) as f32 / 1600.0 * std::f32::consts::TAU).sin() };
    circle(p.surface_mut(), (PAD + 6.0) * sc, 25.0 * sc, 10.0 * sc, accent, (30.0 + 60.0 * pulse) as u32);
    circle(p.surface_mut(), (PAD + 6.0) * sc, 25.0 * sc, 5.0 * sc, accent, 255);
    p.text(head, &v.title, p.rect(PAD + 20.0, 12.0, w - 170.0, 38.0), LEFT, if v.failed { ERR } else { INK });
    let clock = format!("Step {} of {}  ·  {}", v.step + 1, STEP_LABELS.len(), fmt_duration(v.elapsed_s));
    p.text(small, &clock, p.rect(w - 170.0, 12.0, w - PAD, 38.0), RIGHT, MUTED);

    // Row 2: stepper (dot, label, connector; labels measured so gaps are even), then server and map.
    let y = 50.0;
    let mut x = PAD + 2.0;
    for (i, label) in STEP_LABELS.iter().enumerate() {
        let done = i < v.step || (i == v.step && v.finished);
        let (dot, ink) = match () {
            _ if i == v.step && v.failed => (ERR, ERR),
            _ if done => (CYAN_DONE, MUTED),
            _ if i == v.step => (CYAN, INK),
            _ => (LINE, DIM),
        };
        circle(p.surface_mut(), (x + 4.0) * sc, y * sc, 4.0 * sc, dot, 255);
        if i > v.step {
            circle(p.surface_mut(), (x + 4.0) * sc, y * sc, 2.5 * sc, super::window::BG, 255);
        }
        let label = label.to_uppercase();
        let lw = p.text_width(caps, &label).ceil();
        p.text(caps, &label, p.rect(x + 13.0, y - 9.0, x + 15.0 + lw, y + 9.0), LEFT, ink);
        x += 13.0 + lw + STEP_GAP;
        if i + 1 < STEP_LABELS.len() {
            let c = if i < v.step { CYAN_DONE } else { LINE };
            round_rect(p.surface_mut(), (x - STEP_GAP + 8.0) * sc, (y - 0.5) * sc, (STEP_GAP - 16.0) * sc, sc, 0.0, c, 255);
        }
    }
    p.text(small, &v.context, p.rect(x + 8.0, y - 10.0, w - PAD, y + 10.0), RIGHT, DIM);

    // Bar and the numbers under it.
    let bar = (PAD, 64.0, w - 2.0 * PAD, 8.0);
    paint_bar_in(p, bar, strip_frac(v), v.finished || v.failed, anim_ms, if v.failed { ERR_DIM } else { CYAN });
    let (left, right) = strip_captions(v);
    p.text(body, &left, p.rect(PAD, 75.0, 250.0, 95.0), LEFT, INK);
    p.text(small, &right, p.rect(230.0, 75.0, w - PAD, 95.0), RIGHT, MUTED);
}
