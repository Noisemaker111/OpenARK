//! The physical book, laid out on a 1600x1000 page: tooled leather cover, brass corners, stacked
//! page block, curved parchment pages with a stitched gutter, index tabs, quick-cast ribbons,
//! dog-ears, the tucked quick-find slip and the small shared pieces written on the pages.

use super::paint::{self, CRIMSON, GOLD, GOLD_LIGHT, INK, INK_SOFT, P, mix, rnd, shade};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawList, TextAlign};

pub const SPINE: f32 = 800.0;
/// Outer x, top and bottom of the two pages.
pub const PAGE_L: f32 = 74.0;
pub const PAGE_R: f32 = 1526.0;
pub const TOP: f32 = 76.0;
pub const BOTTOM: f32 = 868.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// `(outer x, inner x)`.
    fn span(self) -> (f32, f32) {
        match self {
            Self::Left => (PAGE_L, SPINE),
            Self::Right => (PAGE_R, SPINE),
        }
    }
}

/// Page outline height at `s` (0 outer edge, 1 gutter): a soft arch that dips into the crease.
fn curve(s: f32) -> f32 {
    12.0 * s.powi(5) - 7.0 * (std::f32::consts::PI * s.min(0.92)).sin()
}

/// The dimmed world behind the book (preview and clip only; in game the world is there).
pub fn backdrop(list: &mut DrawList) {
    let (w, h) = (list.clip_x, list.clip_y);
    paint::vgrad(list, 0.0, 0.0, w, h, Color::hex(0x0E1418, 1.0), Color::hex(0x17100C, 1.0));
    paint::glow(list, [w * 0.5, h * 0.52], w * 0.62, h * 0.66, Color::hex(0x6A4520, 0.42), Color::hex(0x6A4520, 0.0), BlendMode::Translucent);
}

fn brass_corner(list: &mut DrawList, c: P, sx: f32, sy: f32) {
    let at = |x: f32, y: f32| [c[0] + x * sx, c[1] + y * sy];
    let plate = [at(-4.0, -4.0), at(70.0, -4.0), at(66.0, 9.0), at(38.0, 15.0), at(15.0, 38.0), at(9.0, 66.0), at(-4.0, 70.0)];
    let shadow: Vec<P> = plate.iter().map(|p| [p[0] + 3.0, p[1] + 4.0]).collect();
    paint::poly(list, &shadow, Color::rgba(0.0, 0.0, 0.0, 0.45));
    paint::poly_with(list, &plate, |p| {
        let t = ((p[0] - c[0]) * sx + (p[1] - c[1]) * sy) / 80.0;
        mix(Color::hex(0xF3D588, 1.0), Color::hex(0x7A5320, 1.0), t + 0.12 * ((p[0] - p[1]) * 0.09).sin())
    });
    paint::closed(list, &plate, 1.4, Color::hex(0x3A2408, 0.95));
    paint::stroke(list, &[at(2.0, 58.0), at(2.0, 2.0), at(58.0, 2.0)], 1.2, Color::hex(0xFFF0BE, 0.75));
    for p in [at(10.0, 10.0), at(46.0, 6.0), at(6.0, 46.0)] {
        paint::disc(list, [p[0] + 1.0, p[1] + 1.5], 4.6, Color::hex(0x3A2408, 0.8));
        paint::glow(list, p, 4.2, 4.2, Color::hex(0xFFF2C4, 1.0), Color::hex(0x8A5E22, 1.0), BlendMode::Translucent);
    }
}

/// Leather boards, tooling, page block thickness and corner clasps.
pub fn cover(list: &mut DrawList) {
    let (x, y, w, h) = (26.0, 50.0, 1548.0, 866.0);
    paint::shadow(list, x + 4.0, y + 16.0, w, h, 30.0, 0.75);
    let outline = paint::round_rect(x, y, w, h, 20.0);
    paint::poly_with(list, &outline, |p| {
        let t = (p[0] - x) / w * 0.5 + (p[1] - y) / h * 0.5;
        mix(Color::hex(0x5A3119, 1.0), Color::hex(0x2A150A, 1.0), t)
    });
    for i in 0..2600u64 {
        let p = [x + 6.0 + rnd(41, i) * (w - 12.0), y + 6.0 + rnd(42, i) * (h - 12.0)];
        if p[0] > PAGE_L && p[0] < PAGE_R && p[1] > TOP && p[1] < BOTTOM {
            continue;
        }
        let light = rnd(43, i) > 0.5;
        let col = if light { Color::rgba(0.72, 0.45, 0.24, 0.16) } else { Color::rgba(0.05, 0.02, 0.0, 0.30) };
        paint::line(list, p, [p[0] + 1.0 + rnd(44, i) * 3.0, p[1] + rnd(45, i) * 2.0 - 1.0], 1.4, col);
    }
    paint::closed(list, &outline, 2.0, Color::hex(0x120804, 1.0));
    for (inset, col, wd) in [(7.0, Color::hex(0xD9A84A, 0.85), 1.6), (12.0, Color::hex(0x160A04, 0.8), 2.4), (15.0, Color::hex(0xD9A84A, 0.45), 1.0)] {
        paint::closed(list, &paint::round_rect(x + inset, y + inset, w - inset * 2.0, h - inset * 2.0, 14.0), wd, col);
    }

    // Stacked page block: each leaf edge is its own sliver, stepped toward the outer board.
    for i in (0..9).rev() {
        let k = i as f32;
        let tone = if i % 2 == 0 { Color::hex(0xD9C596, 1.0) } else { Color::hex(0xA88F62, 1.0) };
        let grow = k * 2.6;
        let top = TOP - 3.0 + k * 1.1;
        let height = BOTTOM - TOP + 6.0 + k * 1.3;
        paint::poly(list, &paint::round_rect(PAGE_L - grow - 2.0, top, PAGE_R - PAGE_L + grow * 2.0 + 4.0, height, 9.0), shade(tone, 1.0 - k * 0.035));
    }
    for (cx, cy, sx, sy) in [(x, y, 1.0, 1.0), (x + w, y, -1.0, 1.0), (x, y + h, 1.0, -1.0), (x + w, y + h, -1.0, -1.0)] {
        brass_corner(list, [cx, cy], sx, sy);
    }
}

/// One aged, gently curved leaf of parchment.
pub fn page(list: &mut DrawList, side: Side) {
    let (outer, inner) = side.span();
    let (cols, rows) = (44usize, 24usize);
    let seed = if side == Side::Left { 3 } else { 17 };
    let at = |i: usize, j: usize| {
        let s = i as f32 / cols as f32;
        let v = j as f32 / rows as f32;
        let p = [outer + (inner - outer) * s, TOP + curve(s) + (BOTTOM - TOP) * v];
        let mottle = rnd(seed, (i / 3 * 97 + j / 3) as u64) * 0.5 + rnd(seed, (i * 89 + j + 5000) as u64) * 0.5;
        let mut c = mix(Color::hex(0xEFE0BA, 1.0), Color::hex(0xDFC795, 1.0), mottle);
        let edge = (1.0 - s / 0.10).max(0.0).max((1.0 - v / 0.07).max(0.0)).max((1.0 - (1.0 - v) / 0.09).max(0.0));
        c = mix(c, Color::hex(0x9C7A46, 1.0), edge * edge * 0.62);
        let belly = (-((s - 0.62) * 3.4).powi(2)).exp();
        c = mix(c, Color::hex(0xFFF5D8, 1.0), belly * 0.30);
        let gutter = ((s - 0.80) / 0.20).clamp(0.0, 1.0);
        c = mix(c, Color::hex(0x4A3018, 1.0), gutter.powf(2.1) * 0.82);
        (p, c)
    };
    for i in 0..cols {
        for j in 0..rows {
            let (a, b, c, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
            paint::quad(list, [a.0, b.0, c.0, d.0], [a.1, b.1, c.1, d.1]);
        }
    }
    let (x0, w) = (outer.min(inner), (inner - outer).abs());
    for i in 0..1100u64 {
        let p = [x0 + 6.0 + rnd(seed + 1, i) * (w - 12.0), TOP + 8.0 + rnd(seed + 2, i) * (BOTTOM - TOP - 16.0)];
        let col = if rnd(seed + 3, i) > 0.7 { Color::rgba(1.0, 0.98, 0.9, 0.35) } else { Color::rgba(0.36, 0.22, 0.08, 0.06 + rnd(seed + 4, i) * 0.14) };
        let len = 0.8 + rnd(seed + 5, i).powi(3) * 7.0;
        let a = rnd(seed + 6, i) * 3.2;
        paint::line(list, p, [p[0] + a.cos() * len, p[1] + a.sin() * len * 0.5], 1.0, col);
    }
    for i in 0..6u64 {
        let c = [x0 + 40.0 + rnd(seed + 7, i) * (w - 130.0), TOP + 40.0 + rnd(seed + 8, i) * (BOTTOM - TOP - 80.0)];
        let r = 14.0 + rnd(seed + 9, i) * 46.0;
        paint::glow(list, c, r, r * 0.8, Color::hex(0x9A6A2C, 0.10), Color::hex(0x9A6A2C, 0.0), BlendMode::Translucent);
    }
}

/// Hand-ruled double border inside a page.
pub fn ruled_frame(list: &mut DrawList, side: Side) {
    let (x0, x1) = match side {
        Side::Left => (PAGE_L + 24.0, SPINE - 40.0),
        Side::Right => (SPINE + 40.0, PAGE_R - 24.0),
    };
    let (y0, y1) = (TOP + 16.0, BOTTOM - 22.0);
    for (i, col, w) in [(0.0, INK_SOFT.with_alpha(0.55), 1.6), (5.0, CRIMSON.with_alpha(0.40), 1.0)] {
        paint::closed(list, &[[x0 + i, y0 + i], [x1 - i, y0 + i], [x1 - i, y1 - i], [x0 + i, y1 - i]], w, col);
    }
    for c in [[x0, y0], [x1, y0], [x1, y1], [x0, y1]] {
        paint::poly(list, &[[c[0] - 6.0, c[1]], [c[0], c[1] - 6.0], [c[0] + 6.0, c[1]], [c[0], c[1] + 6.0]], CRIMSON.with_alpha(0.8));
    }
}

/// The crease, its stitching and the silk bookmark that hangs out of the foot of the book.
pub fn gutter(list: &mut DrawList) {
    let (y0, y1) = (TOP + 8.0, BOTTOM + 8.0);
    let deep = Color::hex(0x1C0F06, 0.85);
    paint::hgrad(list, SPINE - 14.0, y0, 14.0, y1 - y0, deep.with_alpha(0.0), deep);
    paint::hgrad(list, SPINE, y0, 14.0, y1 - y0, deep, deep.with_alpha(0.0));
    paint::line(list, [SPINE, y0], [SPINE, y1], 1.6, Color::hex(0x0E0703, 1.0));
    for i in 0..9 {
        let y = TOP + 60.0 + i as f32 * 88.0;
        paint::line(list, [SPINE - 5.0, y], [SPINE + 5.0, y + 20.0], 3.4, Color::hex(0x2A1608, 0.9));
        paint::line(list, [SPINE - 5.5, y - 1.0], [SPINE + 4.5, y + 19.0], 2.0, Color::hex(0xD8BE86, 0.9));
        for p in [[SPINE - 5.5, y - 1.0], [SPINE + 5.0, y + 20.0]] {
            paint::disc(list, p, 2.2, Color::hex(0x160B04, 0.95));
        }
    }
}

pub fn bookmark(list: &mut DrawList) {
    let pts = paint::smooth(&[[SPINE + 3.0, BOTTOM - 4.0], [SPINE + 8.0, BOTTOM + 22.0], [SPINE - 4.0, BOTTOM + 48.0], [SPINE + 6.0, BOTTOM + 92.0]], 8);
    let shadow: Vec<P> = pts.iter().map(|p| [p[0] + 4.0, p[1] + 3.0]).collect();
    paint::taper(list, &shadow, 16.0, 18.0, Color::rgba(0.0, 0.0, 0.0, 0.40));
    paint::taper(list, &pts, 15.0, 17.0, Color::hex(0x8E1B12, 1.0));
    let sheen: Vec<P> = pts.iter().map(|p| [p[0] - 3.0, p[1]]).collect();
    paint::taper(list, &sheen, 3.0, 4.0, Color::hex(0xE0574A, 0.65));
}

/// Vellum index tabs protruding above the pages.
pub fn tabs(list: &mut DrawList, labels: &[(&str, Color)], active: usize) {
    let mut x = 112.0;
    for (i, (label, dye)) in labels.iter().enumerate() {
        let on = i == active;
        let w = paint::text_w(label, 19.0) + 46.0;
        let top = if on { 12.0 } else { 24.0 };
        let shape = [[x, TOP + 10.0], [x, top + 10.0], [x + 10.0, top], [x + w - 10.0, top], [x + w, top + 10.0], [x + w, TOP + 10.0]];
        let shadow: Vec<P> = shape.iter().map(|p| [p[0] + 4.0, p[1] + 2.0]).collect();
        paint::poly(list, &shadow, Color::rgba(0.0, 0.0, 0.0, 0.40));
        let base = if on { Color::hex(0xF2E2BC, 1.0) } else { Color::hex(0xC9B082, 1.0) };
        paint::poly_with(list, &shape, |p| shade(base, 1.0 - 0.20 * ((p[1] - top) / (TOP - top + 10.0)).clamp(0.0, 1.0).powi(2)));
        paint::closed(list, &shape, 1.3, INK_SOFT.with_alpha(0.85));
        paint::poly(list, &[[x + 10.0, top + 4.0], [x + w - 10.0, top + 4.0], [x + w - 10.0, top + 9.0], [x + 10.0, top + 9.0]], *dye);
        paint::bold(list, x + w * 0.5, top + 26.0, label, 19.0, if on { INK } else { INK_SOFT }, TextAlign::Center);
        x += w + 8.0;
    }
}

/// The parchment slip tucked into the top of the book: type to search.
pub fn find_slip(list: &mut DrawList, typed: &str, stored: usize, capacity: usize, hint: &str) {
    let (x, y, w) = (1092.0, 14.0, 416.0);
    let shape = [[x, y + 8.0], [x + w, y], [x + w + 6.0, y + 56.0], [x + 6.0, y + 64.0]];
    let shadow: Vec<P> = shape.iter().map(|p| [p[0] + 5.0, p[1] + 6.0]).collect();
    paint::poly(list, &shadow, Color::rgba(0.0, 0.0, 0.0, 0.42));
    paint::poly_with(list, &shape, |p| mix(Color::hex(0xF7EBC8, 1.0), Color::hex(0xD5BC8A, 1.0), (p[1] - y) / 70.0));
    paint::closed(list, &shape, 1.2, INK_SOFT.with_alpha(0.8));
    // Magnifying glass.
    paint::closed(list, &paint::arc([x + 30.0, y + 31.0], 9.0, 9.0, 0.0, std::f32::consts::TAU, 20), 2.6, INK);
    paint::line(list, [x + 36.0, y + 38.0], [x + 46.0, y + 48.0], 3.4, INK);
    let empty = typed.is_empty();
    paint::ink(list, x + 58.0, y + 25.0, if empty { "Find a dino…" } else { typed }, 20.0, if empty { INK_SOFT } else { INK }, TextAlign::Left);
    paint::ink(list, x + 58.0, y + 48.0, &format!("{stored} of {capacity} stored"), 15.0, INK_SOFT, TextAlign::Left);
    paint::bold(list, x + w - 14.0, y + 34.0, hint, 15.0, CRIMSON, TextAlign::Right);
}

/// Silk quick-cast ribbons hanging from the foot of the book, one per hotbar number.
pub fn ribbons(list: &mut DrawList, slots: &[(u8, String, Color)], active: Option<u8>) {
    for (i, (slot, name, dye)) in slots.iter().enumerate() {
        let col = i as f32;
        let x = if i < 3 { 132.0 + col * 196.0 } else { 876.0 + (col - 3.0) * 196.0 };
        let on = active == Some(*slot);
        let (y0, y1) = (BOTTOM - 4.0, if on { 952.0 } else { 938.0 });
        let shape = [[x, y0], [x + 172.0, y0], [x + 172.0, y1], [x + 154.0, y1 - 11.0], [x + 136.0, y1], [x + 136.0, y1 - 1.0], [x, y1 - 1.0]];
        let shadow: Vec<P> = shape.iter().map(|p| [p[0] + 4.0, p[1] + 5.0]).collect();
        paint::poly(list, &shadow, Color::rgba(0.0, 0.0, 0.0, 0.42));
        paint::poly_with(list, &shape, |p| shade(*dye, 0.55 + 0.55 * ((p[1] - y0) / (y1 - y0)).clamp(0.0, 1.0) + if on { 0.15 } else { 0.0 }));
        paint::line(list, [x + 4.0, y1 - 6.0], [x + 132.0, y1 - 6.0], 1.0, GOLD_LIGHT.with_alpha(0.55));
        let cy = y1 - 26.0;
        paint::disc(list, [x + 21.0, cy], 14.0, GOLD);
        paint::disc(list, [x + 21.0, cy], 11.5, Color::hex(0x2A170A, 1.0));
        paint::lit(list, x + 21.0, cy, &slot.to_string(), 18.0, GOLD_LIGHT, TextAlign::Center);
        paint::lit(list, x + 44.0, cy, name, 18.0, Color::hex(0xFFF4DA, 1.0), TextAlign::Left);
    }
}

/// Curled page corners that turn the leaf.
pub fn dog_ears(list: &mut DrawList, left_no: usize, right_no: usize) {
    for side in [Side::Left, Side::Right] {
        let (outer, _) = side.span();
        let dir = if side == Side::Left { 1.0 } else { -1.0 };
        let corner = [outer, BOTTOM];
        let under = [corner, [outer + dir * 58.0, BOTTOM], [outer, BOTTOM - 52.0]];
        paint::poly(list, &under, Color::hex(0x8A6D40, 1.0));
        let flap = paint::smooth(&[[outer + dir * 58.0, BOTTOM], [outer + dir * 45.0, BOTTOM - 40.0], [outer, BOTTOM - 52.0]], 8);
        let mut shape = flap.clone();
        shape.push([outer + dir * 6.0, BOTTOM - 5.0]);
        let shadow: Vec<P> = shape.iter().map(|p| [p[0] + dir * 6.0, p[1] - 5.0]).collect();
        paint::poly(list, &shadow, Color::rgba(0.15, 0.08, 0.0, 0.22));
        paint::poly_with(list, &shape, |p| mix(Color::hex(0xFBF0D2, 1.0), Color::hex(0xC9AD78, 1.0), (p[0] - outer).abs() / 62.0));
        paint::stroke(list, &flap, 1.4, INK_SOFT.with_alpha(0.7));
        let no = if side == Side::Left { left_no } else { right_no };
        let align = if side == Side::Left { TextAlign::Left } else { TextAlign::Right };
        paint::ink(list, outer + dir * 74.0, BOTTOM - 11.0, &no.to_string(), 16.0, INK_SOFT, align);
    }
}

/// One control hint: keyboard caps, a controller button, then what they do.
pub struct Hint<'a> {
    pub keys: &'a str,
    pub pad: &'a str,
    pub what: &'a str,
}

/// The full control set of the design.
pub const DESIGN_HINTS: [Hint<'static>; 6] = [
    Hint { keys: "← →", pad: "LB RB", what: "Turn page" },
    Hint { keys: "/", pad: "Y", what: "Search" },
    Hint { keys: "Enter", pad: "A", what: "Cast" },
    Hint { keys: "C", pad: "X", what: "Compare" },
    Hint { keys: "1–5", pad: "", what: "Quick cast" },
    Hint { keys: "Esc", pad: "B", what: "Close" },
];

pub fn keycap(list: &mut DrawList, x: f32, cy: f32, label: &str) -> f32 {
    let w = (paint::text_w(label, 15.0) + 16.0).max(26.0);
    paint::poly(list, &paint::round_rect(x, cy - 11.0, w, 24.0, 5.0), Color::hex(0x7A6440, 1.0));
    paint::poly(list, &paint::round_rect(x, cy - 13.0, w, 23.0, 5.0), Color::hex(0xF1E2BC, 1.0));
    paint::bold(list, x + w * 0.5, cy - 1.5, label, 15.0, INK, TextAlign::Center);
    w
}

pub fn padcap(list: &mut DrawList, x: f32, cy: f32, label: &str) -> f32 {
    let col = match label {
        "A" => Color::hex(0x4C9A45, 1.0),
        "B" => Color::hex(0xB0392E, 1.0),
        "X" => Color::hex(0x3A6FB8, 1.0),
        "Y" => Color::hex(0xB98A1E, 1.0),
        _ => Color::hex(0x56504A, 1.0),
    };
    let w = if label.len() > 1 { paint::text_w(label, 14.0) + 18.0 } else { 24.0 };
    paint::poly(list, &paint::round_rect(x, cy - 12.0, w, 24.0, 11.9), col);
    paint::closed(list, &paint::round_rect(x, cy - 12.0, w, 24.0, 11.9), 1.0, Color::rgba(1.0, 1.0, 1.0, 0.45));
    paint::lit(list, x + w * 0.5, cy, label, 14.0, Color::hex(0xFFFFFF, 1.0), TextAlign::Center);
    w
}

pub fn hint_bar(list: &mut DrawList, hints: &[Hint], cy: f32) {
    let width: f32 = hints
        .iter()
        .map(|h| {
            let k = (paint::text_w(h.keys, 15.0) + 16.0).max(26.0);
            let p = if h.pad.is_empty() { 0.0 } else if h.pad.len() > 1 { paint::text_w(h.pad, 14.0) + 24.0 } else { 30.0 };
            k + p + paint::text_w(h.what, 17.0) + 44.0
        })
        .sum::<f32>()
        - 34.0;
    let mut x = 800.0 - width * 0.5;
    paint::poly(list, &paint::round_rect(x - 22.0, cy - 19.0, width + 44.0, 38.0, 18.0), Color::rgba(0.05, 0.03, 0.02, 0.82));
    for h in hints {
        x += keycap(list, x, cy, h.keys) + 6.0;
        if !h.pad.is_empty() {
            x += padcap(list, x, cy, h.pad) + 6.0;
        }
        paint::lit(list, x + 2.0, cy, h.what, 17.0, Color::hex(0xEBDDBC, 1.0), TextAlign::Left);
        x += paint::text_w(h.what, 17.0) + 34.0;
    }
}

/// A hand-drawn divider with a diamond at its heart.
pub fn rule(list: &mut DrawList, x0: f32, x1: f32, y: f32) {
    let mid = (x0 + x1) * 0.5;
    paint::taper(list, &[[mid - 10.0, y], [x0, y]], 2.0, 0.6, INK_SOFT.with_alpha(0.8));
    paint::taper(list, &[[mid + 10.0, y], [x1, y]], 2.0, 0.6, INK_SOFT.with_alpha(0.8));
    paint::poly(list, &[[mid - 6.0, y], [mid, y - 5.0], [mid + 6.0, y], [mid, y + 5.0]], CRIMSON);
}

/// A "how full" bar inked on the page, for health, food and growth.
pub fn gauge(list: &mut DrawList, x: f32, y: f32, w: f32, frac: f32, col: Color) {
    let f = frac.clamp(0.0, 1.0);
    paint::poly(list, &paint::round_rect(x, y, w, 14.0, 6.0), Color::hex(0x6B4A2C, 0.24));
    if f > 0.02 {
        paint::poly_with(list, &paint::round_rect(x, y, w * f, 14.0, 6.0), |p| shade(col, 1.25 - (p[1] - y) / 26.0));
    }
    paint::closed(list, &paint::round_rect(x, y, w, 14.0, 6.0), 1.3, INK.with_alpha(0.85));
    for i in 1..10 {
        let tx = x + w * i as f32 / 10.0;
        paint::line(list, [tx, y + 9.0], [tx, y + 13.0], 1.0, INK.with_alpha(0.45));
    }
}

/// The wax seal you press to cast, with its parchment banner.
pub fn cast_seal(list: &mut DrawList, x: f32, y: f32, w: f32, title: &str, sub: &str, ready: bool) {
    let banner = [[x + 40.0, y + 4.0], [x + w, y + 4.0], [x + w - 18.0, y + 33.0], [x + w, y + 62.0], [x + 40.0, y + 62.0]];
    let shadow: Vec<P> = banner.iter().map(|p| [p[0] + 4.0, p[1] + 5.0]).collect();
    paint::poly(list, &shadow, Color::rgba(0.2, 0.1, 0.0, 0.30));
    let red = if ready { Color::hex(0x8E1F14, 1.0) } else { Color::hex(0x6E6258, 1.0) };
    paint::poly_with(list, &banner, |p| shade(red, 1.25 - (p[1] - y) / 110.0));
    paint::closed(list, &[[x + 46.0, y + 9.0], [x + w - 12.0, y + 9.0], [x + w - 28.0, y + 33.0], [x + w - 12.0, y + 57.0], [x + 46.0, y + 57.0]], 1.0, GOLD_LIGHT.with_alpha(0.7));
    let c = [x + 40.0, y + 33.0];
    let blob: Vec<P> = (0..28)
        .map(|i| {
            let a = i as f32 / 28.0 * std::f32::consts::TAU;
            let r = 39.0 + rnd(61, i) * 6.0;
            [c[0] + a.cos() * r, c[1] + a.sin() * r]
        })
        .collect();
    let under: Vec<P> = blob.iter().map(|p| [p[0] + 3.0, p[1] + 4.0]).collect();
    paint::poly(list, &under, Color::rgba(0.2, 0.06, 0.0, 0.40));
    let wax = if ready { Color::hex(0xB32A1C, 1.0) } else { Color::hex(0x8A7A6C, 1.0) };
    paint::poly_with(list, &blob, |p| shade(wax, 1.15 - ((p[0] - c[0]) + (p[1] - c[1])) / 150.0));
    paint::glow(list, c, 29.0, 29.0, shade(wax, 0.72), shade(wax, 0.95), BlendMode::Translucent);
    paint::closed(list, &paint::arc(c, 29.0, 29.0, 0.0, std::f32::consts::TAU, 30), 2.0, shade(wax, 1.5));
    // Three-toed print pressed into the wax.
    for (dx, a) in [(-11.0, -0.45), (0.0, 0.0), (11.0, 0.45)] {
        let tip = [c[0] + dx * 1.25 + a * 4.0, c[1] - 18.0 + dx.abs() * 0.5];
        paint::taper(list, &[[c[0] + dx * 0.4, c[1] + 2.0], tip], 8.0, 2.0, GOLD_LIGHT);
    }
    paint::disc(list, [c[0], c[1] + 8.0], 8.5, GOLD_LIGHT);
    paint::lit(list, x + 96.0, y + 24.0, title, 25.0, Color::hex(0xFFF2D2, 1.0), TextAlign::Left);
    paint::lit(list, x + 96.0, y + 49.0, sub, 16.0, Color::hex(0xF2CFA0, 1.0), TextAlign::Left);
}
