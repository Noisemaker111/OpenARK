//! Motion: a leaf that curls as it turns, the cover swinging open, and the cast onto the ground.

use super::creature::Look;
use super::paint::{self, GOLD, GOLD_LIGHT, P, mix, rnd, shade};
use super::quill::{self, Hand};
use super::shell::{self, BOTTOM, PAGE_R, SPINE, Side, TOP};
use super::spreads::{self, Ctx};
use super::{BookArt, DESIGN_TABS, Frame, PAGE_H, PAGE_W, book_over, book_under};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, beam_to_fcanvas_tris};
use crate::geom::quad_tris;
use crate::spell_book::glyph_draw::draw_glyph_ground_preview;
use crate::spell_book::{CastAnimation, CastSurface, GlyphDirection, SpellEntry, showcase_five_entries};
use std::f32::consts::PI;

#[derive(Clone, Copy)]
struct Tri {
    v: [(P, Color); 3],
    blend: BlendMode,
}

/// Every solid shape of a list as triangles (textured quads are left out: a leaf in motion shows
/// the page's own drawing).
fn triangles(src: &DrawList) -> Vec<Tri> {
    let mut out = Vec::new();
    let fc = |out: &mut Vec<Tri>, t: &crate::geom::FCanvasUVTri, blend| {
        let c = |v: [f32; 4]| Color::rgba(v[0], v[1], v[2], v[3]);
        out.push(Tri { v: [(t.v0_pos, c(t.v0_color)), (t.v1_pos, c(t.v1_color)), (t.v2_pos, c(t.v2_color))], blend });
    };
    for cmd in &src.cmds {
        match cmd {
            DrawCmd::Triangle { tris, blend, .. } => out.extend(tris.iter().map(|t| Tri { v: t.map(|v| ([v.x, v.y], v.color)), blend: *blend })),
            DrawCmd::Rect { x, y, w, h, color, blend } => {
                for t in quad_tris(*x, *y, *w, *h, 0.0, 0.0, 1.0, 1.0, *color) {
                    fc(&mut out, &t, *blend);
                }
            }
            DrawCmd::Beam { base_x, base_y, top_x, top_y, base_half_w, top_half_w, color, core_alpha, glow_alpha, blend } => {
                for t in beam_to_fcanvas_tris(*base_x, *base_y, *top_x, *top_y, *base_half_w, *top_half_w, *color, *core_alpha, *glow_alpha) {
                    fc(&mut out, &t, *blend);
                }
            }
            DrawCmd::Line { x0, y0, x1, y1, thickness, color, blend } => {
                for t in crate::geom::segment_tris([*x0, *y0], [*x1, *y1], *thickness, *color) {
                    fc(&mut out, &t, *blend);
                }
            }
            _ => {}
        }
    }
    out
}

/// Sutherland-Hodgman against `x >= edge` (`keep_above`) or `x <= edge`.
fn clip_edge(poly: &[(P, Color)], edge: f32, keep_above: bool) -> Vec<(P, Color)> {
    let inside = |p: P| if keep_above { p[0] >= edge } else { p[0] <= edge };
    let mut out = Vec::with_capacity(poly.len() + 1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        if inside(a.0) {
            out.push(a);
        }
        if inside(a.0) != inside(b.0) {
            let t = (edge - a.0[0]) / (b.0[0] - a.0[0]);
            out.push(([edge, a.0[1] + (b.0[1] - a.0[1]) * t], mix(a.1, b.1, t)));
        }
    }
    out
}

fn clip_tri(t: &Tri, lo: f32, hi: f32) -> Vec<(P, Color)> {
    let xs = [t.v[0].0[0], t.v[1].0[0], t.v[2].0[0]];
    let (min, max) = (xs[0].min(xs[1]).min(xs[2]), xs[0].max(xs[1]).max(xs[2]));
    if max < lo || min > hi {
        return Vec::new();
    }
    if min >= lo && max <= hi {
        return t.v.to_vec();
    }
    clip_edge(&clip_edge(&t.v, lo, true), hi, false)
}

/// The part of `src` with `x >= lo`.
fn clipped(dst: &mut DrawList, src: &DrawList, lo: f32) {
    for t in triangles(src) {
        let p = clip_tri(&t, lo, f32::MAX);
        paint::tris(dst, t.blend, (1..p.len().saturating_sub(1)).map(|i| [p[0], p[i], p[i + 1]]));
    }
    dst.cmds.extend(src.cmds.iter().filter(|c| matches!(c, DrawCmd::Text { x, .. } if *x >= lo)).cloned());
}

const STRIPS: usize = 44;

/// Shape of a leaf part-way over: distance from the spine and height above the book, along the leaf.
struct Curl {
    width: f32,
    x: [f32; STRIPS + 1],
    z: [f32; STRIPS + 1],
    phi: [f32; STRIPS + 1],
}

impl Curl {
    fn new(width: f32, theta: f32, bend: f32) -> Self {
        let mut c = Self { width, x: [0.0; STRIPS + 1], z: [0.0; STRIPS + 1], phi: [theta; STRIPS + 1] };
        let du = width / STRIPS as f32;
        for i in 0..=STRIPS {
            let s = i as f32 / STRIPS as f32;
            // The free edge trails the spine.
            c.phi[i] = (theta - bend * theta.sin() * s.powf(1.3)).clamp(0.0, PI);
            if i > 0 {
                let mid = (c.phi[i] + c.phi[i - 1]) * 0.5;
                c.x[i] = c.x[i - 1] + mid.cos() * du;
                c.z[i] = c.z[i - 1] + mid.sin() * du;
            }
        }
        c
    }

    fn sample(&self, a: &[f32; STRIPS + 1], u: f32) -> f32 {
        let f = (u / self.width).clamp(0.0, 1.0) * STRIPS as f32;
        let i = (f as usize).min(STRIPS - 1);
        a[i] + (a[i + 1] - a[i]) * (f - i as f32)
    }

    /// Screen position of the leaf point `u` from the spine at page height `y`.
    fn at(&self, u: f32, y: f32) -> (P, f32) {
        let z = self.sample(&self.z, u);
        let persp = 2100.0 / (2100.0 - z * 0.62);
        let cy = (TOP + BOTTOM) * 0.5;
        ([SPINE + self.sample(&self.x, u) * persp, cy + (y - cy) * persp - z * 0.05], persp)
    }
}

/// Bends `front` (drawn on the right page) and `back` (drawn on the left page) onto one leaf.
fn leaf(list: &mut DrawList, front: &DrawList, back: &DrawList, width: f32, theta: f32, bend: f32) {
    let curl = Curl::new(width, theta, bend);
    // Shadow the leaf throws on the pages under it.
    let tip = curl.at(width, BOTTOM).0[0];
    let lift = theta.sin();
    let reach = tip + if theta < PI * 0.5 { 70.0 * lift } else { -70.0 * lift };
    let dark = Color::rgba(0.08, 0.04, 0.0, 0.42 * lift);
    paint::quad(list, [[SPINE, TOP], [reach, TOP + 16.0], [reach, BOTTOM], [SPINE, BOTTOM]], [dark, dark.with_alpha(0.0), dark.with_alpha(0.0), dark]);

    let faces = [triangles(front), triangles(back)];
    let du = width / STRIPS as f32;
    let mut order: Vec<usize> = (0..STRIPS).collect();
    order.sort_by(|&a, &b| (curl.z[a] + curl.z[a + 1]).total_cmp(&(curl.z[b] + curl.z[b + 1])));
    for i in order {
        let phi = (curl.phi[i] + curl.phi[i + 1]) * 0.5;
        let face = usize::from(phi > PI * 0.5);
        let light = 0.58 + 0.42 * phi.cos().abs();
        let (u0, u1) = (i as f32 * du - 0.3, (i + 1) as f32 * du + 0.3);
        // Content x of this strip on the face that shows.
        let (lo, hi) = if face == 0 { (SPINE + u0, SPINE + u1) } else { (SPINE - u1, SPINE - u0) };
        for t in &faces[face] {
            let p = clip_tri(t, lo, hi);
            if p.len() < 3 {
                continue;
            }
            let warped: Vec<(P, Color)> = p
                .iter()
                .map(|(q, col)| {
                    let u = if face == 0 { q[0] - SPINE } else { SPINE - q[0] };
                    (curl.at(u, q[1]).0, shade(*col, if t.blend == BlendMode::Additive { 1.0 } else { light }))
                })
                .collect();
            paint::tris(list, t.blend, (1..warped.len() - 1).map(|k| [warped[0], warped[k], warped[k + 1]]));
        }
    }
    for (face, src) in [front, back].into_iter().enumerate() {
        for cmd in &src.cmds {
            let DrawCmd::Text { x, y, .. } = cmd else { continue };
            let u = if face == 0 { x - SPINE } else { SPINE - x };
            if !(0.0..=width).contains(&u) {
                continue;
            }
            let phi = curl.sample(&curl.phi, u);
            if usize::from(phi > PI * 0.5) != face {
                continue;
            }
            let (pos, persp) = curl.at(u, *y);
            let k = phi.cos().abs() * persp;
            if k < 0.34 {
                continue;
            }
            let mut c = cmd.clone();
            if let DrawCmd::Text { x, y, scale, .. } = &mut c {
                [*x, *y] = pos;
                *scale *= k;
            }
            list.cmds.push(c);
        }
    }
    // The paper's edge catching the light.
    let edge: Vec<P> = (0..=12).map(|i| curl.at(width, TOP + (BOTTOM - TOP) * i as f32 / 12.0).0).collect();
    paint::stroke(list, &edge, 2.4, Color::hex(0xFFF4D0, 0.85 * lift.max(0.2)));
}

fn page_of(side: Side, f: impl FnOnce(&mut DrawList)) -> DrawList {
    let mut p = DrawList::new(PAGE_W, PAGE_H);
    shell::page(&mut p, side);
    shell::ruled_frame(&mut p, side);
    f(&mut p);
    p
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The spread while a leaf turns from `from`'s pages to `to`'s (`t` 0..1).
pub fn turning_spread(list: &mut DrawList, from: &Ctx, to: &Ctx, t: f32) {
    let risen = (1.0 - t * 5.0).clamp(0.0, 1.0);
    let left_under = page_of(Side::Left, |p| spreads::living_left(p, from, risen));
    let right_under = page_of(Side::Right, |p| spreads::living_right(p, to));
    list.cmds.extend(left_under.cmds);
    list.cmds.extend(right_under.cmds);
    shell::gutter(list);
    let front = page_of(Side::Right, |p| spreads::living_right(p, from));
    let back = page_of(Side::Left, |p| spreads::living_left(p, to, 0.0));
    leaf(list, &front, &back, PAGE_R - SPINE, PI * smooth(t), 1.15);
}

// ---------------------------------------------------------------------------
// The flow clip
// ---------------------------------------------------------------------------

/// The closed front board, drawn where the right half of the book lies.
fn front_board(list: &mut DrawList, rex: &SpellEntry, t: f32) {
    let (x, y, w, h) = (SPINE, 50.0, 774.0, 866.0);
    let outline = paint::round_rect(x, y, w, h, 16.0);
    paint::poly_with(list, &outline, |p| mix(Color::hex(0x6A3A1C, 1.0), Color::hex(0x24110A, 1.0), (p[0] - x) / w * 0.5 + (p[1] - y) / h * 0.6));
    for i in 0..1500u64 {
        let p = [x + 8.0 + rnd(51, i) * (w - 16.0), y + 8.0 + rnd(52, i) * (h - 16.0)];
        let col = if rnd(53, i) > 0.5 { Color::rgba(0.75, 0.47, 0.25, 0.16) } else { Color::rgba(0.04, 0.02, 0.0, 0.32) };
        paint::line(list, p, [p[0] + 1.0 + rnd(54, i) * 3.5, p[1] + rnd(55, i) * 2.0 - 1.0], 1.5, col);
    }
    for (inset, col, wd) in [(20.0, GOLD, 4.0), (32.0, Color::hex(0x160A04, 1.0), 6.0), (44.0, GOLD.with_alpha(0.7), 2.0)] {
        paint::closed(list, &paint::round_rect(x + inset, y + inset, w - inset * 2.0, h - inset * 2.0, 12.0), wd, col);
    }
    // Raised spine bands.
    for i in 0..4 {
        let by = y + 150.0 + i as f32 * 185.0;
        paint::vgrad(list, x, by, 46.0, 22.0, Color::hex(0x8A5028, 1.0), Color::hex(0x2A1408, 1.0));
    }
    let c = [x + w * 0.5 + 8.0, 500.0];
    paint::glow(list, c, 250.0, 250.0, Color::hex(0xFF9A30, 0.45), Color::hex(0xFF9A30, 0.0), BlendMode::Translucent);
    paint::glow(list, c, 186.0, 186.0, Color::hex(0x170802, 1.0), Color::hex(0x2E1406, 1.0), BlendMode::Translucent);
    for r in [190.0, 204.0] {
        paint::closed(list, &paint::arc(c, r, r, 0.0, std::f32::consts::TAU, 72), 3.0, GOLD);
    }
    let ctx = Ctx::new(rex, BookArt::Glyph, t, 0.0);
    spreads::floor_glyph(list, &ctx, c, 164.0, 1.0);
    quill::write(list, c[0] + 4.0, 204.0, "Spell Book", Hand::new(56.0, Color::hex(0x1A0A02, 1.0)).weight(1.2), TextAlign::Center);
    quill::write(list, c[0], 200.0, "Spell Book", Hand::new(56.0, GOLD_LIGHT).weight(1.2), TextAlign::Center);
    paint::lit(list, c[0], 776.0, "248 dinos bound", 24.0, GOLD_LIGHT, TextAlign::Center);
    // Clasp strap on the fore edge.
    paint::poly(list, &paint::round_rect(x + w - 70.0, 470.0, 86.0, 62.0, 10.0), Color::hex(0x2A1408, 1.0));
    paint::glow(list, [x + w - 46.0, 501.0], 19.0, 19.0, Color::hex(0xFFF2C4, 1.0), Color::hex(0x8A5E22, 1.0), BlendMode::Translucent);
}

fn frame_for<'a>(entries: &'a [SpellEntry], page_no: usize, active_slot: Option<u8>) -> Frame<'a> {
    Frame {
        entries,
        tabs: &DESIGN_TABS,
        active_tab: 1,
        search: "",
        stored: 248,
        capacity: 500,
        find_keys: "/  or  Y",
        hints: &shell::DESIGN_HINTS,
        page_no,
        active_slot,
    }
}

/// A resting spread with the living creature `risen` out of its page.
fn resting(entries: &[SpellEntry], who: usize, t: f32, yaw: f32, risen: f32, slot: Option<u8>) -> DrawList {
    let mut book = DrawList::new(PAGE_W, PAGE_H);
    let f = frame_for(entries, 37 + who * 2, slot);
    book_under(&mut book, &f);
    let c = Ctx::new(&entries[who], BookArt::StandIn, t, yaw);
    for side in [Side::Left, Side::Right] {
        shell::page(&mut book, side);
        shell::ruled_frame(&mut book, side);
    }
    spreads::living_left(&mut book, &c, risen);
    spreads::living_right(&mut book, &c);
    book_over(&mut book, &f);
    book
}

fn opening(list: &mut DrawList, entries: &[SpellEntry], t: f32, open: f32) {
    let e = smooth(open);
    let mut scene = DrawList::new(PAGE_W, PAGE_H);
    let c = Ctx::new(&entries[0], BookArt::StandIn, t, 30.0);
    let f = frame_for(entries, 37, None);
    let mut under = DrawList::new(PAGE_W, PAGE_H);
    book_under(&mut under, &f);
    under.cmds.extend(page_of(Side::Right, |p| spreads::living_right(p, &c)).cmds);
    clipped(&mut scene, &under, SPINE - 4.0);
    let mut board = DrawList::new(PAGE_W, PAGE_H);
    front_board(&mut board, &entries[0], t);
    // Inside of the board: leather rim around the first left page.
    let mut inside = DrawList::new(PAGE_W, PAGE_H);
    let mut full = DrawList::new(PAGE_W, PAGE_H);
    shell::cover(&mut full);
    inside.cmds.extend(mirror_keep_left(&full).cmds);
    inside.cmds.extend(page_of(Side::Left, |p| spreads::living_left(p, &c, 0.0)).cmds);
    leaf(&mut scene, &board, &inside, 774.0, PI * e, 0.12);
    paint::place(list, &scene, 1.0, [-387.0 * (1.0 - e), 0.0]);
}

/// The left half of the cover.
fn mirror_keep_left(full: &DrawList) -> DrawList {
    let mut out = DrawList::new(PAGE_W, PAGE_H);
    for t in triangles(full) {
        let p = clip_tri(&t, f32::MIN, SPINE);
        paint::tris(&mut out, t.blend, (1..p.len().saturating_sub(1)).map(|i| [p[0], p[i], p[i + 1]]));
    }
    out
}

/// An evening clearing to cast into.
fn ground(list: &mut DrawList) {
    let horizon = 430.0;
    paint::vgrad(list, 0.0, 0.0, PAGE_W, 260.0, Color::hex(0x101B33, 1.0), Color::hex(0x2E3A58, 1.0));
    paint::vgrad(list, 0.0, 260.0, PAGE_W, horizon - 260.0, Color::hex(0x2E3A58, 1.0), Color::hex(0xB4785A, 1.0));
    for i in 0..90u64 {
        paint::disc(list, [rnd(21, i) * PAGE_W, rnd(22, i) * 250.0], 0.8 + rnd(23, i), Color::rgba(1.0, 0.96, 0.85, 0.25 + rnd(24, i) * 0.5));
    }
    for (base, amp, col) in [(horizon - 60.0, 120.0, 0x3A3650), (horizon - 10.0, 70.0, 0x24263A)] {
        let mut ridge = vec![[0.0, horizon + 4.0]];
        ridge.extend((0..=24).map(|i| [i as f32 * PAGE_W / 24.0, base - rnd(u64::from(col as u32), i) * amp]));
        ridge.push([PAGE_W, horizon + 4.0]);
        paint::poly(list, &ridge, Color::hex(col, 1.0));
    }
    paint::vgrad(list, 0.0, horizon, PAGE_W, PAGE_H - horizon, Color::hex(0x3C3526, 1.0), Color::hex(0x191610, 1.0));
    for i in 0..46u64 {
        let x = rnd(25, i) * PAGE_W;
        if (380.0..1220.0).contains(&x) {
            continue;
        }
        let h = 60.0 + rnd(26, i) * 150.0;
        let y = horizon + 8.0 + rnd(27, i) * 30.0;
        let col = Color::hex(0x10151A, 1.0);
        paint::line(list, [x, y], [x, y - h * 0.3], 7.0, col);
        for k in 0..3 {
            let top = y - h + k as f32 * h * 0.24;
            let half = h * (0.14 + 0.07 * k as f32);
            paint::tri(list, [x, top], [x + half, top + h * 0.36], [x - half, top + h * 0.36], col);
        }
    }
    for i in 0..900u64 {
        let v = rnd(28, i).powi(2);
        let y = horizon + 20.0 + v * (PAGE_H - horizon - 30.0);
        let x = rnd(29, i) * PAGE_W;
        let s = 3.0 + v * 20.0;
        let col = if rnd(30, i) > 0.6 { Color::hex(0x6E6438, 0.8) } else { Color::hex(0x252418, 0.85) };
        for dx in [-0.35, 0.0, 0.4] {
            paint::taper(list, &[[x + dx * s * 0.5, y], [x + dx * s, y - s]], 1.4 + v * 2.4, 0.4, col);
        }
    }
}

fn pill(list: &mut DrawList, cx: f32, cy: f32, text: &str) {
    let w = paint::text_w(text, 22.0) + 56.0;
    paint::poly(list, &paint::round_rect(cx - w * 0.5, cy - 22.0, w, 44.0, 21.0), Color::rgba(0.05, 0.03, 0.02, 0.84));
    paint::closed(list, &paint::round_rect(cx - w * 0.5, cy - 22.0, w, 44.0, 21.0), 1.4, GOLD.with_alpha(0.8));
    paint::lit(list, cx, cy, text, 22.0, Color::hex(0xF6E6C0, 1.0), TextAlign::Center);
}

fn casting(list: &mut DrawList, entries: &[SpellEntry], t: f32) {
    ground(list);
    let rex = &entries[0];
    let spec = rex.glyph_spec();
    let spot = [800.0, 742.0];
    if t < 8.5 {
        let k = smooth((t - 7.2) / 1.0);
        let at = [1150.0 + (spot[0] - 1150.0) * k, 840.0 + (spot[1] - 840.0) * k];
        for i in 0..14 {
            let u = i as f32 / 14.0;
            let p = [800.0 + (at[0] - 800.0) * u, 990.0 + (at[1] - 990.0) * u - (u * PI).sin() * 150.0];
            paint::disc(list, p, 5.0 - u * 2.0, Color::hex(0xFFD070, 0.85));
        }
        let col = spec.primary;
        paint::glow(list, at, 190.0, 66.0, col.with_alpha(0.45), col.with_alpha(0.0), BlendMode::Additive);
        for (r, w) in [(170.0, 4.0), (126.0, 2.0)] {
            paint::closed(list, &paint::arc(at, r, r * 0.34, 0.0, std::f32::consts::TAU, 60), w, GOLD_LIGHT);
        }
        for i in 0..4 {
            let a = i as f32 * PI * 0.5 + t * 1.6;
            paint::line(list, [at[0] + a.cos() * 150.0, at[1] + a.sin() * 51.0], [at[0] + a.cos() * 196.0, at[1] + a.sin() * 67.0], 4.0, GOLD_LIGHT);
        }
        pill(list, 800.0, 930.0, "Aim at open ground  ·  Release to cast Cinderjaw");
        return;
    }
    let p = ((t - 8.5) / 1.5).clamp(0.0, 1.0) * 0.64;
    let anim = CastAnimation { progress: p.max(0.02), time_s: t, slope_pitch_deg: 0.0, slope_roll_deg: 0.0, surface: CastSurface::Ground };
    draw_glyph_ground_preview(list, &spec, GlyphDirection::RunicGrimoire, spot[0], spot[1] - 14.0, 236.0, anim);
    let rise = smooth((t - 9.4) / 1.2);
    if rise > 0.0 {
        let c = Ctx::new(rex, BookArt::StandIn, t, 26.0);
        let foot = [spot[0] + 14.0, spot[1] + 20.0 + (1.0 - rise) * 190.0];
        spreads::portrait(list, &c, foot, 56.0, Look::Ghost { tint: Color::hex(0xFFC056, 1.0), alpha: 1.0 - smooth((t - 10.4) / 0.6) * 0.85, floor_y: foot[1] + 60.0 });
        let solid = smooth((t - 9.9) / 0.9);
        if solid > 0.0 {
            spreads::portrait(list, &c, foot, 56.0, Look::Living { under: mix(spec.primary, GOLD_LIGHT, 0.3), alpha: solid });
        }
        // Flash and dust as it breaks through.
        let flash = (1.0 - ((t - 9.55) / 0.55).abs()).max(0.0);
        paint::glow(list, spot, 620.0, 330.0, Color::hex(0xFFD080, 0.55 * flash), Color::hex(0xFFD080, 0.0), BlendMode::Additive);
        for i in 0..70u64 {
            let a = rnd(31, i) * std::f32::consts::TAU;
            let r = 160.0 + rnd(32, i) * 320.0 * rise;
            let at = [spot[0] + a.cos() * r, spot[1] + 16.0 + a.sin() * r * 0.30 - rnd(33, i) * 90.0 * (1.0 - rise)];
            let s = 14.0 + rnd(34, i) * 34.0;
            paint::glow(list, at, s, s * 0.6, Color::hex(0x8A7050, 0.24 * (1.0 - smooth((t - 10.3) / 1.1))), Color::hex(0x8A7050, 0.0), BlendMode::Translucent);
        }
    }
    if t > 10.4 {
        pill(list, 800.0, 930.0, "Cinderjaw answers");
    }
}

/// One frame of the best design's flow at `t` seconds: open, turn to Sir Waddles, quick-cast
/// Cinderjaw from the ribbon, aim, and the ground breaking open.
pub fn draw_flow_frame(list: &mut DrawList, t: f32) {
    let entries = showcase_five_entries();
    shell::backdrop(list);
    match t {
        t if t < 0.6 => opening(list, &entries, t, 0.0),
        t if t < 1.7 => opening(list, &entries, t, (t - 0.6) / 1.1),
        t if t < 3.7 => {
            let drag = smooth((t - 2.4) / 1.0);
            let yaw = 30.0 + (drag * PI).sin() * 34.0;
            let book = resting(&entries, 0, t, yaw, smooth((t - 1.7) / 0.5), None);
            paint::place(list, &book, 1.0, [0.0, 0.0]);
        }
        t if t < 4.8 => {
            let mut book = DrawList::new(PAGE_W, PAGE_H);
            let f = frame_for(&entries, 39, None);
            book_under(&mut book, &f);
            let from = Ctx::new(&entries[0], BookArt::StandIn, t, 30.0);
            let to = Ctx::new(&entries[1], BookArt::StandIn, t, 30.0);
            turning_spread(&mut book, &from, &to, (t - 3.7) / 1.1);
            shell::ribbons(&mut book, &super::ribbon_slots(&entries), None);
            shell::bookmark(&mut book);
            shell::hint_bar(&mut book, f.hints, 976.0);
            paint::place(list, &book, 1.0, [0.0, 0.0]);
        }
        t if t < 6.2 => {
            let book = resting(&entries, 1, t, 30.0, smooth((t - 4.8) / 0.45), None);
            paint::place(list, &book, 1.0, [0.0, 0.0]);
        }
        t if t < 6.7 => {
            let book = resting(&entries, 1, t, 30.0, 1.0, Some(1));
            paint::place(list, &book, 1.0, [0.0, 0.0]);
            paint::glow(list, [218.0, 920.0], 150.0, 70.0, Color::hex(0xFFC050, 0.55), Color::hex(0xFFC050, 0.0), BlendMode::Additive);
            pill(list, 420.0, 896.0, "1  —  quick cast");
        }
        t if t < 7.2 => {
            ground(list);
            let k = smooth((t - 6.7) / 0.5);
            let book = resting(&entries, 1, t, 30.0, 1.0, Some(1));
            let s = 1.0 - 0.45 * k;
            let start = list.cmds.len();
            paint::place(list, &book, s, [800.0 * (1.0 - s), PAGE_H * (1.0 - s) + 520.0 * k]);
            list.fade_from(start, 1.0 - k);
        }
        t => casting(list, &entries, t),
    }
}
