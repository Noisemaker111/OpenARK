//! Lays what was drawn flat on the map's sheet onto the sheet as it is held in the world: seen at an
//! angle, bent by the air while it moves, with the thumbs that hold it on top.

use super::Rect;
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TriVert};
use crate::lower::{Lowered, lower};

/// Screen corners: top left, top right, bottom right, bottom left.
pub type Corners = [[f32; 2]; 4];
/// A thumb on screen: its joints from root to tip and how thick it is at each, `[x, y, radius]`.
pub type ThumbOnScreen = [[f32; 3]; 4];

/// Longest side of a triangle drawn straight across the leaning sheet, pixels.
const STRAIGHT: f32 = 96.0;
/// The same along the outline of a thumb, which the paper follows.
const FINE: f32 = 9.0;
/// Paper this much beneath the skin, in the finest cuts, is left out.
const HIDDEN: f32 = 0.7;
/// How far a thumb's shadow reaches onto the paper, in its own radii.
const SHADE: f32 = 0.9;

/// A thumb and the box its shadow keeps to: left, top, right, bottom.
#[derive(Clone, Debug, PartialEq)]
struct Thumb {
    joints: ThumbOnScreen,
    reach: [f32; 4],
}

impl Thumb {
    fn new(joints: ThumbOnScreen) -> Self {
        let far = 1.0 + SHADE;
        let reach = joints.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, &[x, y, r]| {
            [b[0].min(x - far * r), b[1].min(y - far * r), b[2].max(x + far * r), b[3].max(y + far * r)]
        });
        Self { joints, reach }
    }

    fn reaches(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        let [l, t, r, b] = self.reach;
        x0.min(x1) < r && x0.max(x1) > l && y0.min(y1) < b && y0.max(y1) > t
    }

    /// How far a point is from the thumb's skin, under 0 beneath it, and how thick the thumb is there.
    fn clear(&self, x: f32, y: f32) -> (f32, f32) {
        let ends = self.joints.windows(2).map(|s| {
            let ([ax, ay, ar], [bx, by, br]) = (s[0], s[1]);
            let (dx, dy) = (bx - ax, by - ay);
            let k = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1e-3)).clamp(0.0, 1.0);
            let r = (ar + (br - ar) * k).max(1.0);
            ((x - ax - dx * k).hypot(y - ay - dy * k) - r, r)
        });
        ends.min_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((f32::MAX, 1.0))
    }
}

/// Row-major 3 x 3.
type M3 = [[f32; 3]; 3];

fn through(m: &M3, x: f32, y: f32) -> [f32; 2] {
    let at = |r: usize| m[r][0] * x + m[r][1] * y + m[r][2];
    let w = at(2);
    [at(0) / w, at(1) / w]
}

/// The perspective of a flat sheet: `[0, 1]` across and down it to its corners on screen.
fn perspective([p0, p1, p2, p3]: Corners) -> M3 {
    let d = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
    let (d1, d2) = (d(p1, p2), d(p3, p2));
    let s = [p0[0] - p1[0] + p2[0] - p3[0], p0[1] - p1[1] + p2[1] - p3[1]];
    let det = d1[0] * d2[1] - d2[0] * d1[1];
    let (g, h) = if det.abs() < 1e-6 { (0.0, 0.0) } else { ((s[0] * d2[1] - d2[0] * s[1]) / det, (d1[0] * s[1] - s[0] * d1[1]) / det) };
    let row = |i: usize| [p1[i] - p0[i] + g * p1[i], p3[i] - p0[i] + h * p3[i], p0[i]];
    [row(0), row(1), [g, h, 1.0]]
}

fn inverse(m: &M3) -> Option<M3> {
    let c = |a: usize, b: usize, r: usize, s: usize| m[a][r] * m[b][s] - m[a][s] * m[b][r];
    let det = m[0][0] * c(1, 2, 1, 2) - m[0][1] * c(1, 2, 0, 2) + m[0][2] * c(1, 2, 0, 1);
    (det.abs() > 1e-9).then(|| {
        let k = 1.0 / det;
        [
            [c(1, 2, 1, 2) * k, -c(0, 2, 1, 2) * k, c(0, 1, 1, 2) * k],
            [-c(1, 2, 0, 2) * k, c(0, 2, 0, 2) * k, -c(0, 1, 0, 2) * k],
            [c(1, 2, 0, 1) * k, -c(0, 2, 0, 1) * k, c(0, 1, 0, 1) * k],
        ]
    })
}

/// Where the held sheet is on screen this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    /// The sheet as it was drawn flat.
    flat: Rect,
    screen: [f32; 2],
    onto: M3,
    back: M3,
    /// The sheet set back by its whole bow, while it bends.
    bowed: Option<M3>,
    thumbs: Vec<Thumb>,
}

impl Held {
    /// `None` when the sheet is edge on or out of sight.
    pub fn new(screen: [f32; 2], flat: Rect, corners: Corners, bowed: Option<Corners>, thumbs: Vec<ThumbOnScreen>) -> Option<Self> {
        let onto = perspective(corners);
        let back = inverse(&onto)?;
        let sound = |m: &M3| m.iter().flatten().all(|v| v.is_finite());
        (sound(&onto) && sound(&back)).then(|| Self { screen, flat, onto, back, bowed: bowed.map(perspective).filter(sound), thumbs: thumbs.into_iter().map(Thumb::new).collect() })
    }

    /// From where it was drawn to where it is seen.
    pub fn to_screen(&self, x: f32, y: f32) -> [f32; 2] {
        let [l, t, w, h] = self.flat;
        let (u, v) = ((x - l) / w, (y - t) / h);
        let flat = through(&self.onto, u, v);
        match &self.bowed {
            // Held at its two sides, it hangs back most in the middle.
            Some(m) => {
                let far = through(m, u, v);
                let k = (4.0 * u * (1.0 - u)).max(0.0);
                [flat[0] + (far[0] - flat[0]) * k, flat[1] + (far[1] - flat[1]) * k]
            }
            None => flat,
        }
    }

    /// From a point on screen, such as the cursor, to where on the flat drawing it points.
    pub fn to_paper(&self, x: f32, y: f32) -> [f32; 2] {
        let [l, t, w, h] = self.flat;
        let [u, v] = through(&self.back, x, y);
        [l + u * w, t + v * h]
    }

    /// Moves everything drawn since `start` onto the held sheet.
    pub fn lay(&self, list: &mut DrawList, start: usize) {
        let mut flat = DrawList::new(list.clip_x, list.clip_y);
        flat.cmds = list.cmds.split_off(start);
        for item in lower(&flat, |_| true) {
            match item {
                Lowered::Tris { tex, blend, tris } => {
                    let mut out = Vec::with_capacity(tris.len());
                    for t in &tris {
                        let v = |p: [f32; 2], uv: [f32; 2], c: [f32; 4]| {
                            let [x, y] = self.to_screen(p[0], p[1]);
                            TriVert::new(x, y, uv[0], uv[1], Color::rgba(c[0], c[1], c[2], c[3]))
                        };
                        let whole = [v(t.v0_pos, t.v0_uv, t.v0_color), v(t.v1_pos, t.v1_uv, t.v1_color), v(t.v2_pos, t.v2_uv, t.v2_color)];
                        let flat = [t.v0_pos, t.v1_pos, t.v2_pos];
                        if off_screen(&whole, self.screen) {
                            continue;
                        }
                        self.split(flat, whole, blend, &mut out, 0);
                    }
                    if !out.is_empty() {
                        list.cmds.push(DrawCmd::Triangle { tex, blend, tris: out });
                    }
                }
                Lowered::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                    let at = self.to_screen(x, y);
                    let (right, down) = (self.to_screen(x + 10.0, y), self.to_screen(x, y + 10.0));
                    let (wide, tall) = ((right[0] - at[0]) * 0.1, (down[1] - at[1]) * 0.1);
                    // Letters are only ever upright: on a sheet still lying back they are not there yet.
                    let stands = ((tall / wide.max(1e-3) - 0.55) / 0.3).clamp(0.0, 1.0);
                    if stands > 0.01 && wide > 0.2 {
                        list.cmds.push(DrawCmd::Text {
                            x: at[0],
                            y: at[1],
                            text: text.to_string(),
                            font,
                            style,
                            scale: scale * wide.min(tall.max(wide * 0.8)),
                            color: color.with_alpha(color.a * stands),
                            align,
                            center_y,
                            shadow,
                        });
                    }
                }
            }
        }
    }

    /// Cuts a triangle until each piece may be drawn straight. Whether a side is cut depends on that
    /// side alone, so neighbours stay joined.
    fn split(&self, flat: [[f32; 2]; 3], t: [TriVert; 3], blend: BlendMode, out: &mut Vec<[TriVert; 3]>, depth: u32) {
        if depth > 0 && off_screen(&t, self.screen) {
            return;
        }
        let longest = (0..3)
            .map(|i| (i, self.excess(&t[i], &t[(i + 1) % 3])))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|&(_, over)| over > 1.0 && depth < 24);
        let Some((i, _)) = longest else {
            if !t.iter().all(|v| self.thumbs.iter().any(|thumb| thumb.clear(v.x, v.y).0 < -HIDDEN * FINE)) {
                out.push(t.map(|v| self.under_thumbs(v, blend)));
            }
            return;
        };
        let (a, b, c) = (i, (i + 1) % 3, (i + 2) % 3);
        let middle = [(flat[a][0] + flat[b][0]) * 0.5, (flat[a][1] + flat[b][1]) * 0.5];
        let [x, y] = self.to_screen(middle[0], middle[1]);
        let half = |p: f32, q: f32| (p + q) * 0.5;
        let (ca, cb) = (t[a].color, t[b].color);
        let color = Color::rgba(half(ca.r, cb.r), half(ca.g, cb.g), half(ca.b, cb.b), half(ca.a, cb.a));
        let m = TriVert::new(x, y, half(t[a].u, t[b].u), half(t[a].v, t[b].v), color);
        self.split([flat[a], middle, flat[c]], [t[a], m, t[c]], blend, out, depth + 1);
        self.split([middle, flat[b], flat[c]], [m, t[b], t[c]], blend, out, depth + 1);
    }

    /// How many times too long the side is.
    fn excess(&self, a: &TriVert, b: &TriVert) -> f32 {
        let len = (a.x - b.x).hypot(a.y - b.y);
        let mut most = STRAIGHT;
        if len > FINE {
            for thumb in self.thumbs.iter().filter(|t| t.reaches(a.x, a.y, b.x, b.y)) {
                // Finest where the side may meet the outline, coarser the further it stays from it.
                let (clear, _) = thumb.clear((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
                most = most.min(FINE + 0.8 * (clear.abs() - len * 0.5).max(0.0));
            }
        }
        len / most
    }

    /// Paper under a thumb is not seen, and is darker beside it.
    fn under_thumbs(&self, mut v: TriVert, blend: BlendMode) -> TriVert {
        for t in self.thumbs.iter().filter(|t| t.reaches(v.x, v.y, v.x, v.y)) {
            let (clear, thick) = t.clear(v.x, v.y);
            let clear = clear / thick;
            let shown = ((clear + 0.12) / 0.16).clamp(0.0, 1.0);
            let lit = 1.0 - 0.42 * (1.0 - clear.max(0.0) / SHADE).clamp(0.0, 1.0).powi(2);
            let c = v.color;
            v.color = match blend {
                // Adds or multiplies colour alone, so nothing is what leaves things as they are.
                BlendMode::Additive => Color::rgba(c.r * shown * lit, c.g * shown * lit, c.b * shown * lit, c.a),
                BlendMode::Multiply => Color::rgba(1.0 + (c.r - 1.0) * shown, 1.0 + (c.g - 1.0) * shown, 1.0 + (c.b - 1.0) * shown, c.a),
                _ => Color::rgba(c.r * lit, c.g * lit, c.b * lit, c.a * shown),
            };
        }
        v
    }
}

/// Whether all of a triangle is past one same edge of the screen, with room for how the sheet bends.
fn off_screen(t: &[TriVert; 3], [w, h]: [f32; 2]) -> bool {
    const ROOM: f32 = 160.0;
    t.iter().all(|v| v.x < -ROOM) || t.iter().all(|v| v.x > w + ROOM) || t.iter().all(|v| v.y < -ROOM) || t.iter().all(|v| v.y > h + ROOM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::TextureRef;

    const FLAT: Rect = [200.0, 80.0, 1400.0, 900.0];
    const SEEN: Corners = [[276.0, 107.0], [1644.0, 107.0], [1735.0, 1022.0], [185.0, 1022.0]];

    fn held(thumbs: Vec<ThumbOnScreen>) -> Held {
        Held::new([1920.0, 1080.0], FLAT, SEEN, None, thumbs).unwrap()
    }

    #[test]
    fn a_click_lands_on_what_is_seen_under_it() {
        let h = held(vec![]);
        for (flat, seen) in [([200.0, 80.0], SEEN[0]), ([1600.0, 80.0], SEEN[1]), ([1600.0, 980.0], SEEN[2]), ([200.0, 980.0], SEEN[3])] {
            let s = h.to_screen(flat[0], flat[1]);
            assert!((s[0] - seen[0]).abs() < 0.1 && (s[1] - seen[1]).abs() < 0.1, "{s:?} {seen:?}");
        }
        for p in [[250.0, 100.0], [900.0, 530.0], [1570.0, 940.0], [20.0, 1000.0]] {
            let s = h.to_screen(p[0], p[1]);
            let back = h.to_paper(s[0], s[1]);
            assert!((back[0] - p[0]).abs() < 0.1 && (back[1] - p[1]).abs() < 0.1, "{p:?} {back:?}");
        }
    }

    #[test]
    fn a_big_picture_keeps_its_perspective_and_its_area() {
        let h = held(vec![]);
        let mut list = DrawList::new(1920.0, 1080.0);
        list.fill_rect(0.0, 0.0, 10.0, 10.0, Color::hex(0xFFFFFF, 1.0));
        list.fill_rect(FLAT[0], FLAT[1], FLAT[2], FLAT[3], Color::hex(0xFFFFFF, 1.0));
        h.lay(&mut list, 1);
        assert_eq!(list.cmds.len(), 2, "what was drawn before is left alone");
        let DrawCmd::Triangle { tris, tex, .. } = &list.cmds[1] else { panic!() };
        assert_eq!(*tex, TextureRef::White);
        let area: f32 = tris.iter().map(|t| ((t[1].x - t[0].x) * (t[2].y - t[0].y) - (t[2].x - t[0].x) * (t[1].y - t[0].y)).abs() * 0.5).sum();
        let whole = (1368.0 + 1550.0) * 0.5 * 915.0;
        assert!((area - whole).abs() < whole * 0.001, "{area} {whole}");
        // Every corner is where the perspective puts it, not where a straight line would.
        for v in tris.iter().flatten() {
            let s = h.to_screen(FLAT[0] + v.u * FLAT[2], FLAT[1] + v.v * FLAT[3]);
            assert!((s[0] - v.x).abs() < 0.5 && (s[1] - v.y).abs() < 0.5, "{v:?} {s:?}");
        }
    }

    #[test]
    fn the_thumb_shows_through_the_paper_and_only_there() {
        let thumb = [[110.0, 530.0, 40.0], [180.0, 500.0, 34.0], [230.0, 470.0, 32.0], [290.0, 440.0, 24.0]];
        let h = held(vec![thumb]);
        let mut list = DrawList::new(1920.0, 1080.0);
        list.fill_rect(FLAT[0], FLAT[1], FLAT[2], FLAT[3], Color::hex(0xFFFFFF, 1.0));
        h.lay(&mut list, 0);
        let DrawCmd::Triangle { tris, .. } = &list.cmds[0] else { panic!() };
        let alpha = |x: f32, y: f32| tris.iter().flatten().min_by(|a, b| (a.x - x).hypot(a.y - y).total_cmp(&(b.x - x).hypot(b.y - y))).unwrap().color;
        assert!(alpha(280.0, 445.0).a < 0.05, "the thumb is on top");
        assert!(alpha(420.0, 445.0).a > 0.99, "the paper beside it is whole");
        assert!(alpha(325.0, 440.0).r < 0.95, "and it casts a shadow");
        assert!((alpha(900.0, 445.0).r - 1.0).abs() < 1e-3);
        assert!(tris.len() < 2500, "{} pieces for one sheet", tris.len());
    }

    #[test]
    fn lettering_stays_level_and_comes_up_with_the_sheet() {
        let mut list = DrawList::new(1920.0, 1080.0);
        list.draw_text(900.0, 500.0, "Metal", crate::geom::FontKind::Small, 1.0, Color::hex(0, 1.0));
        let flat = list.clone();
        held(vec![]).lay(&mut list, 0);
        let DrawCmd::Text { scale, color, .. } = &list.cmds[0] else { panic!() };
        assert!((0.9..1.1).contains(scale) && color.a > 0.99, "{scale} {color:?}");
        // Still lying back, it has none.
        let mut lying = flat;
        Held::new([1920.0, 1080.0], FLAT, [[405.0, 1000.0], [1515.0, 1000.0], [1735.0, 1200.0], [185.0, 1200.0]], None, vec![]).unwrap().lay(&mut lying, 0);
        assert!(lying.cmds.is_empty());
    }
}
