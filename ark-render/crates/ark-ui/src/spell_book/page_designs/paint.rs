//! Drawing primitives for the book pages: gradient meshes, concave polygons, clean strokes, stars,
//! ink text and whole-list transforms. Everything ends up as `DrawList` triangles, so the game and
//! the preview draw the same thing.

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::FontKind;

pub type P = [f32; 2];

/// Iron-gall ink, faded ink, rubrication red and gold leaf.
pub const INK: Color = Color::hex(0x2E1B0E, 1.0);
pub const INK_SOFT: Color = Color::hex(0x6B4A2C, 1.0);
pub const CRIMSON: Color = Color::hex(0x8E1B12, 1.0);
pub const GOLD: Color = Color::hex(0xC9962F, 1.0);
pub const GOLD_LIGHT: Color = Color::hex(0xF2D684, 1.0);
pub const PARCHMENT: Color = Color::hex(0xEAD9B2, 1.0);
pub const LEAF_GREEN: Color = Color::hex(0x41602A, 1.0);

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::rgba(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t, a.a + (b.a - a.a) * t)
}

/// Multiplies the colour channels, leaving alpha.
pub fn shade(c: Color, k: f32) -> Color {
    Color::rgba((c.r * k).clamp(0.0, 1.0), (c.g * k).clamp(0.0, 1.0), (c.b * k).clamp(0.0, 1.0), c.a)
}

/// Deterministic noise in `0..1`.
pub fn rnd(seed: u64, i: u64) -> f32 {
    let mut h = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 31;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 29;
    (h >> 40) as f32 / 16_777_215.0
}

/// Appends triangles, extending the last command when it shares the blend mode.
pub fn tris(list: &mut DrawList, blend: BlendMode, src: impl IntoIterator<Item = [(P, Color); 3]>) {
    let conv = src.into_iter().map(|t| t.map(|(p, c)| TriVert::new(p[0], p[1], 0.0, 0.0, c)));
    if let Some(DrawCmd::Triangle { tex: TextureRef::White, blend: b, tris }) = list.cmds.last_mut()
        && *b == blend
    {
        tris.extend(conv);
        return;
    }
    let v: Vec<[TriVert; 3]> = conv.collect();
    if !v.is_empty() {
        list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend, tris: v });
    }
}

pub fn tri(list: &mut DrawList, a: P, b: P, c: P, col: Color) {
    tris(list, BlendMode::Translucent, [[(a, col), (b, col), (c, col)]]);
}

/// A four-corner gradient, corners in order around the shape.
pub fn quad(list: &mut DrawList, p: [P; 4], c: [Color; 4]) {
    tris(list, BlendMode::Translucent, [[(p[0], c[0]), (p[1], c[1]), (p[2], c[2])], [(p[0], c[0]), (p[2], c[2]), (p[3], c[3])]]);
}

pub fn vgrad(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, top: Color, bottom: Color) {
    quad(list, [[x, y], [x + w, y], [x + w, y + h], [x, y + h]], [top, top, bottom, bottom]);
}

pub fn hgrad(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, left: Color, right: Color) {
    quad(list, [[x, y], [x + w, y], [x + w, y + h], [x, y + h]], [left, right, right, left]);
}

/// Elliptical radial gradient.
pub fn glow(list: &mut DrawList, c: P, rx: f32, ry: f32, inner: Color, outer: Color, blend: BlendMode) {
    let segs = ((rx.max(ry) / 6.0) as usize).clamp(14, 48);
    let at = |i: usize| {
        let a = i as f32 / segs as f32 * std::f32::consts::TAU;
        [c[0] + a.cos() * rx, c[1] + a.sin() * ry]
    };
    tris(list, blend, (0..segs).map(|i| [(c, inner), (at(i), outer), (at(i + 1), outer)]));
}

pub fn disc(list: &mut DrawList, c: P, r: f32, col: Color) {
    glow(list, c, r, r, col, col, BlendMode::Translucent);
}

fn cross(o: P, a: P, b: P) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Ear-clipping triangulation of a simple (possibly concave) polygon.
pub fn triangulate(pts: &[P]) -> Vec<[usize; 3]> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let area: f32 = (0..n).map(|i| pts[i][0] * pts[(i + 1) % n][1] - pts[(i + 1) % n][0] * pts[i][1]).sum();
    let mut idx: Vec<usize> = if area >= 0.0 { (0..n).collect() } else { (0..n).rev().collect() };
    let mut out = Vec::with_capacity(n - 2);
    let mut i = 0;
    let mut misses = 0;
    while idx.len() > 3 && misses < idx.len() {
        let m = idx.len();
        let (a, b, c) = (idx[(i + m - 1) % m], idx[i % m], idx[(i + 1) % m]);
        let ear = cross(pts[a], pts[b], pts[c]) > 0.0
            && !idx.iter().any(|&q| {
                q != a && q != b && q != c && cross(pts[a], pts[b], pts[q]) >= 0.0 && cross(pts[b], pts[c], pts[q]) >= 0.0 && cross(pts[c], pts[a], pts[q]) >= 0.0
            });
        if ear {
            out.push([a, b, c]);
            idx.remove(i % m);
            misses = 0;
        } else {
            i += 1;
            misses += 1;
        }
    }
    for k in 1..idx.len().saturating_sub(1) {
        out.push([idx[0], idx[k], idx[k + 1]]);
    }
    out
}

/// Fills a polygon with a colour chosen per vertex.
pub fn poly_with(list: &mut DrawList, pts: &[P], col: impl Fn(P) -> Color) {
    tris(list, BlendMode::Translucent, triangulate(pts).into_iter().map(|t| t.map(|i| (pts[i], col(pts[i])))));
}

pub fn poly(list: &mut DrawList, pts: &[P], col: Color) {
    poly_with(list, pts, |_| col);
}

/// A mitred stroke whose width runs from `w0` to `w1`, so translucent ink never doubles at joints.
pub fn taper(list: &mut DrawList, pts: &[P], w0: f32, w1: f32, col: Color) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let dir = |a: P, b: P| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = (dx * dx + dy * dy).sqrt().max(1e-4);
        [dx / l, dy / l]
    };
    let mut edge = Vec::with_capacity(n);
    for i in 0..n {
        let d0 = dir(pts[i.saturating_sub(1)], pts[i.max(1)]);
        let d1 = dir(pts[i.min(n - 2)], pts[(i + 1).min(n - 1)]);
        let (n0, n1) = ([-d0[1], d0[0]], [-d1[1], d1[0]]);
        let mut m = [n0[0] + n1[0], n0[1] + n1[1]];
        let ml = (m[0] * m[0] + m[1] * m[1]).sqrt();
        m = if ml < 1e-3 { n1 } else { [m[0] / ml, m[1] / ml] };
        let len = 1.0 / (m[0] * n1[0] + m[1] * n1[1]).abs().max(0.45);
        let h = (w0 + (w1 - w0) * i as f32 / (n - 1) as f32) * 0.5 * len;
        edge.push(([pts[i][0] + m[0] * h, pts[i][1] + m[1] * h], [pts[i][0] - m[0] * h, pts[i][1] - m[1] * h]));
    }
    tris(
        list,
        BlendMode::Translucent,
        edge.windows(2).flat_map(|w| [[(w[0].0, col), (w[1].0, col), (w[1].1, col)], [(w[0].0, col), (w[1].1, col), (w[0].1, col)]]),
    );
}

pub fn stroke(list: &mut DrawList, pts: &[P], w: f32, col: Color) {
    taper(list, pts, w, w, col);
}

pub fn closed(list: &mut DrawList, pts: &[P], w: f32, col: Color) {
    let mut v = pts.to_vec();
    v.extend(pts.first().copied());
    stroke(list, &v, w, col);
}

pub fn line(list: &mut DrawList, a: P, b: P, w: f32, col: Color) {
    stroke(list, &[a, b], w, col);
}

pub fn dashed(list: &mut DrawList, a: P, b: P, dash: f32, w: f32, col: Color) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = (dx * dx + dy * dy).sqrt();
    let steps = (l / (dash * 2.0)).floor() as usize;
    for i in 0..=steps {
        let t0 = (i as f32 * dash * 2.0 / l).min(1.0);
        let t1 = ((i as f32 * dash * 2.0 + dash) / l).min(1.0);
        line(list, [a[0] + dx * t0, a[1] + dy * t0], [a[0] + dx * t1, a[1] + dy * t1], w, col);
    }
}

/// Points along an elliptical arc (radians, screen y down).
pub fn arc(c: P, rx: f32, ry: f32, a0: f32, a1: f32, segs: usize) -> Vec<P> {
    (0..=segs)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / segs as f32;
            [c[0] + a.cos() * rx, c[1] + a.sin() * ry]
        })
        .collect()
}

/// Catmull-Rom through `pts`, `sub` steps per span.
pub fn smooth(pts: &[P], sub: usize) -> Vec<P> {
    let n = pts.len();
    if n < 3 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity((n - 1) * sub + 1);
    for i in 0..n - 1 {
        let p = [pts[i.saturating_sub(1)], pts[i], pts[i + 1], pts[(i + 2).min(n - 1)]];
        for s in 0..sub {
            let t = s as f32 / sub as f32;
            let (t2, t3) = (t * t, t * t * t);
            out.push(std::array::from_fn(|k| {
                0.5 * (2.0 * p[1][k] + (p[2][k] - p[0][k]) * t + (2.0 * p[0][k] - 5.0 * p[1][k] + 4.0 * p[2][k] - p[3][k]) * t2 + (3.0 * p[1][k] - p[0][k] - 3.0 * p[2][k] + p[3][k]) * t3)
            }));
        }
    }
    out.push(pts[n - 1]);
    out
}

pub fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<P> {
    use std::f32::consts::{FRAC_PI_2, PI};
    let mut v = arc([x + w - r, y + r], r, r, -FRAC_PI_2, 0.0, 6);
    v.extend(arc([x + w - r, y + h - r], r, r, 0.0, FRAC_PI_2, 6));
    v.extend(arc([x + r, y + h - r], r, r, FRAC_PI_2, PI, 6));
    v.extend(arc([x + r, y + r], r, r, PI, PI + FRAC_PI_2, 6));
    v
}

/// A soft drop shadow built from stacked, growing translucent shapes.
pub fn shadow(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, spread: f32, alpha: f32) {
    for i in 0..5 {
        let g = spread * (i as f32 + 1.0) / 5.0;
        poly(list, &round_rect(x - g, y - g, w + g * 2.0, h + g * 2.0, 8.0 + g), Color::rgba(0.04, 0.02, 0.0, alpha / 5.0));
    }
}

pub fn star(list: &mut DrawList, c: P, r: f32, col: Color) {
    let pts: Vec<P> = (0..10)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let rr = if i % 2 == 0 { r } else { r * 0.44 };
            [c[0] + a.cos() * rr, c[1] + a.sin() * rr]
        })
        .collect();
    poly(list, &pts, col);
}

/// A great stat's mark: a gilded star with an ink rim.
pub fn gold_star(list: &mut DrawList, c: P, r: f32) {
    star(list, c, r + 1.6, INK);
    star(list, c, r, GOLD_LIGHT);
    star(list, c, r * 0.55, GOLD);
}

fn style_scale(style: TextStyle, px: f32) -> f32 {
    px / (30.0 * style.ue4_font_scalar())
}

/// Ink on paper: `px` is the glyph height on a 1600x1000 page, `y` the line's vertical centre.
/// No drop shadow, which would turn dark ink to mud on parchment.
pub fn ink(list: &mut DrawList, x: f32, y: f32, text: &str, px: f32, col: Color, align: TextAlign) {
    ink_styled(list, x, y, text, px, col, align, TextStyle::HudShadowed);
}

pub fn bold(list: &mut DrawList, x: f32, y: f32, text: &str, px: f32, col: Color, align: TextAlign) {
    ink_styled(list, x, y, text, px, col, align, TextStyle::UiSemiBold);
}

fn ink_styled(list: &mut DrawList, x: f32, y: f32, text: &str, px: f32, col: Color, align: TextAlign, style: TextStyle) {
    if text.is_empty() || col.a <= 0.001 {
        return;
    }
    list.cmds.push(DrawCmd::Text { x, y, text: text.to_string(), font: FontKind::Small, style, scale: style_scale(style, px), color: col, align, center_y: true, shadow: false });
}

/// Light text on dark leather, ribbons and wax, where the game's shadow helps.
pub fn lit(list: &mut DrawList, x: f32, y: f32, text: &str, px: f32, col: Color, align: TextAlign) {
    let style = TextStyle::UiSemiBold;
    list.draw_styled_text(x, y, text, style, FontKind::Small, style_scale(style, px), col, align, true);
}

/// Approximate advance of the body face, for placing things after a run of text.
pub fn text_w(text: &str, px: f32) -> f32 {
    text.chars().count() as f32 * px * 0.47
}

/// Appends `src` to `dst` mapped by `p -> p * s + d`, text included.
pub fn place(dst: &mut DrawList, src: &DrawList, s: f32, d: P) {
    let m = |x: f32, y: f32| [x * s + d[0], y * s + d[1]];
    for cmd in &src.cmds {
        let mut c = cmd.clone();
        match &mut c {
            DrawCmd::Rect { x, y, w, h, .. } | DrawCmd::NineSlice { x, y, w, h, .. } | DrawCmd::TexturedQuad { x, y, w, h, .. } => {
                [*x, *y] = m(*x, *y);
                (*w, *h) = (*w * s, *h * s);
            }
            DrawCmd::Line { x0, y0, x1, y1, thickness, .. } => {
                [*x0, *y0] = m(*x0, *y0);
                [*x1, *y1] = m(*x1, *y1);
                *thickness *= s;
            }
            DrawCmd::Triangle { tris, .. } => {
                for v in tris.iter_mut().flatten() {
                    [v.x, v.y] = m(v.x, v.y);
                }
            }
            DrawCmd::Text { x, y, scale, .. } => {
                [*x, *y] = m(*x, *y);
                *scale *= s;
            }
            DrawCmd::Beam { base_x, base_y, top_x, top_y, base_half_w, top_half_w, .. } => {
                [*base_x, *base_y] = m(*base_x, *base_y);
                [*top_x, *top_y] = m(*top_x, *top_y);
                (*base_half_w, *top_half_w) = (*base_half_w * s, *top_half_w * s);
            }
        }
        dst.cmds.push(c);
    }
}

/// Re-inks the triangles of `src` (a glyph) in one colour and blend, offset by `d`: shadows,
/// highlights and burnt-in cores of an embossed seal all come from the same strokes.
pub fn stamp(dst: &mut DrawList, src: &DrawList, d: P, blend: BlendMode, col: impl Fn(Color) -> Color) {
    for cmd in &src.cmds {
        if let DrawCmd::Triangle { tris: t, .. } = cmd {
            tris(dst, blend, t.iter().map(|t| t.map(|v| ([v.x + d[0], v.y + d[1]], col(v.color)))));
        }
    }
}
