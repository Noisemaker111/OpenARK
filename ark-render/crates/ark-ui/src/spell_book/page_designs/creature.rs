//! Stand-in creature art for the offline preview: a small lofted 3D model (painter's-sorted, lit
//! per vertex) of the showcase Rex and Dodo in their six region colours. In game the portrait is
//! the stored dino's own skeletal mesh captured to a render target (`Portrait::Capture`), which
//! covers every vanilla and modded species; the same three looks (lit, ink-and-wash, ghost) are
//! what that capture is filtered into. No species gets hand art in game.

use super::paint::{self, INK, P, mix, rnd, shade};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawList};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

pub type V3 = [f32; 3];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l < 1e-6 { [0.0, 1.0, 0.0] } else { mul(a, 1.0 / l) }
}

const UP: V3 = [0.0, 1.0, 0.0];
const FWD: V3 = [1.0, 0.0, 0.0];

struct Vert {
    p: V3,
    n: V3,
    col: Color,
}

#[derive(Default)]
pub struct Mesh {
    verts: Vec<Vert>,
    /// Vertex indices and a depth bias that lifts small details (eyes, teeth) over the skin.
    tris: Vec<([usize; 3], f32)>,
    /// Where the model turns on its own axis.
    pivot_x: f32,
}

/// Cross-section of a lofted tube: centre, half width (side) and half height (up).
type Knot = (V3, f32, f32);

#[derive(Clone, Copy)]
struct Frame {
    c: V3,
    rx: f32,
    ry: f32,
    side: V3,
    up: V3,
    tan: V3,
}

impl Frame {
    /// Surface point at angle `phi` from the top (`+PI/2` is the viewer's side).
    fn at(&self, phi: f32, boxy: f32, out: f32) -> V3 {
        let sp = |v: f32| v.signum() * v.abs().powf(boxy);
        add(self.c, add(mul(self.up, sp(phi.cos()) * self.ry * out), mul(self.side, sp(phi.sin()) * self.rx * out)))
    }
}

fn frames(knots: &[Knot], rings: usize, hint: V3) -> Vec<Frame> {
    let n = knots.len();
    let spline = |t: f32| -> Knot {
        let f = t * (n - 1) as f32;
        let i = (f as usize).min(n - 2);
        let u = f - i as f32;
        let k = [knots[i.saturating_sub(1)], knots[i], knots[i + 1], knots[(i + 2).min(n - 1)]];
        let cr = |a: f32, b: f32, c: f32, d: f32| {
            0.5 * (2.0 * b + (c - a) * u + (2.0 * a - 5.0 * b + 4.0 * c - d) * u * u + (3.0 * b - a - 3.0 * c + d) * u * u * u)
        };
        (
            std::array::from_fn(|j| cr(k[0].0[j], k[1].0[j], k[2].0[j], k[3].0[j])),
            cr(k[0].1, k[1].1, k[2].1, k[3].1).max(0.01),
            cr(k[0].2, k[1].2, k[2].2, k[3].2).max(0.01),
        )
    };
    (0..=rings)
        .map(|i| {
            let t = i as f32 / rings as f32;
            let (c, rx, ry) = spline(t);
            let tan = norm(sub(spline((t + 0.01).min(1.0)).0, spline((t - 0.01).max(0.0)).0));
            let side = norm(cross(tan, hint));
            Frame { c, rx, ry, side, up: cross(side, tan), tan }
        })
        .collect()
}

impl Mesh {
    /// Joins a grid of points (rows of equal length) into lit triangles.
    fn grid(&mut self, rows: &[Vec<(V3, Color)>], centres: &[V3], wrap: bool, bias: f32) {
        let (nr, nc) = (rows.len(), rows[0].len());
        let base = self.verts.len();
        for i in 0..nr {
            for j in 0..nc {
                let jm = if wrap { (j + nc - 1) % nc } else { j.saturating_sub(1) };
                let jp = if wrap { (j + 1) % nc } else { (j + 1).min(nc - 1) };
                let du = sub(rows[(i + 1).min(nr - 1)][j].0, rows[i.saturating_sub(1)][j].0);
                let dv = sub(rows[i][jp].0, rows[i][jm].0);
                let mut n = norm(cross(du, dv));
                if dot(n, sub(rows[i][j].0, centres[i])) < 0.0 {
                    n = mul(n, -1.0);
                }
                self.verts.push(Vert { p: rows[i][j].0, n, col: rows[i][j].1 });
            }
        }
        let cols = if wrap { nc } else { nc - 1 };
        for i in 0..nr - 1 {
            for j in 0..cols {
                let (a, b) = (base + i * nc + j, base + i * nc + (j + 1) % nc);
                let (c, d) = (a + nc, b + nc);
                self.tris.push(([a, c, d], bias));
                self.tris.push(([a, d, b], bias));
            }
        }
    }

    /// Lofts a tube through `knots`; `coat(t, |phi|, point)` colours it.
    fn tube(&mut self, knots: &[Knot], rings: usize, segs: usize, boxy: f32, hint: V3, bias: f32, coat: &dyn Fn(f32, f32, V3) -> Color) -> Vec<Frame> {
        let fr = frames(knots, rings, hint);
        let rows: Vec<Vec<(V3, Color)>> = fr
            .iter()
            .enumerate()
            .map(|(i, f)| {
                (0..segs)
                    .map(|j| {
                        let phi = j as f32 / segs as f32 * TAU - PI;
                        let p = f.at(phi, boxy, 1.0);
                        (p, coat(i as f32 / rings as f32, phi.abs(), p))
                    })
                    .collect()
            })
            .collect();
        let centres: Vec<V3> = fr.iter().map(|f| f.c).collect();
        self.grid(&rows, &centres, true, bias);
        for (end, dir) in [(0usize, -1.0f32), (rings, 1.0)] {
            let f = fr[end];
            if f.rx.max(f.ry) < 0.05 {
                continue;
            }
            let base = self.verts.len();
            let tip = add(f.c, mul(f.tan, dir * f.rx.min(f.ry) * 0.6));
            self.verts.push(Vert { p: tip, n: mul(f.tan, dir), col: coat(end as f32 / rings as f32, PI * 0.5, tip) });
            for (p, col) in &rows[end] {
                self.verts.push(Vert { p: *p, n: norm(add(mul(f.tan, dir), norm(sub(*p, f.c)))), col: *col });
            }
            for j in 0..segs {
                self.tris.push(([base, base + 1 + j, base + 1 + (j + 1) % segs], bias));
            }
        }
        fr
    }

    /// A spike, tooth or claw.
    fn cone(&mut self, at: V3, tip: V3, r: f32, col: Color, bias: f32) {
        let axis = norm(sub(tip, at));
        let s = norm(cross(axis, if axis[1].abs() > 0.9 { FWD } else { UP }));
        let u = cross(s, axis);
        let base = self.verts.len();
        self.verts.push(Vert { p: tip, n: axis, col: shade(col, 1.12) });
        for k in 0..6 {
            let a = k as f32 / 6.0 * TAU;
            let out = add(mul(s, a.cos()), mul(u, a.sin()));
            self.verts.push(Vert { p: add(at, mul(out, r)), n: out, col });
        }
        for k in 0..6 {
            self.tris.push(([base, base + 1 + k, base + 1 + (k + 1) % 6], bias));
        }
    }

    fn ball(&mut self, c: V3, rx: f32, ry: f32, bias: f32, col: Color) {
        let k = |dx: f32, s: f32| (add(c, [dx * rx, 0.0, 0.0]), rx * s, ry * s);
        self.tube(&[k(-1.0, 0.05), k(-0.7, 0.72), k(0.0, 1.0), k(0.7, 0.72), k(1.0, 0.05)], 8, 10, 1.0, UP, bias, &|_, _, _| col);
    }
}

/// A dino's six dye regions as painted on it.
#[derive(Clone, Copy)]
pub struct Coat(pub [Color; 6]);

impl Coat {
    pub fn from_regions(r: &[Option<Color>; 6]) -> Self {
        let fallback = [0x8A6A46, 0x4A3A2C, 0x8A6A46, 0xB08850, 0x2E241C, 0xD8C090];
        Self(std::array::from_fn(|i| r[i].unwrap_or(Color::hex(fallback[i], 1.0))))
    }
}

fn smooth01(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rust hide with a dark back, charcoal bars, an amber flank and a pale belly.
fn rex_hide(c: Coat, ad: f32, p: V3, stripes: f32) -> Color {
    let [body, stripe, _, flank, back, belly] = c.0;
    let mut col = mix(body, back, 0.85 * smooth01(1.05, 0.35, ad));
    let bar = (p[0] * 3.9 + ad * 1.5 + (p[0] * 1.3).sin() * 1.4).sin();
    col = mix(col, stripe, stripes * smooth01(0.35, 0.75, bar) * smooth01(2.0, 1.4, ad));
    col = mix(col, flank, 0.75 * smooth01(1.55, 1.9, ad) * smooth01(2.45, 2.05, ad));
    col = mix(col, belly, 0.92 * smooth01(2.1, 2.55, ad));
    let speck = rnd(7, ((p[0] * 23.0) as i64 * 131 + (p[1] * 23.0) as i64 * 17 + (p[2] * 23.0) as i64) as u64);
    shade(col, 0.93 + speck * 0.14)
}

/// Saddle armour quality tints the trim; `breath` is `-1..1`.
pub fn rex(c: Coat, saddle: Option<Color>, breath: f32) -> Mesh {
    let mut m = Mesh { pivot_x: 0.2, ..Mesh::default() };
    let [body, stripe, _, flank, back, belly] = c.0;
    let swell = 1.0 + breath * 0.018;
    let lift = breath * 0.05;
    let ivory = Color::hex(0xF1E6C6, 1.0);
    let claw = Color::hex(0x2A1E16, 1.0);

    let spine: [Knot; 11] = [
        ([-7.2, 4.45, 0.0], 0.04, 0.05),
        ([-6.0, 4.02, 0.0], 0.17, 0.22),
        ([-4.6, 3.72, 0.0], 0.38, 0.48),
        ([-3.1, 3.66, 0.0], 0.66, 0.82),
        ([-1.7, 3.84, 0.0], 0.98, 1.16),
        ([-0.6, 3.92, 0.0], 1.10, 1.32 * swell),
        ([0.6, 3.80, 0.0], 1.08, 1.30 * swell),
        ([1.7, 3.95, 0.0], 0.92, 1.15 * swell),
        ([2.5, 4.55, 0.0], 0.66, 0.90),
        ([3.05, 5.25 + lift * 0.5, 0.0], 0.50, 0.68),
        ([3.55, 5.75 + lift, 0.0], 0.48, 0.58),
    ];
    let trunk = m.tube(&spine, 88, 28, 1.0, UP, 0.0, &|_, ad, p| rex_hide(c, ad, p, 0.92));

    // Skull, jaws and the mouth between them.
    let h = |p: V3| [p[0], p[1] + lift, p[2]];
    let skull: [Knot; 7] = [
        (h([3.25, 5.82, 0.0]), 0.45, 0.50),
        (h([3.85, 6.00, 0.0]), 0.66, 0.68),
        (h([4.50, 6.04, 0.0]), 0.62, 0.62),
        (h([5.12, 5.84, 0.0]), 0.46, 0.48),
        (h([5.80, 5.72, 0.0]), 0.38, 0.42),
        (h([6.40, 5.60, 0.0]), 0.32, 0.34),
        (h([6.72, 5.46, 0.0]), 0.16, 0.18),
    ];
    let eye_mask = |p: V3| smooth01(0.75, 0.15, ((p[0] - 4.55).powi(2) + ((p[1] - 6.22 - lift) * 1.6).powi(2)).sqrt());
    m.tube(&skull, 26, 24, 0.78, UP, 0.02, &|_, ad, p| mix(rex_hide(c, ad, p, 0.35), stripe, eye_mask(p)));
    let jaw: [Knot; 6] = [
        (h([3.45, 5.22, 0.0]), 0.42, 0.38),
        (h([4.12, 4.86, 0.0]), 0.47, 0.31),
        (h([4.95, 4.62, 0.0]), 0.35, 0.22),
        (h([5.70, 4.50, 0.0]), 0.28, 0.17),
        (h([6.28, 4.47, 0.0]), 0.19, 0.13),
        (h([6.50, 4.50, 0.0]), 0.05, 0.05),
    ];
    m.tube(&jaw, 20, 18, 0.85, UP, 0.0, &|_, ad, p| mix(rex_hide(c, ad, p, 0.25), belly, 0.55 * smooth01(1.6, 2.6, ad)));
    let maw = Color::hex(0x3A0C0A, 1.0);
    m.tube(&[(h([3.6, 5.34, 0.0]), 0.40, 0.24), (h([4.5, 5.14, 0.0]), 0.34, 0.26), (h([5.4, 5.04, 0.0]), 0.24, 0.20), (h([6.1, 5.02, 0.0]), 0.10, 0.08)], 12, 12, 1.0, UP, -0.25, &|_, _, _| maw);
    m.tube(&[(h([4.0, 4.98, 0.0]), 0.24, 0.10), (h([5.0, 4.86, 0.0]), 0.18, 0.08), (h([5.9, 4.78, 0.0]), 0.08, 0.04)], 8, 10, 1.0, UP, 0.0, &|_, _, _| Color::hex(0xA8433C, 1.0));

    for side in [-1.0f32, 1.0] {
        for i in 0..9 {
            let x = 4.55 + i as f32 * 0.235;
            let long = 0.20 + 0.15 * rnd(3, i);
            let z = side * (0.45 - i as f32 * 0.027);
            let y = 5.42 - i as f32 * 0.025 + lift;
            m.cone([x, y, z], [x - 0.05, y - long, z * 1.02], 0.065, ivory, 0.22);
        }
        for i in 0..7 {
            let x = 4.55 + i as f32 * 0.25;
            let z = side * (0.34 - i as f32 * 0.024);
            let y = 4.80 - i as f32 * 0.027 + lift;
            m.cone([x, y, z], [x + 0.02, y + 0.14 + 0.10 * rnd(5, i), z * 1.02], 0.052, ivory, 0.2);
        }
        // Eye, pupil, glint, brow and nostril.
        m.ball(h([4.56, 6.22, side * 0.58]), 0.155, 0.135, 0.5, Color::hex(0xF6B42A, 1.0));
        m.ball(h([4.59, 6.22, side * 0.70]), 0.035, 0.11, 0.75, claw);
        m.ball(h([4.52, 6.27, side * 0.74]), 0.028, 0.028, 0.9, Color::hex(0xFFF6DD, 1.0));
        m.tube(&[(h([4.05, 6.46, side * 0.42]), 0.10, 0.09), (h([4.52, 6.50, side * 0.52]), 0.17, 0.13), (h([5.02, 6.24, side * 0.40]), 0.06, 0.05)], 10, 10, 1.0, UP, 0.35, &|_, _, _| mix(back, stripe, 0.5));
        m.ball(h([6.30, 5.80, side * 0.24]), 0.09, 0.055, 0.45, claw);
    }
    for i in 0..5 {
        let x = 4.95 + i as f32 * 0.29;
        m.cone(h([x, 6.20 - i as f32 * 0.085, 0.0]), h([x - 0.1, 6.40 - i as f32 * 0.1, 0.0]), 0.09, back, 0.1);
    }

    // Legs: the near one steps forward, the far one trails. Each is one loft from hip to foot.
    for (z, dx, k) in [(-0.95f32, -2.35f32, 0.78f32), (0.95, 0.70, 1.0)] {
        let leg = |_: f32, ad: f32, p: V3| {
            let band = smooth01(0.3, 0.8, (p[1] * 4.2 + p[0] * 1.5).sin()) * smooth01(1.4, 3.0, p[1]);
            let col = mix(mix(body, stripe, 0.62 * band), flank, 0.30 * smooth01(1.2, 2.6, ad));
            shade(col, k * (0.96 + 0.08 * rnd(9, (p[0] * 31.0) as i64 as u64 ^ ((p[1] * 37.0) as i64 as u64) << 8)))
        };
        // The stride opens toward the foot, so both hips stay under the pelvis.
        let at = |x: f32, y: f32, side: f32, open: f32| [x + dx * open, y, z * side];
        m.tube(&[(at(-0.80, 4.25, 0.62, 0.30), 0.42, 0.66), (at(-0.30, 3.45, 0.95, 0.50), 0.62, 1.04), (at(0.46, 2.38, 1.05, 0.80), 0.42, 0.56), (at(-0.08, 1.74, 1.04, 0.90), 0.33, 0.40), (at(-0.50, 1.14, 1.02, 0.95), 0.25, 0.28), (at(-0.20, 0.64, 1.0, 1.0), 0.21, 0.23), (at(0.14, 0.28, 1.0, 1.0), 0.30, 0.25)], 48, 18, 1.0, FWD, 0.0, &leg);
        for (tz, tx) in [(-0.38f32, 0.78f32), (0.0, 1.08), (0.38, 0.82)] {
            let end = [tx + dx, 0.15, z + tz];
            m.tube(&[([0.04 + dx, 0.29, z], 0.23, 0.21), ([0.5 * tx + dx, 0.22, z + tz * 0.6], 0.18, 0.17), (end, 0.12, 0.12)], 8, 10, 1.0, UP, 0.0, &|_, _, _| shade(mix(body, back, 0.45), k));
            m.cone(end, [end[0] + 0.40, 0.0, end[2] + tz * 0.2], 0.12, claw, 0.05);
        }
        // Little arms.
        let az = z * 0.88;
        m.tube(&[([1.95 + dx * 0.12, 3.70, az * 0.80], 0.24, 0.32), ([2.28 + dx * 0.12, 2.90, az], 0.17, 0.19), ([2.66 + dx * 0.12, 2.74, az], 0.13, 0.14), ([2.98 + dx * 0.12, 2.74, az], 0.11, 0.11)], 20, 12, 1.0, FWD, 0.1, &leg);
        for (cx, cy) in [(3.36f32, 2.62f32), (3.18, 2.42)] {
            m.cone([2.96 + dx * 0.12, 2.74, az], [cx + dx * 0.12, cy, az], 0.09, claw, 0.15);
        }
    }

    // Ridge of scutes from neck to mid tail.
    for i in (14..86).step_by(3) {
        let f = trunk[i];
        if saddle.is_some() && (38..64).contains(&i) {
            continue;
        }
        let at = f.at(0.0, 1.0, 0.98);
        m.cone(at, add(at, add(mul(f.up, 0.10 + 0.12 * f.ry / 1.3), mul(f.tan, -0.10))), 0.07 + 0.04 * f.ry, back, 0.05);
    }

    if let Some(trim) = saddle {
        saddle_rig(&mut m, &trunk, trim);
    }
    m
}

fn saddle_rig(m: &mut Mesh, trunk: &[Frame], trim: Color) {
    let leather = Color::hex(0x6B4524, 1.0);
    let strap = Color::hex(0x35200F, 1.0);
    let steel = Color::hex(0x8E8A80, 1.0);
    let patch = |m: &mut Mesh, from: usize, to: usize, arc: f32, out: f32, segs: usize, bias: f32, col: &dyn Fn(f32, f32) -> Color| {
        let rows: Vec<Vec<(V3, Color)>> = (from..=to)
            .map(|i| {
                let u = (i - from) as f32 / (to - from) as f32;
                (0..=segs)
                    .map(|j| {
                        let v = j as f32 / segs as f32 * 2.0 - 1.0;
                        (trunk[i].at(v * arc, 1.0, out), col(u, v))
                    })
                    .collect()
            })
            .collect();
        let centres: Vec<V3> = (from..=to).map(|i| trunk[i].c).collect();
        m.grid(&rows, &centres, false, bias);
    };
    for i in [42usize, 58] {
        patch(m, i, i + 2, PI * 0.999, 1.035, 30, 0.12, &|_, _| strap);
    }
    patch(m, 39, 63, 1.30, 1.075, 20, 0.3, &|u, v| {
        if v.abs() > 0.86 || !(0.07..=0.93).contains(&u) {
            trim
        } else if (v.abs() > 0.56 && v.abs() < 0.64) || ((u * 12.0).fract() < 0.12 && v.abs() < 0.56) {
            shade(leather, 0.7)
        } else {
            leather
        }
    });
    patch(m, 45, 57, 0.55, 1.14, 10, 0.45, &|_, _| shade(leather, 1.22));
    // Raised cantle and pommel, each a rolled leather bar with a trimmed crest.
    for (i, rise, r) in [(41usize, 0.42f32, 0.19f32), (61, 0.24, 0.13)] {
        let f = trunk[i];
        let bar = |lift: f32| -> Vec<Knot> {
            [-0.85f32, -0.42, 0.0, 0.42, 0.85].iter().map(|&phi| (add(f.at(phi, 1.0, 1.08), mul(f.up, rise * (phi * 1.7).cos().max(0.0) + lift)), r, r)).collect()
        };
        m.tube(&bar(0.0), 16, 10, 1.0, FWD, 0.55, &|_, _, _| shade(leather, 0.82));
        let crest: Vec<Knot> = bar(r * 0.85).into_iter().map(|(c, _, _)| (c, 0.055, 0.055)).collect();
        m.tube(&crest, 16, 8, 1.0, FWD, 0.75, &|_, _, _| trim);
    }
    // Saddle bags with their flaps and buckles.
    for side in [-1.0f32, 1.0] {
        let f = trunk[48];
        let p = f.at(side * 1.42, 1.0, 1.13);
        let bag = |dx: f32, dy: f32| add(p, [dx, dy, 0.0]);
        m.tube(&[(bag(-0.62, -0.02), 0.10, 0.16), (bag(-0.42, -0.02), 0.22, 0.36), (bag(0.0, -0.06), 0.25, 0.40), (bag(0.42, -0.02), 0.22, 0.36), (bag(0.62, -0.02), 0.10, 0.16)], 14, 14, 0.7, UP, 0.55, &|_, _, q| shade(leather, if q[1] > p[1] + 0.04 { 1.18 } else { 0.86 }));
        m.ball(add(bag(0.0, 0.02), mul(f.side, side * 0.27)), 0.09, 0.11, 0.85, paint::GOLD);
        for i in [43usize, 59] {
            m.ball(trunk[i].at(side * 1.55, 1.0, 1.08), 0.10, 0.10, 0.7, steel);
        }
    }
}

pub fn dodo(c: Coat, breath: f32) -> Mesh {
    let mut m = Mesh { pivot_x: 0.3, ..Mesh::default() };
    let [gold, green, beak, _, cream, brown] = c.0;
    let swell = 1.0 + breath * 0.025;
    let feathers = |_: f32, ad: f32, p: V3| {
        let tuft = 0.93 + 0.12 * rnd(11, ((p[0] * 19.0) as i64 * 97 + (p[1] * 19.0) as i64 * 13 + (p[2] * 19.0) as i64) as u64);
        shade(mix(mix(gold, brown, 0.35 * smooth01(1.0, 0.2, ad)), cream, smooth01(1.9, 2.5, ad)), tuft)
    };
    m.tube(&[([-1.15, 1.55, 0.0], 0.10, 0.12), ([-0.75, 1.36, 0.0], 0.58, 0.58), ([-0.10, 1.22, 0.0], 0.80, 0.82 * swell), ([0.50, 1.28, 0.0], 0.68, 0.76 * swell), ([0.86, 1.62, 0.0], 0.40, 0.46), ([1.00, 2.10, 0.0], 0.25, 0.28), ([1.08, 2.42, 0.0], 0.28, 0.30)], 40, 26, 1.0, UP, 0.0, &feathers);
    m.tube(&[([0.78, 2.46, 0.0], 0.22, 0.22), ([1.10, 2.56, 0.0], 0.43, 0.42), ([1.48, 2.52, 0.0], 0.32, 0.33)], 14, 20, 1.0, UP, 0.1, &|_, ad, p| mix(feathers(0.0, ad, p), cream, smooth01(1.2, 1.45, p[0])));
    m.tube(&[([1.45, 2.52, 0.0], 0.23, 0.23), ([1.90, 2.50, 0.0], 0.15, 0.20), ([2.25, 2.37, 0.0], 0.13, 0.17), ([2.36, 2.14, 0.0], 0.07, 0.09), ([2.26, 1.99, 0.0], 0.015, 0.015)], 18, 14, 0.85, UP, 0.2, &|t, _, _| mix(beak, brown, smooth01(0.6, 0.95, t)));
    m.tube(&[([1.45, 2.30, 0.0], 0.17, 0.07), ([1.85, 2.26, 0.0], 0.10, 0.06), ([2.12, 2.22, 0.0], 0.04, 0.03)], 8, 10, 1.0, UP, 0.15, &|_, _, _| shade(beak, 0.72));
    for side in [-1.0f32, 1.0] {
        m.ball([1.37, 2.66, side * 0.36], 0.10, 0.10, 0.6, Color::hex(0xFFF4D0, 1.0));
        m.ball([1.41, 2.66, side * 0.45], 0.05, 0.055, 0.8, Color::hex(0x1C120A, 1.0));
        m.tube(&[([0.50, 1.55, side * 0.70], 0.10, 0.28), ([-0.10, 1.34, side * 0.84], 0.13, 0.36), ([-0.90, 1.18, side * 0.66], 0.04, 0.07)], 16, 14, 1.0, UP, 0.35, &|t, ad, _| mix(green, brown, if ((t * 9.0).fract() < 0.22) && ad > 0.3 { 0.45 } else { 0.0 }));
        let z = side * 0.34;
        m.tube(&[([0.0, 0.62, z], 0.13, 0.13), ([-0.06, 0.34, z], 0.085, 0.085), ([0.08, 0.09, z], 0.085, 0.085)], 8, 10, 1.0, FWD, 0.0, &|_, _, _| shade(beak, 0.9));
        for dz in [-0.2f32, 0.0, 0.2] {
            m.cone([0.08, 0.09, z], [0.52, 0.02, z + dz], 0.07, shade(beak, 0.8), 0.05);
        }
    }
    for (x, y, z) in [(-1.65f32, 2.05f32, 0.0f32), (-1.75, 1.75, 0.2), (-1.42, 2.20, -0.2), (-1.7, 1.55, -0.18)] {
        m.cone([-0.98, 1.55, z * 0.5], [x, y, z], 0.16, mix(cream, gold, 0.25), 0.0);
    }
    // Flak captain hat.
    let olive = Color::hex(0x5B6B37, 1.0);
    m.tube(&[([1.02, 2.93, 0.0], 0.31, 0.31), ([0.99, 3.10, 0.0], 0.34, 0.34), ([0.97, 3.24, 0.0], 0.40, 0.40)], 8, 18, 1.0, FWD, 0.5, &|t, _, _| if t < 0.28 { paint::GOLD } else { olive });
    m.tube(&[([1.20, 2.94, 0.0], 0.34, 0.035), ([1.58, 2.89, 0.0], 0.20, 0.025)], 5, 12, 1.0, UP, 0.6, &|_, _, _| shade(olive, 0.6));
    m.ball([1.34, 3.06, 0.0], 0.05, 0.07, 0.9, paint::GOLD_LIGHT);
    m
}

/// Where and how the model stands: `foot` is the ground under its pivot, `unit` pixels per metre.
#[derive(Clone, Copy)]
pub struct View {
    pub foot: P,
    pub unit: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
}

impl View {
    fn turn(&self, v: V3) -> V3 {
        let (sy, cy) = self.yaw_deg.to_radians().sin_cos();
        let (sp, cp) = self.pitch_deg.to_radians().sin_cos();
        let (x, z) = (v[0] * cy - v[2] * sy, v[0] * sy + v[2] * cy);
        [x, v[1] * cp - z * sp, v[1] * sp + z * cp]
    }

    /// Screen position and depth of a model point.
    fn project(&self, m: &Mesh, p: V3) -> (P, f32) {
        let q = self.turn([p[0] - m.pivot_x, p[1], p[2]]);
        let persp = 38.0 / (38.0 - q[2]);
        ([self.foot[0] + q[0] * self.unit * persp, self.foot[1] - q[1] * self.unit * persp], q[2])
    }

    /// Screen position of a model point, for leader lines.
    pub fn point(&self, m: &Mesh, p: V3) -> P {
        self.project(m, p).0
    }
}

#[derive(Clone, Copy)]
pub enum Look {
    /// Lit, standing over its glyph: `under` is the glyph light from below.
    Living { under: Color, alpha: f32 },
    /// Sepia pen, cross-hatching and watercolour washes on `paper`.
    Ink { paper: Color },
    /// An additive spirit: bright rim, clear heart, fading out toward `floor_y`.
    Ghost { tint: Color, alpha: f32, floor_y: f32 },
}

pub fn draw(list: &mut DrawList, m: &Mesh, view: View, look: Look) {
    let light = norm([-0.45, 0.72, 0.52]);
    let half = norm(add(light, [0.0, 0.0, 1.0]));
    let proj: Vec<(P, f32, V3)> = m
        .verts
        .iter()
        .map(|v| {
            let (s, d) = view.project(m, v.p);
            (s, d, view.turn(v.n))
        })
        .collect();
    let colour = |i: usize| -> Color {
        let n = proj[i].2;
        let base = m.verts[i].col;
        let d = dot(n, light).max(0.0);
        match look {
            Look::Living { under, alpha } => {
                let k = 0.50 + 0.70 * d;
                let rim = (1.0 - n[2].max(0.0)).powi(3) * 0.26;
                let spec = dot(n, half).max(0.0).powi(22) * 0.16;
                let lit = Color::rgba(base.r * k * 1.05 + rim + spec, base.g * k + rim * 0.72 + spec, base.b * k * 0.95 + rim * 0.45 + spec * 0.8, 1.0);
                shade(mix(lit, under, (-n[1]).max(0.0) * 0.42), 1.0).with_alpha(alpha)
            }
            Look::Ink { paper } => shade(mix(paper, base, 0.68), 0.80 + 0.30 * d).with_alpha(1.0),
            Look::Ghost { tint, alpha, floor_y } => {
                let rim = (1.0 - n[2].abs()).powf(1.4);
                let rise = ((floor_y - proj[i].0[1]) / 140.0).clamp(0.0, 1.0);
                tint.with_alpha(alpha * (0.075 + 0.26 * rim + 0.05 * d) * rise)
            }
        }
    };
    let cols: Vec<Color> = (0..m.verts.len()).map(colour).collect();

    let mut items: Vec<(f32, [(P, Color); 3])> = Vec::with_capacity(m.tris.len());
    let mut edges: HashMap<(usize, usize), (u8, u8, f32)> = HashMap::new();
    let ink = matches!(look, Look::Ink { .. });
    let outline = match look {
        Look::Ink { .. } => Some((2.1f32, INK.with_alpha(0.95), 0.22f32)),
        Look::Living { alpha, .. } => Some((2.2, Color::rgba(0.09, 0.04, 0.02, 0.55 * alpha), -0.12)),
        Look::Ghost { tint, alpha, .. } => Some((1.4, tint.with_alpha(0.55 * alpha), 0.0)),
    };
    for (idx, bias) in &m.tris {
        let front = idx.iter().map(|&i| proj[i].2[2]).sum::<f32>() > -0.12;
        for (a, b) in [(idx[0], idx[1]), (idx[1], idx[2]), (idx[2], idx[0])] {
            let e = edges.entry((a.min(b), a.max(b))).or_insert((0, 0, *bias));
            if front {
                e.0 += 1;
            } else {
                e.1 += 1;
            }
        }
        if !front {
            continue;
        }
        let depth = idx.iter().map(|&i| proj[i].1).sum::<f32>() / 3.0 + bias;
        let pts: [P; 3] = std::array::from_fn(|k| proj[idx[k]].0);
        items.push((depth, std::array::from_fn(|k| (pts[k], cols[idx[k]]))));
        if ink {
            let d = idx.iter().map(|&i| dot(proj[i].2, light)).sum::<f32>() / 3.0;
            if d < 0.42 {
                hatch(&mut items, pts, depth, 0.80, 5.2, INK.with_alpha(0.52));
            }
            if d < 0.08 {
                hatch(&mut items, pts, depth, -0.62, 5.8, INK.with_alpha(0.46));
            }
        }
    }
    if let Some((w, col, lift)) = outline {
        let mut rim: Vec<((usize, usize), f32)> = edges.iter().filter(|(_, e)| e.0 == 1 && e.1 >= 1).map(|(k, e)| (*k, e.2)).collect();
        rim.sort_unstable_by_key(|(k, _)| *k);
        for ((a, b), bias) in rim {
            let (p, q) = (proj[a].0, proj[b].0);
            let depth = (proj[a].1 + proj[b].1) * 0.5 + bias + lift;
            push_line(&mut items, p, q, w, depth, col);
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    let blend = if matches!(look, Look::Ghost { .. }) { BlendMode::Additive } else { BlendMode::Translucent };
    paint::tris(list, blend, items.into_iter().map(|(_, t)| t));
}

fn push_line(items: &mut Vec<(f32, [(P, Color); 3])>, a: P, b: P, w: f32, depth: f32, col: Color) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = (dx * dx + dy * dy).sqrt();
    if l < 0.05 {
        return;
    }
    let (ux, uy) = (dx / l, dy / l);
    let (nx, ny) = (-uy * w * 0.5, ux * w * 0.5);
    let a = [a[0] - ux * w * 0.35, a[1] - uy * w * 0.35];
    let b = [b[0] + ux * w * 0.35, b[1] + uy * w * 0.35];
    let q = [[a[0] + nx, a[1] + ny], [b[0] + nx, b[1] + ny], [b[0] - nx, b[1] - ny], [a[0] - nx, a[1] - ny]];
    items.push((depth, [(q[0], col), (q[1], col), (q[2], col)]));
    items.push((depth, [(q[0], col), (q[2], col), (q[3], col)]));
}

/// Parallel pen strokes clipped to one triangle; neighbours line up, so they read as one hand.
fn hatch(items: &mut Vec<(f32, [(P, Color); 3])>, t: [P; 3], depth: f32, angle: f32, gap: f32, col: Color) {
    let (s, c) = angle.sin_cos();
    let v: [f32; 3] = std::array::from_fn(|k| -t[k][0] * s + t[k][1] * c);
    let lo = v[0].min(v[1]).min(v[2]);
    let hi = v[0].max(v[1]).max(v[2]);
    let mut y = (lo / gap).ceil() * gap;
    while y < hi {
        let mut cut = Vec::with_capacity(2);
        for (i, j) in [(0, 1), (1, 2), (2, 0)] {
            if (v[i] - y) * (v[j] - y) < 0.0 {
                let u = (y - v[i]) / (v[j] - v[i]);
                cut.push([t[i][0] + (t[j][0] - t[i][0]) * u, t[i][1] + (t[j][1] - t[i][1]) * u]);
            }
        }
        if cut.len() == 2 {
            push_line(items, cut[0], cut[1], 0.95, depth + 0.001, col);
        }
        y += gap;
    }
}
