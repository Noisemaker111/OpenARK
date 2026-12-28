//! The map as an old sheet of paper: ARK's own blank note paper (Rockwell's explorer notes), ink
//! lettering, slips of the same paper for menus, and a wax seal.
//!
//! Plain data in, a `DrawList` out: nothing here knows the game or the map's state.

pub mod held;
pub mod marks;

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::FontKind;
use crate::tex::{ArkUiTex, tex_ref};
use crate::widgets::ArkBtnState;

/// Iron-gall ink, as on ARK's notes.
pub const INK: Color = Color::hex(0x24170D, 1.0);
/// Thinned ink: second lines, things switched off.
pub const INK_SOFT: Color = Color::hex(0x24170D, 0.66);
pub const INK_FAINT: Color = Color::hex(0x24170D, 0.34);
/// Red ink: what is chosen, and what is dangerous.
pub const RED_INK: Color = Color::hex(0x8A1F12, 1.0);
/// Bare paper, for what must stand clear of the drawing under it.
pub const PAPER: Color = Color::hex(0xE2CDA4, 1.0);
/// The paper before its texture has loaded.
const PAPER_FLAT: Color = Color::hex(0xB9A284, 1.0);
const SHADOW: Color = Color::hex(0x000000, 0.34);

/// Size of the note atlas the outlines below are given in.
const ATLAS: f32 = 2048.0;
/// The torn sheet's edge, clockwise from its top left.
const SHEET: [[f32; 2]; 17] = [
    [85.0, 21.0], [700.0, 39.0], [1140.0, 48.0], [1537.0, 67.0], [1545.0, 406.0], [1533.0, 411.0], [1531.0, 545.0], [1517.0, 553.0], [1518.0, 660.0],
    [1529.0, 670.0], [1522.0, 770.0], [1558.0, 800.0], [1534.0, 963.0], [1545.0, 980.0], [1532.0, 1024.0], [1200.0, 1016.0], [54.0, 1000.0],
];
/// The sheet's bounds: left, top, right, bottom.
const SHEET_BOUNDS: [f32; 4] = [54.0, 21.0, 1558.0, 1024.0];
/// Sheet width over height.
pub const SHEET_ASPECT: f32 = (SHEET_BOUNDS[2] - SHEET_BOUNDS[0]) / (SHEET_BOUNDS[3] - SHEET_BOUNDS[1]);
/// A clean part of the sheet, which slips are cut from.
const CLEAN: [f32; 4] = [180.0, 160.0, 1420.0, 900.0];
/// A wax seal's edge.
const SEAL: [[f32; 2]; 14] = [
    [1786.0, 1282.0], [1850.0, 1288.0], [1912.0, 1312.0], [1990.0, 1368.0], [2032.0, 1420.0], [2034.0, 1476.0], [2004.0, 1528.0], [1890.0, 1600.0], [1818.0, 1638.0],
    [1776.0, 1638.0], [1738.0, 1592.0], [1652.0, 1490.0], [1648.0, 1444.0], [1676.0, 1392.0],
];
const SEAL_BOUNDS: [f32; 4] = [1648.0, 1282.0, 2034.0, 1638.0];

/// `[x, y, w, h]`.
pub type Rect = [f32; 4];

/// A shape of the atlas laid over `rect`, as a fan around its middle.
fn cut(shape: &[[f32; 2]], bounds: [f32; 4], [x, y, w, h]: Rect, tint: Color) -> Vec<[TriVert; 3]> {
    let [l, t, r, b] = bounds;
    let at = |p: [f32; 2]| TriVert::new(x + w * (p[0] - l) / (r - l), y + h * (p[1] - t) / (b - t), p[0] / ATLAS, p[1] / ATLAS, tint);
    let middle = at([(l + r) * 0.5, (t + b) * 0.5]);
    (0..shape.len()).map(|i| [middle, at(shape[i]), at(shape[(i + 1) % shape.len()])]).collect()
}

fn tris(list: &mut DrawList, tex: TextureRef, blend: BlendMode, tris: Vec<[TriVert; 3]>) {
    list.cmds.push(DrawCmd::Triangle { tex, blend, tris });
}

const PAPER_TINT: Color = Color::rgba(1.0, 0.97, 0.90, 1.0);

/// What is added to the note's texture, which is painted for a dark room.
fn paper_lift(alpha: f32) -> Color {
    Color::rgba(0.36 * alpha, 0.32 * alpha, 0.24 * alpha, 1.0)
}

/// Paper in one shape: its shadow on what is behind it, a flat ground, then ARK's own texture, lifted a little.
fn paper(list: &mut DrawList, shape: &[[f32; 2]], bounds: [f32; 4], rect: Rect, alpha: f32) {
    let [x, y, w, h] = rect;
    for (grow, a) in [(7.0, 0.10), (4.0, 0.14), (1.5, 0.22)] {
        tris(list, TextureRef::White, BlendMode::Translucent, cut(shape, bounds, [x - grow + 2.0, y - grow + 4.0, w + grow * 2.0, h + grow * 2.0], SHADOW.with_alpha(a * alpha)));
    }
    let tex = tex_ref(ArkUiTex::RockwellNote);
    tris(list, TextureRef::White, BlendMode::Translucent, cut(shape, bounds, rect, PAPER_FLAT.with_alpha(alpha)));
    tris(list, tex, BlendMode::Translucent, cut(shape, bounds, rect, PAPER_TINT.with_alpha(alpha)));
    tris(list, tex, BlendMode::Additive, cut(shape, bounds, rect, paper_lift(alpha)));
}

/// The whole torn sheet.
pub fn sheet(list: &mut DrawList, rect: Rect) {
    paper(list, &SHEET, SHEET_BOUNDS, rect, 1.0);
}

/// Where a plain rectangle may sit on `sheet` without hanging over its torn edge.
pub fn inside([x, y, w, h]: Rect) -> Rect {
    [x + w * 0.030, y + h * 0.052, w * 0.930, h * 0.905]
}

/// A slip torn off the same paper: menus, cards and drawers.
pub fn slip(list: &mut DrawList, rect: Rect, alpha: f32) {
    let [x, y, w, h] = rect;
    // Cut at the sheet's own scale, from a place that depends on where the slip lies.
    let (cw, ch) = ((w * 1.1).min(CLEAN[2] - CLEAN[0]), (h * 1.1).min(CLEAN[3] - CLEAN[1]));
    let free = |room: f32, at: f32| (at * 0.37).rem_euclid(room.max(1.0));
    let (l, t) = (CLEAN[0] + free(CLEAN[2] - CLEAN[0] - cw, x), CLEAN[1] + free(CLEAN[3] - CLEAN[1] - ch, y));
    let bounds = [l, t, l + cw, t + ch];
    paper(list, &torn(bounds), bounds, rect, alpha);
    let edge = INK.with_alpha(0.30 * alpha);
    list.stroke_rect(x + 3.0, y + 3.0, w - 6.0, h - 6.0, 1.0, edge);
}

/// A rectangle's edge with small tears.
fn torn([l, t, r, b]: [f32; 4]) -> Vec<[f32; 2]> {
    const STEP: f32 = 34.0;
    let mut out = Vec::new();
    let mut walk = |from: [f32; 2], to: [f32; 2], inward: [f32; 2]| {
        let n = (((to[0] - from[0]).hypot(to[1] - from[1]) / STEP) as usize).max(2);
        for i in 0..n {
            let k = i as f32 / n as f32;
            let p = [from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k];
            let bite = noise(p[0] * 1.7 + p[1] * 3.1) * 2.4;
            out.push([p[0] + inward[0] * bite, p[1] + inward[1] * bite]);
        }
    };
    walk([l, t], [r, t], [0.0, 1.0]);
    walk([r, t], [r, b], [-1.0, 0.0]);
    walk([r, b], [l, b], [0.0, -1.0]);
    walk([l, b], [l, t], [1.0, 0.0]);
    out
}

/// 0..1, the same for the same number.
fn noise(v: f32) -> f32 {
    let s = (v * 12.9898).sin() * 43_758.547;
    s - s.floor()
}

/// A round piece of the paper, for a round minimap.
pub fn disc(list: &mut DrawList, cx: f32, cy: f32, r: f32, alpha: f32) {
    list.fill_circle(cx + 1.5, cy + 3.0, r + 4.0, 48, SHADOW.with_alpha(0.22 * alpha));
    list.fill_circle(cx, cy, r, 64, PAPER_FLAT.with_alpha(alpha));
    let (u, v) = ((CLEAN[0] + CLEAN[2]) * 0.5 / ATLAS, (CLEAN[1] + CLEAN[3]) * 0.5 / ATLAS);
    let half = (r * 1.1).min(360.0) / ATLAS;
    for (tint, blend) in [(PAPER_TINT.with_alpha(alpha), BlendMode::Translucent), (paper_lift(alpha), BlendMode::Additive)] {
        list.cmds.push(DrawCmd::TexturedQuad {
            x: cx - r,
            y: cy - r,
            w: r * 2.0,
            h: r * 2.0,
            u_center: u,
            v_center: v,
            uv_half_w: half,
            uv_half_h: half,
            rot_rad: 0.0,
            circular: true,
            tint,
            tex: tex_ref(ArkUiTex::RockwellNote),
            blend,
        });
    }
}

/// A red wax seal filling `rect`.
pub fn seal(list: &mut DrawList, rect: Rect, lit: bool) {
    let [x, y, w, h] = rect;
    tris(list, TextureRef::White, BlendMode::Translucent, cut(&SEAL, SEAL_BOUNDS, [x + 1.0, y + 2.0, w, h], SHADOW));
    tris(list, TextureRef::White, BlendMode::Translucent, cut(&SEAL, SEAL_BOUNDS, rect, Color::hex(0x5A0A08, 1.0)));
    let tex = tex_ref(ArkUiTex::RockwellNote);
    tris(list, tex, BlendMode::Translucent, cut(&SEAL, SEAL_BOUNDS, rect, Color::rgba(1.0, 1.0, 1.0, 1.0)));
    let lift = if lit { 0.95 } else { 0.35 };
    tris(list, tex, BlendMode::Additive, cut(&SEAL, SEAL_BOUNDS, rect, Color::rgba(lift, lift, lift, 1.0)));
}

/// The map picture multiplied onto the paper under it, so it reads as ink and wash.
/// `centre` and `half` are in the picture's 0..1 space.
pub fn wash(list: &mut DrawList, [x, y, w, h]: Rect, centre: [f32; 2], half: [f32; 2], rot_rad: f32, circular: bool, tex: TextureRef) {
    list.cmds.push(DrawCmd::TexturedQuad {
        x,
        y,
        w,
        h,
        u_center: centre[0],
        v_center: centre[1],
        uv_half_w: half[0],
        uv_half_h: half[1],
        rot_rad,
        circular,
        tint: Color::rgba(1.0, 1.0, 1.0, 1.0),
        tex,
        blend: BlendMode::Multiply,
    });
}

/// Lettering in ink: no drop shadow, which turns to mud on paper. `y` is the line's middle.
#[allow(clippy::too_many_arguments)]
pub fn letter(list: &mut DrawList, x: f32, y: f32, text: &str, style: TextStyle, scale: f32, ink: Color, align: TextAlign) {
    if text.is_empty() || ink.a <= 0.001 {
        return;
    }
    let font = if style == TextStyle::HeaderGoBold { FontKind::Normal } else { FontKind::Small };
    list.cmds.push(DrawCmd::Text { x, y, text: text.to_string(), font, style, scale, color: ink, align, center_y: true, shadow: false });
}

/// A colour as an ink to write with: dark enough to read on paper, its hue kept.
pub fn dye(c: Color) -> Color {
    let light = c.r * 0.30 + c.g * 0.59 + c.b * 0.11;
    let k = (0.26 / light.max(0.01)).min(1.0);
    Color::rgba(c.r * k, c.g * k, c.b * k, c.a)
}

/// Lettering over the drawing, with bare paper left around it.
#[allow(clippy::too_many_arguments)]
pub fn letter_on_map(list: &mut DrawList, x: f32, y: f32, text: &str, style: TextStyle, scale: f32, ink: Color, align: TextAlign) {
    let halo = PAPER.with_alpha(0.52 * ink.a);
    for (dx, dy) in [(-1.6, 0.0), (1.6, 0.0), (0.0, -1.6), (0.0, 1.6), (-1.1, -1.1), (1.1, -1.1), (-1.1, 1.1), (1.1, 1.1)] {
        letter(list, x + dx, y + dy, text, style, scale, halo, align);
    }
    letter(list, x, y, text, style, scale, ink, align);
}

/// A ruled ink line, pressed harder in the middle.
pub fn rule(list: &mut DrawList, x: f32, y: f32, w: f32) {
    list.fill_rect(x, y, w, 1.0, INK.with_alpha(0.42));
    list.fill_rect(x + w * 0.12, y + 1.0, w * 0.76, 1.0, INK.with_alpha(0.22));
}

/// The double line a drawn map ends in.
pub fn neatline(list: &mut DrawList, [x, y, w, h]: Rect) {
    list.stroke_rect(x - 1.0, y - 1.0, w + 2.0, h + 2.0, 1.4, INK.with_alpha(0.80));
    list.stroke_rect(x - 5.0, y - 5.0, w + 10.0, h + 10.0, 1.0, INK.with_alpha(0.45));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Plain,
    Hover,
    Chosen,
}

impl Word {
    pub fn of(chosen: bool, hover: bool) -> Self {
        if chosen {
            Self::Chosen
        } else if hover {
            Self::Hover
        } else {
            Self::Plain
        }
    }
}

/// A word that can be pressed: lettering in a thin ink box, washed when chosen.
pub fn word(list: &mut DrawList, [x, y, w, h]: Rect, label: &str, state: Word, scale: f32) {
    let (wash, edge, ink) = match state {
        Word::Plain => (0.05, 0.38, INK),
        Word::Hover => (0.16, 0.80, INK),
        Word::Chosen => (0.30, 0.90, INK),
    };
    list.fill_rect(x, y, w, h, INK.with_alpha(wash));
    list.stroke_rect(x, y, w, h, 1.0, INK.with_alpha(edge));
    letter(list, x + w * 0.5, y + h * 0.5, label, TextStyle::UiSemiBold, scale, ink, TextAlign::Center);
}

/// A choice in a paper dialog: `danger` is written in red, and one that cannot be taken is faint.
#[allow(clippy::too_many_arguments)]
pub fn button(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, label: &str, state: ArkBtnState, danger: bool, scale: f32) {
    let ink = if danger { RED_INK } else { INK };
    let (wash, edge, strength) = match state {
        ArkBtnState::Normal => (0.05, 0.55, 1.0),
        ArkBtnState::Hover => (0.16, 0.95, 1.0),
        ArkBtnState::Pressed => (0.28, 0.95, 1.0),
        ArkBtnState::Disabled => (0.0, 0.25, 0.42),
    };
    list.fill_rect(x, y, w, h, ink.with_alpha(wash));
    list.stroke_rect(x, y, w, h, 1.0, ink.with_alpha(edge));
    letter(list, x + w * 0.5, y + h * 0.5, label, TextStyle::UiSemiBold, scale, ink.with_alpha(strength), TextAlign::Center);
}

/// The wash behind the line under the cursor.
pub fn row(list: &mut DrawList, [x, y, w, h]: Rect, chosen: bool) {
    list.fill_rect(x, y, w, h, INK.with_alpha(if chosen { 0.20 } else { 0.11 }));
}

/// A box ticked by hand.
pub fn tick(list: &mut DrawList, x: f32, y: f32, side: f32, on: bool) {
    list.stroke_rect(x, y, side, side, 1.0, INK.with_alpha(0.72));
    if on {
        let at = |u: f32, v: f32| [x + side * u, y + side * v];
        list.draw_polyline(&[at(0.18, 0.50), at(0.42, 0.80), at(1.02, -0.06)], 2.0, RED_INK);
    }
}

/// A compass rose of `r` pixels, north up.
pub fn compass(list: &mut DrawList, cx: f32, cy: f32, r: f32) {
    list.stroke_circle(cx, cy, r * 0.70, 1.0, 40, INK.with_alpha(0.55));
    list.stroke_circle(cx, cy, r * 0.62, 1.0, 40, INK.with_alpha(0.35));
    let mut points = Vec::new();
    let mut spike = |turn: f32, len: f32, half: f32| {
        let (s, c) = turn.sin_cos();
        let at = |along: f32, across: f32| [cx + s * along + c * across, cy - c * along + s * across];
        let v = |p: [f32; 2], a: f32| TriVert::new(p[0], p[1], 0.0, 0.0, INK.with_alpha(a));
        // One half of each point is inked, the other left light.
        for (side, a) in [(-1.0, 0.88), (1.0, 0.28)] {
            points.push([v(at(len, 0.0), a), v([cx, cy], a), v(at(half, half * side), a)]);
        }
    };
    let quarter = std::f32::consts::FRAC_PI_2;
    for i in 0..4 {
        spike(quarter * (i as f32 + 0.5), r * 0.60, r * 0.11);
    }
    for i in 0..4 {
        spike(quarter * i as f32, r * if i == 0 { 0.94 } else { 0.82 }, r * 0.14);
    }
    tris(list, TextureRef::White, BlendMode::Translucent, points);
    letter(list, cx, cy - r * 1.14, "N", TextStyle::HeaderGoBold, (r / 44.0).clamp(0.5, 1.0), INK, TextAlign::Center);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(list: &DrawList) -> Vec<TriVert> {
        list.cmds
            .iter()
            .filter_map(|c| if let DrawCmd::Triangle { tex: TextureRef::ArkUi { .. }, tris, .. } = c { Some(tris.iter().flatten().copied()) } else { None })
            .flatten()
            .collect()
    }

    #[test]
    fn the_sheet_fills_its_rectangle_and_stays_on_the_blank_paper_of_the_note() {
        let mut list = DrawList::new(1920.0, 1080.0);
        sheet(&mut list, [100.0, 50.0, 900.0, 600.0]);
        let pts = points(&list);
        let span = |f: fn(&TriVert) -> f32| pts.iter().map(f).fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
        assert_eq!(span(|p| p.x), (100.0, 1000.0));
        assert_eq!(span(|p| p.y), (50.0, 650.0));
        // The dark cloth starts below 0.505 of the atlas and the strip right of 0.775.
        assert!(span(|p| p.u).1 < 0.775 && span(|p| p.v).1 < 0.505);
    }

    #[test]
    fn a_slip_is_cut_from_clean_paper_wherever_it_lies() {
        for rect in [[0.0, 0.0, 60.0, 20.0], [1700.0, 900.0, 240.0, 700.0], [300.0, 200.0, 2000.0, 1500.0]] {
            let mut list = DrawList::new(1920.0, 1080.0);
            slip(&mut list, rect, 1.0);
            for p in points(&list) {
                assert!((CLEAN[0] / ATLAS..=CLEAN[2] / ATLAS + 1e-3).contains(&p.u), "{} from {rect:?}", p.u);
                assert!((CLEAN[1] / ATLAS..=CLEAN[3] / ATLAS + 1e-3).contains(&p.v), "{} from {rect:?}", p.v);
            }
        }
    }

    #[test]
    fn ink_has_no_drop_shadow() {
        let mut list = DrawList::new(800.0, 600.0);
        letter_on_map(&mut list, 10.0, 10.0, "The Maw", TextStyle::UiSemiBold, 0.8, INK, TextAlign::Left);
        assert_eq!(list.cmds.len(), 9);
        assert!(list.cmds.iter().all(|c| matches!(c, DrawCmd::Text { shadow: false, .. })));
    }
}
