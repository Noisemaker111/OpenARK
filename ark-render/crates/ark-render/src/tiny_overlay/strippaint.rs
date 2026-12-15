//! Painting for the single unified top join strip: title + step + clock, the 5-step
//! `Connect › Mods › Game Data › Map › World` stepper with server/map context, progress
//! bar, and one line of real numbers (bytes or assets, disk vs Steam, speed, ETA, or stuck/error).

use ark_contracts::join::fmt_duration;

use super::strip::{StripFrame, Tone};
use super::window::{CYAN, CYAN_DONE, DIM, INK, LEFT, LINE, MUTED, Painter, RIGHT, circle, paint_bar_in, round_rect};

/// Strip size and distance from the game window's top edge, in base units (1080p = 1.0).
pub const STRIP_W: f32 = 680.0;
pub const STRIP_H: f32 = 100.0;
pub const STRIP_TOP: f32 = 24.0;

const ERR: u32 = 0xf2777a;
const ERR_DIM: u32 = 0x8c3a40;
const WARN: u32 = 0xf2b949;
const PAD: f32 = 20.0;
/// Space between one stepper label and the next dot (holds the connector).
const STEP_GAP: f32 = 22.0;

pub(super) fn paint_strip(p: &mut Painter, v: &StripFrame, anim_ms: u64) {
    let (w, sc) = (STRIP_W, p.scale);
    let accent = match v.tone {
        Tone::Normal => CYAN,
        Tone::Done => CYAN_DONE,
        Tone::Stuck => WARN,
        Tone::Failed => ERR,
    };
    p.clear_panel(w, STRIP_H, accent);
    let (head, small, caps, body) = (p.fonts.head, p.fonts.small, p.fonts.caps, p.fonts.body);
    let title_color = match v.tone {
        Tone::Failed => ERR,
        Tone::Stuck => WARN,
        _ => INK,
    };
    let bar_color = match v.tone {
        Tone::Failed => ERR_DIM,
        Tone::Stuck => WARN,
        Tone::Done => CYAN_DONE,
        Tone::Normal => CYAN,
    };

    // Row 1: status dot, player title, step counter and elapsed clock.
    let pulse = if v.finished || v.tone == Tone::Failed {
        0.0
    } else {
        0.5 + 0.5 * ((anim_ms % 1600) as f32 / 1600.0 * std::f32::consts::TAU).sin()
    };
    circle(p.surface_mut(), (PAD + 6.0) * sc, 25.0 * sc, 10.0 * sc, accent, (30.0 + 60.0 * pulse) as u32);
    circle(p.surface_mut(), (PAD + 6.0) * sc, 25.0 * sc, 5.0 * sc, accent, 255);
    p.text(head, &v.title, p.rect(PAD + 20.0, 12.0, w - 180.0, 38.0), LEFT, title_color);

    let clock = match v.stepper {
        Some((idx, labels)) => format!("Step {} of {}  ·  {}", idx + 1, labels.len(), fmt_duration(v.elapsed_s)),
        None => fmt_duration(v.elapsed_s),
    };
    p.text(small, &clock, p.rect(w - 180.0, 12.0, w - PAD, 38.0), RIGHT, MUTED);

    // Row 2: 5-step stepper (when active) or status badge, plus right-aligned server/map context.
    let y = 50.0;
    let mut x = PAD + 2.0;
    if let Some((active, labels)) = v.stepper {
        for (i, label) in labels.iter().enumerate() {
            let done = i < active || (i == active && v.finished);
            let (dot, ink) = match () {
                _ if i == active && v.tone == Tone::Failed => (ERR, ERR),
                _ if i == active && v.tone == Tone::Stuck => (WARN, WARN),
                _ if done => (CYAN_DONE, MUTED),
                _ if i == active => (CYAN, INK),
                _ => (LINE, DIM),
            };
            circle(p.surface_mut(), (x + 4.0) * sc, y * sc, 4.0 * sc, dot, 255);
            if i > active {
                circle(p.surface_mut(), (x + 4.0) * sc, y * sc, 2.5 * sc, super::window::BG, 255);
            }
            let up = label.to_uppercase();
            let lw = p.text_width(caps, &up).ceil();
            p.text(caps, &up, p.rect(x + 12.0, y - 9.0, x + 14.0 + lw, y + 9.0), LEFT, ink);
            x += 12.0 + lw + STEP_GAP;
            if i + 1 < labels.len() {
                let c = if i < active { CYAN_DONE } else { LINE };
                round_rect(
                    p.surface_mut(),
                    (x - STEP_GAP + 6.0) * sc,
                    (y - 0.5) * sc,
                    (STEP_GAP - 12.0) * sc,
                    sc,
                    0.0,
                    c,
                    255,
                );
            }
        }
    } else {
        let badge = match v.tone {
            Tone::Failed => "JOIN FAILED",
            Tone::Stuck => "STALLED",
            _ => "OPENARK",
        };
        let lw = p.text_width(caps, badge).ceil();
        p.text(caps, badge, p.rect(x, y - 9.0, x + lw + 4.0, y + 9.0), LEFT, accent);
        x += lw + 16.0;
    }
    if x + 12.0 < w - PAD {
        p.text(small, &v.context, p.rect(x + 6.0, y - 10.0, w - PAD, y + 10.0), RIGHT, DIM);
    }

    // Row 3: progress bar.
    let bar = (PAD, 64.0, w - 2.0 * PAD, 8.0);
    let solid = v.finished || v.tone == Tone::Failed;
    paint_bar_in(p, bar, v.fraction, solid, anim_ms, bar_color);

    // Row 4: dynamic split between left and right captions so neither clips when the other is short.
    let left_color = if v.tone == Tone::Stuck { WARN } else { INK };
    let usable = w - 2.0 * PAD;
    let gap = 12.0;
    let lw = p.text_width(body, &v.left_caption).ceil();
    let rw = p.text_width(small, &v.right_caption).ceil();
    let (left_max, right_min) = if v.right_caption.is_empty() {
        (w - PAD, w - PAD)
    } else if lw + gap + rw <= usable {
        (PAD + lw + 4.0, w - PAD - rw - 4.0)
    } else {
        // Both are long: give left at least 48% and right at most 52% minus gap.
        let right_alloc = rw.min(usable * 0.54);
        let split = (w - PAD - right_alloc - gap).max(PAD + usable * 0.36);
        (split, split + gap)
    };
    p.text(body, &v.left_caption, p.rect(PAD, 76.0, left_max, 96.0), LEFT, left_color);
    if !v.right_caption.is_empty() {
        p.text(small, &v.right_caption, p.rect(right_min, 76.0, w - PAD, 96.0), RIGHT, MUTED);
    }
}
