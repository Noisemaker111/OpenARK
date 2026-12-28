//! One hand-drawn mark per kind of thing on the map. Every mark has its own silhouette as well as
//! its own colour, so colour is never the only difference, and marks never lie on top of each other
//! ([`settle`]): near neighbours of one kind become one mark, and the rest step aside.

use super::{INK, PAPER};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextureRef, TriVert};
use std::collections::HashMap;

/// How a mark is inked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Look {
    #[default]
    Open,
    /// Under ground or in a cave: grey.
    Below,
    /// Something the player already has: faded.
    Had,
    /// Not on the map now, only listed: outline alone.
    Off,
}

#[derive(Clone, Copy)]
enum Tone {
    Full,
    Dark,
    Light,
    Ink,
}

/// Convex shapes in a -1..1 box (y down), back to front, and ink strokes over them.
struct Mark {
    color: u32,
    fills: &'static [(Tone, &'static [[f32; 2]])],
    strokes: &'static [&'static [[f32; 2]]],
}

macro_rules! mark {
    ($color:literal, [$(($tone:ident, $($p:expr),+)),* $(,)?], [$([$($q:expr),+]),* $(,)?]) => {
        Mark { color: $color, fills: &[$((Tone::$tone, &[$($p),+])),*], strokes: &[$(&[$($q),+]),*] }
    };
}

/// The kinds with a mark of their own, in the order the key lists them.
pub const KINDS: [&str; 23] = [
    "metal", "rich_metal", "crystal", "obsidian", "oil", "silica_pearls", "black_pearls", "organic_polymer", "sulfur", "salt", "sap", "element",
    "blue_gem", "green_gem", "red_gem", "water_vein", "gas_vein", "charge_node", "beaver_dam", "loot_crate", "artifact", "explorer_note", "obelisk",
];

const GEM: &[[f32; 2]] = &[[-0.55, -0.7], [0.55, -0.7], [0.95, -0.2], [0.0, 0.9], [-0.95, -0.2]];
const GEM_FACE: &[[f32; 2]] = &[[-0.35, -0.2], [0.35, -0.2], [0.0, 0.9]];
const GEM_LINE: &[[f32; 2]] = &[[-0.95, -0.2], [0.95, -0.2]];

fn mark_of(kind: &str) -> Mark {
    match kind {
        // A rough grey-brown lump.
        "metal" => mark!(0x8C6F4E, [(Full, [-0.85, 0.35], [-0.6, -0.45], [0.1, -0.75], [0.8, -0.3], [0.85, 0.4], [0.2, 0.75], [-0.5, 0.7]), (Dark, [0.1, -0.05], [0.8, -0.3], [0.85, 0.4], [0.2, 0.75])], [[[-0.6, -0.45], [0.1, -0.05], [0.2, 0.75]], [[0.1, -0.05], [0.8, -0.3]]]),
        // A cast gold bar.
        "rich_metal" => mark!(0xF0B51E, [(Full, [-1.0, 0.6], [-0.6, -0.1], [0.6, -0.1], [1.0, 0.6]), (Light, [-0.6, -0.1], [-0.35, -0.55], [0.45, -0.55], [0.6, -0.1])], [[[-0.6, -0.1], [0.6, -0.1]]]),
        // Two standing shards.
        "crystal" => mark!(0x6FD3F2, [(Full, [-0.25, 0.9], [-0.45, -0.35], [-0.05, -1.0], [0.35, -0.35], [0.25, 0.9]), (Light, [-0.05, -1.0], [0.35, -0.35], [0.25, 0.9], [-0.05, 0.9]), (Dark, [0.3, 0.9], [0.45, 0.0], [0.72, -0.3], [0.95, 0.05], [0.8, 0.9])], [[[-0.05, -1.0], [-0.05, 0.9]]]),
        // A black flake.
        "obsidian" => mark!(0x3B2A52, [(Full, [-0.9, 0.75], [-0.2, -0.95], [0.95, 0.35], [0.4, 0.8]), (Light, [-0.2, -0.95], [0.2, -0.45], [-0.35, 0.3])], []),
        // A drop.
        "oil" => mark!(0x15181C, [(Full, [0.0, -1.0], [0.42, -0.25], [0.66, 0.3], [0.45, 0.78], [0.0, 0.95], [-0.45, 0.78], [-0.66, 0.3], [-0.42, -0.25]), (Light, [-0.4, 0.2], [-0.2, 0.1], [-0.15, 0.55], [-0.3, 0.6])], []),
        // White pearls in a row.
        "silica_pearls" | "silica" => mark!(0xFDFBF2, [(Full, [-0.95, 0.35], [-0.75, -0.05], [-0.35, -0.05], [-0.15, 0.35], [-0.35, 0.75], [-0.75, 0.75]), (Full, [0.15, 0.35], [0.35, -0.05], [0.75, -0.05], [0.95, 0.35], [0.75, 0.75], [0.35, 0.75]), (Full, [-0.4, -0.45], [-0.2, -0.85], [0.2, -0.85], [0.4, -0.45], [0.2, -0.05], [-0.2, -0.05])], []),
        // One dark pearl in its shell.
        "black_pearls" => mark!(0x4A4468, [(Light, [-0.95, 0.1], [0.95, 0.1], [0.55, 0.8], [-0.55, 0.8]), (Full, [-0.5, -0.1], [-0.35, -0.55], [0.0, -0.7], [0.35, -0.55], [0.5, -0.1], [0.35, 0.3], [0.0, 0.45], [-0.35, 0.3])], []),
        // A six-sided ring.
        "organic_polymer" => mark!(0xF07F2E, [(Full, [-0.9, 0.0], [-0.45, -0.8], [0.45, -0.8], [0.9, 0.0], [0.45, 0.8], [-0.45, 0.8]), (Light, [-0.42, 0.0], [-0.21, -0.38], [0.21, -0.38], [0.42, 0.0], [0.21, 0.38], [-0.21, 0.38])], []),
        // The alchemists' sign.
        "sulfur" => mark!(0xF2DE2C, [(Full, [0.0, -0.95], [0.75, 0.3], [-0.75, 0.3])], [[[0.0, 0.3], [0.0, 1.0]], [[-0.38, 0.66], [0.38, 0.66]]]),
        // A block.
        "salt" => mark!(0xE6EDF0, [(Full, [-0.75, -0.3], [0.0, 0.0], [0.0, 0.95], [-0.75, 0.6]), (Dark, [0.0, 0.0], [0.75, -0.3], [0.75, 0.6], [0.0, 0.95]), (Light, [-0.75, -0.3], [0.0, -0.65], [0.75, -0.3], [0.0, 0.0])], []),
        // A tapped bucket.
        "sap" => mark!(0xC97A12, [(Full, [-0.75, -0.2], [0.75, -0.2], [0.5, 0.9], [-0.5, 0.9]), (Light, [-0.75, -0.2], [0.0, -0.45], [0.75, -0.2], [0.0, 0.05])], [[[-0.7, -0.2], [-0.4, -0.85], [0.4, -0.85], [0.7, -0.2]]]),
        // A four-pointed star.
        "element" => mark!(0xA548E0, [(Full, [0.0, -1.0], [0.24, 0.0], [0.0, 1.0], [-0.24, 0.0]), (Full, [-1.0, 0.0], [0.0, -0.24], [1.0, 0.0], [0.0, 0.24]), (Light, [-0.2, -0.0], [0.0, -0.2], [0.2, 0.0], [0.0, 0.2])], []),
        "blue_gem" => Mark { color: 0x2F6FE0, fills: &[(Tone::Full, GEM), (Tone::Light, GEM_FACE)], strokes: &[GEM_LINE] },
        "green_gem" => Mark { color: 0x1FA04A, fills: &[(Tone::Full, &[[-0.6, -0.85], [0.6, -0.85], [0.6, 0.85], [-0.6, 0.85]]), (Tone::Light, &[[-0.3, -0.55], [0.3, -0.55], [0.3, 0.55], [-0.3, 0.55]])], strokes: &[] },
        "red_gem" => Mark { color: 0xD0261C, fills: &[(Tone::Full, &[[0.0, -0.95], [0.85, 0.0], [0.0, 0.95], [-0.85, 0.0]]), (Tone::Light, &[[0.0, -0.95], [0.3, 0.0], [0.0, 0.95], [-0.3, 0.0]])], strokes: &[] },
        // Water rising.
        "water_vein" => mark!(0x2C8FC4, [(Full, [-0.95, 0.1], [0.95, 0.1], [0.7, 0.8], [-0.7, 0.8])], [[[-0.45, 0.0], [-0.6, -0.4], [-0.35, -0.85]], [[0.0, 0.0], [-0.15, -0.45], [0.1, -1.0]], [[0.45, 0.0], [0.3, -0.4], [0.55, -0.85]]]),
        // Three puffs.
        "gas_vein" => mark!(0x9CC62A, [(Full, [-0.95, 0.4], [-0.7, -0.05], [-0.25, 0.0], [-0.05, 0.4], [-0.3, 0.8], [-0.75, 0.8]), (Full, [0.0, 0.4], [0.2, -0.05], [0.7, -0.05], [0.95, 0.4], [0.7, 0.8], [0.25, 0.8]), (Light, [-0.5, -0.35], [-0.3, -0.85], [0.25, -0.85], [0.5, -0.35], [0.25, 0.1], [-0.3, 0.1])], []),
        // Lightning.
        "charge_node" => mark!(0x18C6D8, [(Full, [0.35, -1.0], [-0.6, 0.15], [0.05, 0.15]), (Full, [-0.35, 1.0], [0.6, -0.15], [-0.05, -0.15])], []),
        // Heaped logs.
        "beaver_dam" => mark!(0x7A4A22, [(Full, [-0.95, 0.75], [-0.65, 0.2], [0.65, 0.2], [0.95, 0.75]), (Dark, [-0.6, 0.2], [-0.35, -0.3], [0.35, -0.3], [0.6, 0.2]), (Full, [-0.3, -0.3], [0.0, -0.85], [0.3, -0.3])], [[[-0.75, 0.2], [0.75, 0.2]], [[-0.4, -0.3], [0.4, -0.3]]]),
        // A nailed box.
        "loot_crate" => mark!(0xD0512A, [(Full, [-0.8, -0.65], [0.8, -0.65], [0.8, 0.75], [-0.8, 0.75])], [[[-0.8, -0.65], [0.8, 0.75]], [[0.8, -0.65], [-0.8, 0.75]]]),
        // A cup.
        "artifact" => mark!(0xE8C22A, [(Full, [-0.75, -0.85], [0.75, -0.85], [0.4, 0.1], [-0.4, 0.1]), (Dark, [-0.12, 0.1], [0.12, 0.1], [0.12, 0.55], [-0.12, 0.55]), (Full, [-0.5, 0.9], [-0.3, 0.55], [0.3, 0.55], [0.5, 0.9])], []),
        // A folded page with writing.
        "explorer_note" => mark!(0xFFF3CF, [(Full, [-0.65, -0.9], [0.3, -0.9], [0.7, -0.5], [0.7, 0.9], [-0.65, 0.9]), (Dark, [0.3, -0.9], [0.7, -0.5], [0.3, -0.5])], [[[-0.35, -0.2], [0.4, -0.2]], [[-0.35, 0.15], [0.4, 0.15]], [[-0.35, 0.5], [0.15, 0.5]]]),
        // The needle in the sky.
        "obelisk" => mark!(0x4F86A8, [(Full, [0.0, -1.0], [0.3, -0.45], [0.2, 0.95], [-0.2, 0.95], [-0.3, -0.45]), (Light, [0.0, -1.0], [0.0, 0.95], [-0.2, 0.95], [-0.3, -0.45])], []),
        // A bed from its side.
        "bed" => mark!(0xA8623A, [(Full, [-1.0, -0.6], [-0.78, -0.6], [-0.78, 0.75], [-1.0, 0.75]), (Dark, [0.8, 0.4], [1.0, 0.4], [1.0, 0.75], [0.8, 0.75]), (Light, [-0.72, -0.25], [-0.2, -0.25], [-0.1, 0.1], [-0.78, 0.1]), (Full, [-0.85, 0.05], [0.7, 0.05], [1.0, 0.2], [1.0, 0.5], [-0.85, 0.5])], []),
        // Bone, with ink for the eyes.
        "skull" => mark!(0xF1E6CC, [(Full, [-0.42, 0.3], [0.42, 0.3], [0.36, 0.95], [-0.36, 0.95]), (Full, [-0.85, -0.2], [-0.6, -0.75], [0.0, -1.0], [0.6, -0.75], [0.85, -0.2], [0.55, 0.42], [-0.55, 0.42]), (Ink, [-0.55, -0.2], [-0.15, -0.15], [-0.2, 0.2], [-0.5, 0.15]), (Ink, [0.15, -0.15], [0.55, -0.2], [0.5, 0.15], [0.2, 0.2]), (Ink, [0.0, 0.2], [0.12, 0.42], [-0.12, 0.42])], [[[-0.12, 0.62], [-0.12, 0.95]], [[0.12, 0.62], [0.12, 0.95]]]),
        // A pin stuck in the paper: its point is the place.
        "pin" => mark!(0xD0261C, [(Dark, [-0.13, 0.0], [0.13, 0.0], [0.0, 1.0]), (Full, [-0.6, -0.4], [-0.42, -0.82], [0.0, -1.0], [0.42, -0.82], [0.6, -0.4], [0.42, 0.02], [0.0, 0.2], [-0.42, 0.02]), (Light, [-0.35, -0.5], [-0.15, -0.75], [0.05, -0.55], [-0.15, -0.35])], []),
        // A cave mouth.
        "cave" => mark!(0x6B5A48, [(Full, [-0.95, 0.75], [-0.75, -0.2], [-0.3, -0.8], [0.3, -0.8], [0.75, -0.2], [0.95, 0.75]), (Ink, [-0.45, 0.75], [-0.4, 0.1], [0.0, -0.3], [0.4, 0.1], [0.45, 0.75])], []),
        // Something a newer server knows and this map does not: a plain ring.
        _ => mark!(0xB08A5A, [(Full, [-0.7, 0.0], [-0.5, -0.5], [0.0, -0.7], [0.5, -0.5], [0.7, 0.0], [0.5, 0.5], [0.0, 0.7], [-0.5, 0.5])], []),
    }
}

/// The colour a kind is drawn in.
pub fn color(kind: &str) -> Color {
    Color::hex(mark_of(kind).color, 1.0)
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t, a.a)
}

/// The grey a colour goes under ground.
pub fn buried(c: Color) -> Color {
    let grey = c.r * 0.30 + c.g * 0.59 + c.b * 0.11;
    let g = 0.36 + grey * 0.28;
    Color::rgba(g, g * 0.985, g * 0.95, c.a * 0.78)
}

/// Draws `kind` around `(x, y)`, `r` pixels from middle to edge.
pub fn draw(list: &mut DrawList, kind: &str, x: f32, y: f32, r: f32, look: Look) {
    draw_tinted(list, kind, x, y, r, look, None);
}

/// [`draw`] with a colour of its own: the obelisks differ only in theirs.
pub fn draw_tinted(list: &mut DrawList, kind: &str, x: f32, y: f32, r: f32, look: Look, color: Option<Color>) {
    let mark = mark_of(kind);
    let base = color.unwrap_or(Color::hex(mark.color, 1.0));
    let ink = match look {
        Look::Open => INK,
        Look::Below => Color::hex(0x4A4640, 0.72),
        Look::Had => INK.with_alpha(0.30),
        Look::Off => INK.with_alpha(0.55),
    };
    let tone = |t: Tone| {
        let c = match t {
            Tone::Full => base,
            Tone::Dark => mix(base, Color::hex(0x000000, 1.0), 0.32),
            Tone::Light => mix(base, Color::hex(0xFFFFFF, 1.0), 0.48),
            Tone::Ink => INK,
        };
        match look {
            Look::Open => c,
            Look::Below => buried(c),
            Look::Had => mix(c, PAPER, 0.55).with_alpha(0.42),
            Look::Off => c.with_alpha(0.0),
        }
    };
    let at = |p: [f32; 2]| [x + p[0] * r, y + p[1] * r];
    let line = (r * 0.17).clamp(1.0, 1.8);
    let mut out: Vec<[TriVert; 3]> = Vec::with_capacity(48);
    // Each outline is the same shape a line's width larger, behind the fills.
    for (_, shape) in mark.fills.iter().filter(|_| look != Look::Off) {
        let n = shape.len() as f32;
        let (mx, my) = shape.iter().fold((0.0, 0.0), |(a, b), p| (a + p[0] / n, b + p[1] / n));
        let grown: Vec<[f32; 2]> = shape
            .iter()
            .map(|p| {
                let (dx, dy) = (p[0] - mx, p[1] - my);
                let k = 1.0 + line / (dx.hypot(dy) * r).max(1.0);
                at([mx + dx * k, my + dy * k])
            })
            .collect();
        fan(&mut out, &grown, ink);
    }
    for (t, shape) in mark.fills {
        let color = tone(*t);
        if color.a > 0.0 {
            fan(&mut out, &shape.iter().map(|&p| at(p)).collect::<Vec<_>>(), color);
        }
    }
    if look == Look::Off {
        for (_, shape) in mark.fills {
            stroke(&mut out, &shape.iter().chain(shape.first()).map(|&p| at(p)).collect::<Vec<_>>(), 1.0, ink);
        }
    }
    for s in mark.strokes {
        stroke(&mut out, &s.iter().map(|&p| at(p)).collect::<Vec<_>>(), line * 0.85, ink);
    }
    list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris: out });
}

fn fan(out: &mut Vec<[TriVert; 3]>, p: &[[f32; 2]], c: Color) {
    let v = |q: [f32; 2]| TriVert::new(q[0], q[1], 0.0, 0.0, c);
    for i in 1..p.len().saturating_sub(1) {
        out.push([v(p[0]), v(p[i]), v(p[i + 1])]);
    }
}

fn stroke(out: &mut Vec<[TriVert; 3]>, p: &[[f32; 2]], width: f32, c: Color) {
    let v = |x: f32, y: f32| TriVert::new(x, y, 0.0, 0.0, c);
    for s in p.windows(2) {
        let (dx, dy) = (s[1][0] - s[0][0], s[1][1] - s[0][1]);
        let len = dx.hypot(dy).max(1e-3);
        let (nx, ny) = (-dy / len * width * 0.5, dx / len * width * 0.5);
        let (a, b, e, d) = (v(s[0][0] + nx, s[0][1] + ny), v(s[1][0] + nx, s[1][1] + ny), v(s[1][0] - nx, s[1][1] - ny), v(s[0][0] - nx, s[0][1] - ny));
        out.push([a, b, e]);
        out.push([a, e, d]);
    }
}

/// One place something is, on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Index into the caller's list of kinds.
    pub kind: usize,
    pub at: [f32; 2],
    pub count: u32,
    pub look: Look,
}

/// Lays `spots` out so that no two marks touch. Spots of one kind and look that share a square of
/// `cell` pixels are one mark in their middle, with their counts added; `origin` is a point fixed
/// on the map, so the squares, and with them the marks, stay put while it is dragged. The rarest
/// kind goes down first and keeps its true place; a later mark that would touch one steps just
/// clear of it, and one with no room at all is left out until the map is zoomed in.
pub fn settle(spots: &[Spot], cell: f32, origin: [f32; 2]) -> Vec<Spot> {
    let cell = cell.max(1.0);
    let square = |p: [f32; 2]| (((p[0] - origin[0]) / cell).floor() as i32, ((p[1] - origin[1]) / cell).floor() as i32);
    // Look before kind: what the player can still reach comes before what they have.
    let mut merged: HashMap<(i32, i32, usize, Look), (f32, f32, u32)> = HashMap::new();
    let mut total: HashMap<usize, u32> = HashMap::new();
    for s in spots {
        let (cx, cy) = square(s.at);
        let m = merged.entry((cx, cy, s.kind, s.look)).or_insert((0.0, 0.0, 0));
        let n = s.count.max(1);
        m.0 += (s.at[0] - origin[0]) * n as f32;
        m.1 += (s.at[1] - origin[1]) * n as f32;
        m.2 += n;
        *total.entry(s.kind).or_default() += n;
    }
    let mut order: Vec<_> = merged.into_iter().collect();
    order.sort_by_key(|&((cx, cy, kind, look), (_, _, n))| (look, total[&kind], kind, std::cmp::Reverse(n), cy, cx));
    let apart = cell * APART;
    let mut placed: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    let mut out: Vec<Spot> = Vec::with_capacity(order.len());
    for ((_, _, kind, look), (sx, sy, n)) in order {
        let true_place = [origin[0] + sx / n as f32, origin[1] + sy / n as f32];
        // Its true place, then two rings of eight around it.
        let steps = [1.0f32, 1.7].into_iter().flat_map(|r| (0..8).map(move |i| (r, i as f32 * std::f32::consts::FRAC_PI_4)));
        let mut touched = None;
        let mut free = |p: [f32; 2]| {
            let (cx, cy) = square(p);
            let hit = (-1..=1)
                .flat_map(|dy| (-1..=1).map(move |dx| (cx + dx, cy + dy)))
                .filter_map(|c| placed.get(&c))
                .flatten()
                .copied()
                .find(|&i| (out[i].at[0] - p[0]).hypot(out[i].at[1] - p[1]) < apart);
            touched = touched.or(hit.filter(|&i| out[i].kind == kind && out[i].look == look));
            hit.is_none()
        };
        let at = std::iter::once(true_place).chain(steps.map(|(r, a)| [true_place[0] + a.cos() * r * apart, true_place[1] + a.sin() * r * apart])).find(|&p| free(p));
        match (at, touched) {
            // It would only crowd its own kind: it is counted there.
            (Some(p), Some(i)) if p != true_place => out[i].count += n,
            (Some(at), _) => {
                placed.entry(square(at)).or_default().push(out.len());
                out.push(Spot { kind, at, count: n, look });
            }
            (None, Some(i)) => out[i].count += n,
            (None, None) => {}
        }
    }
    out
}

/// How far apart two marks' middles are at least, in squares: no mark is wider than this.
const APART: f32 = 0.90;

/// A mark's half-width for `count` things in it, in a square of `cell` pixels.
pub fn radius(count: u32, cell: f32) -> f32 {
    cell * (0.33 + 0.026 * (count.max(1) as f32).ln()).min(0.45)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_kind_has_its_own_shape_and_its_own_colour() {
        let shape = |k: &str| {
            let m = mark_of(k);
            format!("{:?} {:?}", m.fills.iter().map(|f| f.1).collect::<Vec<_>>(), m.strokes)
        };
        let shapes: HashSet<String> = KINDS.iter().map(|k| shape(k)).collect();
        assert_eq!(shapes.len(), KINDS.len(), "two kinds share a silhouette");
        for (i, a) in KINDS.iter().enumerate() {
            assert_ne!(shape(a), shape("nothing"), "{a} has no mark");
            for b in &KINDS[i + 1..] {
                let (x, y) = (color(a), color(b));
                let apart = (x.r - y.r).abs() + (x.g - y.g).abs() + (x.b - y.b).abs();
                assert!(apart > 0.10, "{a} and {b} are the same colour");
            }
        }
    }

    #[test]
    fn marks_stay_inside_their_square_box() {
        for k in KINDS.iter().chain(&["cave"]) {
            let m = mark_of(k);
            for p in m.fills.iter().flat_map(|f| f.1).chain(m.strokes.iter().copied().flatten()) {
                assert!(p[0].abs() <= 1.03 && p[1].abs() <= 1.03, "{k} reaches {p:?}");
            }
        }
    }

    #[test]
    fn crowded_marks_never_touch_and_none_is_lost_while_there_is_room() {
        // Five kinds on one spot.
        let spots: Vec<Spot> = (0..5).map(|kind| Spot { kind, at: [100.0, 100.0], count: 1 + kind as u32, look: Look::Open }).collect();
        let out = settle(&spots, 14.0, [3.0, 5.0]);
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].kind, 0, "the rarest keeps the true place");
        for (i, a) in out.iter().enumerate() {
            assert!((a.at[0] - 100.0).hypot(a.at[1] - 100.0) < 28.0);
            for b in &out[i + 1..] {
                let d = (a.at[0] - b.at[0]).hypot(a.at[1] - b.at[1]);
                assert!(d >= 14.0 * APART - 0.01, "{a:?} touches {b:?}");
                assert!(radius(9_999, 14.0) + radius(9_999, 14.0) <= 14.0 * APART + 0.01);
            }
        }
    }

    #[test]
    fn a_kind_is_one_mark_per_square_and_what_the_player_has_stays_apart() {
        let s = |x: f32, look| Spot { kind: 0, at: [x, 1.0], count: 2, look };
        let out = settle(&[s(1.0, Look::Open), s(2.0, Look::Open), s(3.0, Look::Had)], 14.0, [0.0, 0.0]);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].count, out[0].look), (4, Look::Open));
        assert_eq!((out[1].count, out[1].look), (2, Look::Had));
    }

    #[test]
    fn dragging_the_map_drags_the_marks_with_it() {
        let spots: Vec<Spot> = (0..60).map(|i| Spot { kind: i % 4, at: [(i * 37 % 200) as f32, (i * 53 % 200) as f32], count: 1, look: Look::Open }).collect();
        let still = settle(&spots, 14.0, [0.0, 0.0]);
        let moved: Vec<Spot> = spots.iter().map(|s| Spot { at: [s.at[0] + 64.0, s.at[1] - 32.0], ..*s }).collect();
        for (a, b) in still.iter().zip(settle(&moved, 14.0, [64.0, -32.0])) {
            assert_eq!((a.kind, a.count), (b.kind, b.count));
            assert!((a.at[0] + 64.0 - b.at[0]).abs() < 0.01 && (a.at[1] - 32.0 - b.at[1]).abs() < 0.01);
        }
    }

    #[test]
    fn under_ground_is_grey_whatever_the_colour() {
        for k in KINDS {
            let c = buried(color(k));
            assert!((c.r - c.b).abs() < 0.05 && c.a < 1.0, "{k} keeps colour under ground");
        }
    }
}
