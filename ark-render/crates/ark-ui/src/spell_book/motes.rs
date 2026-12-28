//! Wisps, embers and sparks in the world around a Dino Book's seal, in stages.
//!
//! Every mote is a pure function of its seed and the stage's clock, projected onto the HUD canvas as a
//! soft sprite or a tapered streak. Light only adds (its colour already carries its strength, because the
//! canvas's additive blend ignores alpha). Nothing here covers the scene: the canvas is not lit by the
//! world, so dust is stock's own particles.

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextureRef, TriVert};

/// The dino's own symbol, which is what learning it is made of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Symbol {
    /// The species' picture; it draws nothing until ARK has it loaded.
    pub icon: TextureRef,
    /// The species' seed: its pace, its direction and which of its kind's ways of moving it has.
    pub species: u64,
    pub life: Life,
    /// 1 to 5 by level: how much of it there is.
    pub rank: u8,
}

/// How a creature lives, as ARK's own class flags say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Life {
    Flies,
    Swims,
    /// Walks and eats meat.
    Hunts,
    /// Walks and does not.
    #[default]
    Grazes,
}

/// The ways a symbol moves round its dino. A species always moves the same way, and one that suits it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gait {
    /// Two upright wheels beating at its sides: flyers.
    Wings,
    /// One ring rolling up and down like a swimmer's back: water creatures.
    Swim,
    /// Circling wide and darting in at the skin: a hunter.
    Pounce,
    /// Winding up the body from its feet: a hunter.
    Coil,
    /// Stamped down onto the ground, one after another: a grazer.
    Tread,
    /// Three tilted rings turning through each other: a grazer.
    Armillary,
}

impl Symbol {
    pub fn gait(self) -> Gait {
        let either = |a, b| if hash(self.species, 0, 89) < 0.5 { a } else { b };
        match self.life {
            Life::Flies => Gait::Wings,
            Life::Swims => Gait::Swim,
            Life::Hunts => either(Gait::Pounce, Gait::Coil),
            Life::Grazes => either(Gait::Tread, Gait::Armillary),
        }
    }
}

/// What is happening at the seal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MoteStage {
    /// Waiting for the click: a slow drift off the seal and a path of motes from the book to it.
    Aim { from: [f32; 3] },
    /// Reading a dino: its own symbol moving round its body (`pos` its middle, `height_uu` half its
    /// height), more of it, faster and brighter the further it is.
    Learn { progress: f32, height_uu: f32, symbol: Symbol },
    /// Read: the symbols draw together into one, which flashes and lifts away.
    Learned { height_uu: f32, symbol: Symbol },
    /// Pinged with the book in hand: one small band of the symbol runs up the body from feet to head.
    Scan { progress: f32, height_uu: f32, symbol: Symbol },
    /// A dino on its way: wisps wind up over the seal, then it lands (at [`LANDING_S`]).
    Arrive,
    /// A dino taken back: it comes apart into sparks that stream into the book.
    Store { into: [f32; 3] },
    /// The holder's own book and hands; `pos` is the middle of the pages, `right` and `up` the camera's.
    Hands { right: [f32; 3], up: [f32; 3], palm: [f32; 3], ahead: [f32; 3], open: f32, channel: f32, cast: f32, snap: Option<f32>, reading: Option<[f32; 3]> },
}

/// Seconds after the cast starts at which the server's dino appears and lands.
pub const LANDING_S: f32 = 0.82;

#[derive(Clone, Copy, Debug)]
pub struct Motes {
    pub stage: MoteStage,
    /// Centre of the seal on the ground.
    pub pos: [f32; 3],
    pub radius_uu: f32,
    /// The seal's light, sRGB.
    pub color: [f32; 3],
    pub seed: u64,
    pub time_s: f32,
}

/// Row-vector view-projection, as `UCanvas` holds it.
pub type ViewProjection = [[f32; 4]; 4];

const EMBER: [f32; 3] = [1.0, 0.5, 0.12];
const WHITE: [f32; 3] = [1.0, 0.97, 0.9];
const TAU: f32 = core::f32::consts::TAU;
const NEAR_W: f32 = 12.0;
/// Lights this close together share one answer about being in view.
const SIGHT_BLOCK: f32 = 60.0;
/// A sprite never covers more than this share of the screen's height, however close it passes.
const MAX_SPRITE: f32 = 0.06;

fn hash(seed: u64, i: u64, k: u64) -> f32 {
    let mut x = seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ k.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^= x >> 33;
    (x >> 40) as f32 / (1u64 << 24) as f32
}

fn ease(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

struct Painter<'a> {
    list: &'a mut DrawList,
    vp: ViewProjection,
    light: Vec<[([f32; 2], Color); 3]>,
    /// The scraps of old paper the symbols are inked on, over the light.
    paper: Vec<[([f32; 2], Color); 3]>,
    /// Symbols, drawn in ink over their paper.
    inks: Vec<[TriVert; 3]>,
    icon: TextureRef,
    seen: &'a dyn Fn([f32; 3]) -> bool,
    /// What `seen` answered for each block of the world this frame, since each answer is a trace.
    known: std::collections::HashMap<[i32; 3], bool>,
}

impl Painter<'_> {
    /// Screen position and pixels per world unit, or `None` behind the eye.
    fn project(&self, p: [f32; 3]) -> Option<([f32; 2], f32)> {
        let m = &self.vp;
        let at = |c: usize| p[0] * m[0][c] + p[1] * m[1][c] + p[2] * m[2][c] + m[3][c];
        let w = at(3);
        if !(w > NEAR_W) {
            return None;
        }
        let s = [(at(0) / w * 0.5 + 0.5) * self.list.clip_x, (0.5 - at(1) / w * 0.5) * self.list.clip_y];
        let x_scale = (m[0][0].powi(2) + m[1][0].powi(2) + m[2][0].powi(2)).sqrt();
        (s[0].is_finite() && s[1].is_finite()).then_some((s, x_scale / w * 0.5 * self.list.clip_x))
    }

    /// Whether the light at `p` is in view rather than behind a wall or a creature.
    fn sees(&mut self, p: [f32; 3]) -> bool {
        let seen = self.seen;
        *self.known.entry(p.map(|v| (v / SIGHT_BLOCK).floor() as i32)).or_insert_with(|| seen(p))
    }

    /// A round soft sprite: `centre` in the middle, `rim` at its edge.
    fn disc(out: &mut Vec<[([f32; 2], Color); 3]>, c: [f32; 2], r: f32, centre: Color, rim: Color) {
        const SIDES: usize = 9;
        let at = |i: usize| {
            let a = i as f32 / SIDES as f32 * TAU;
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        };
        for i in 0..SIDES {
            out.push([(c, centre), (at(i), rim), (at(i + 1), rim)]);
        }
    }

    fn lit(color: [f32; 3], strength: f32) -> Color {
        let s = strength.clamp(0.0, 1.0);
        Color::rgba(color[0] * s, color[1] * s, color[2] * s, 1.0)
    }

    /// Broad coloured light with no core, brightest in the middle.
    fn haze(&mut self, p: [f32; 3], size_uu: f32, color: [f32; 3], strength: f32) {
        if self.sees(p) {
            self.wash(p, size_uu, color, strength);
        }
    }

    /// [`Self::haze`] with no trace: for light that shines out of a body, which hides its own middle.
    fn wash(&mut self, p: [f32; 3], size_uu: f32, color: [f32; 3], strength: f32) {
        let Some((s, px)) = self.project(p) else { return };
        let r = (size_uu * px).min(self.list.clip_y * MAX_SPRITE * 2.5);
        Self::disc(&mut self.light, s, r, Self::lit(color, strength), Color::rgba(0.0, 0.0, 0.0, 1.0));
    }

    /// A point of light: a tight hot core inside a wide faint halo.
    fn glow(&mut self, p: [f32; 3], size_uu: f32, color: [f32; 3], strength: f32) {
        if strength <= 0.01 || !self.sees(p) {
            return;
        }
        let Some((s, px)) = self.project(p) else { return };
        let r = (size_uu * px).min(self.list.clip_y * MAX_SPRITE);
        let black = Color::rgba(0.0, 0.0, 0.0, 1.0);
        // The canvas is drawn after the game's bloom, so each light carries its own.
        Self::disc(&mut self.light, s, (r * 7.0).max(3.0), Self::lit(color, strength * 0.12), black);
        Self::disc(&mut self.light, s, (r * 3.2).max(2.0), Self::lit(color, strength * 0.4), black);
        Self::disc(&mut self.light, s, r.max(1.0), Self::lit(lerp(color, WHITE, 0.55), strength), black);
    }

    /// Light drawn out along the way it came, from `tail` to `head`.
    fn streak(&mut self, tail: [f32; 3], head: [f32; 3], size_uu: f32, color: [f32; 3], strength: f32) {
        if strength <= 0.01 || !self.sees(head) {
            return;
        }
        let (Some((a, _)), Some((b, px))) = (self.project(tail), self.project(head)) else { return };
        let r = (size_uu * px).min(self.list.clip_y * MAX_SPRITE).max(0.8);
        let d = [b[0] - a[0], b[1] - a[1]];
        let len = d[0].hypot(d[1]).max(1e-3);
        let n = [-d[1] / len * r, d[0] / len * r];
        let black = Color::rgba(0.0, 0.0, 0.0, 1.0);
        let hot = Self::lit(color, strength);
        for side in [1.0, -1.0] {
            self.light.push([(a, black), ([b[0] + n[0] * side, b[1] + n[1] * side], black), (b, hot)]);
        }
        self.glow(head, size_uu, color, strength);
    }

    /// One continuous band of light along `points`, thin and faint at the first, bright at the last.
    fn ribbon(&mut self, points: &[[f32; 3]], size_uu: f32, color: [f32; 3], strength: f32) {
        if strength <= 0.01 || !points.last().is_some_and(|&head| self.sees(head)) {
            return;
        }
        let Some(on_screen) = points.iter().map(|&p| self.project(p)).collect::<Option<Vec<_>>>() else { return };
        let black = Color::rgba(0.0, 0.0, 0.0, 1.0);
        let last = on_screen.len() - 1;
        // Each point's two edges and its centre, so neighbouring pieces share them exactly.
        let row = |i: usize, spread: f32, share: f32| {
            let (s, px) = on_screen[i];
            let (a, b) = (on_screen[i.saturating_sub(1)].0, on_screen[(i + 1).min(last)].0);
            let d = [b[0] - a[0], b[1] - a[1]];
            let len = d[0].hypot(d[1]).max(1e-3);
            let f = i as f32 / last as f32;
            let r = (size_uu * px * (0.3 + 1.1 * f)).min(self.list.clip_y * MAX_SPRITE).max(0.8) * spread;
            let strength = strength * share;
            let n = [-d[1] / len * r, d[0] / len * r];
            ([s[0] + n[0], s[1] + n[1]], s, [s[0] - n[0], s[1] - n[1]], Self::lit(color, strength * f * f), Self::lit(lerp(color, WHITE, 0.6), strength * f * f * f))
        };
        // A broad faint band for the bloom, then the thread of light inside it.
        for (spread, share) in [(4.5, 0.25), (1.0, 1.0)] {
        let rows: Vec<_> = (0..=last).map(|i| row(i, spread, share)).collect();
        for pair in rows.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let mid = |r: &([f32; 2], [f32; 2], [f32; 2], Color, Color)| (r.1, Color::rgba((r.3.r + r.4.r).min(1.0), (r.3.g + r.4.g).min(1.0), (r.3.b + r.4.b).min(1.0), 1.0));
            for (edge_a, edge_b) in [(a.0, b.0), (a.2, b.2)] {
                self.light.push([(edge_a, black), (edge_b, black), mid(b)]);
                self.light.push([(edge_a, black), mid(b), mid(a)]);
            }
        }
        }
        self.glow(points[last], size_uu, color, strength);
    }

    /// An even, glowing line through `points`, for drawn script.
    fn thread(&mut self, points: &[[f32; 3]], width_uu: f32, color: [f32; 3], strength: f32) {
        if strength <= 0.01 || !points.first().is_some_and(|&p| self.sees(p)) {
            return;
        }
        let black = Color::rgba(0.0, 0.0, 0.0, 1.0);
        for pair in points.windows(2) {
            let (Some((a, _)), Some((b, px))) = (self.project(pair[0]), self.project(pair[1])) else { continue };
            let d = [b[0] - a[0], b[1] - a[1]];
            let len = d[0].hypot(d[1]).max(1e-3);
            // The bloom round it, then the line itself.
            for (spread, share) in [(4.0, 0.3), (1.0, 1.0)] {
                let r = (width_uu * px * spread).max(0.7 * spread);
                let n = [-d[1] / len * r, d[0] / len * r];
                let hot = Self::lit(lerp(color, WHITE, 0.25), strength * share);
                for side in [1.0, -1.0] {
                    let (ea, eb) = ([a[0] + n[0] * side, a[1] + n[1] * side], [b[0] + n[0] * side, b[1] + n[1] * side]);
                    self.light.push([(ea, black), (eb, black), (b, hot)]);
                    self.light.push([(ea, black), (b, hot), (a, hot)]);
                }
            }
        }
    }

    fn finish(self) {
        if !self.light.is_empty() {
            let tris = self.light.into_iter().map(|t| t.map(|(at, color)| TriVert::new(at[0], at[1], 0.0, 0.0, color))).collect();
            self.list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Additive, tris });
        }
        if !self.paper.is_empty() {
            let tris = self.paper.into_iter().map(|t| t.map(|(at, color)| TriVert::new(at[0], at[1], 0.0, 0.0, color))).collect();
            self.list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris });
        }
        if !self.inks.is_empty() {
            self.list.cmds.push(DrawCmd::Triangle { tex: self.icon, blend: BlendMode::Translucent, tris: self.inks });
        }
    }
}

/// One symbol in the world: a warm light, a scrap of old paper and the symbol inked on it. `turn`
/// is how far it faces away, which narrows it.
fn stamp(p: &mut Painter<'_>, at: [f32; 3], size_uu: f32, turn: f32, color: [f32; 3], alpha: f32) {
    if alpha <= 0.02 || !p.sees(at) {
        return;
    }
    let Some((s, px)) = p.project(at) else { return };
    let r = (size_uu * px).min(p.list.clip_y * MAX_SPRITE * 2.0).max(4.0);
    Painter::disc(&mut p.light, s, r * 1.9, Painter::lit(color, 0.5 * alpha), Color::rgba(0.0, 0.0, 0.0, 1.0));
    let squash = 0.4 + 0.6 * turn.cos().abs();
    // A ragged round: each corner its own distance out, browned towards the rim.
    const SIDES: usize = 14;
    let rim = |i: usize| {
        let a = (i % SIDES) as f32 / SIDES as f32 * TAU;
        let out = r * (1.08 + 0.16 * hash(17, (i % SIDES) as u64, 5));
        [s[0] + a.cos() * out * squash, s[1] + a.sin() * out]
    };
    let (middle, edge) = (Color::rgba(0.93, 0.83, 0.62, alpha), Color::rgba(0.62, 0.47, 0.28, alpha));
    for i in 0..SIDES {
        p.paper.push([(s, middle), (rim(i), edge), (rim(i + 1), edge)]);
    }
    let v = |x: f32, y: f32| TriVert::new(s[0] + (x * 2.0 - 1.0) * r * squash, s[1] + (y * 2.0 - 1.0) * r, x, y, Color::rgba(0.17, 0.1, 0.05, alpha));
    p.inks.push([v(0.0, 0.0), v(1.0, 0.0), v(1.0, 1.0)]);
    p.inks.push([v(0.0, 0.0), v(1.0, 1.0), v(0.0, 1.0)]);
}

/// Where symbol `i` of `n` is, from the dino's middle, after `spin` radians of the reading and `t`
/// seconds; with how far it faces away and how much of it shows.
fn seat(symbol: Symbol, i: u64, n: u64, spin: f32, t: f32, r: f32, h: f32) -> ([f32; 3], f32, f32) {
    let way = if symbol.species & 0x100 == 0 { 1.0 } else { -1.0 };
    let pace = 0.75 + 0.6 * hash(symbol.species, 0, 90);
    let (share, spin) = (i as f32 / n.max(1) as f32, spin * way * pace);
    let round = |a: f32, r: f32, z: f32| [a.cos() * r, a.sin() * r, z];
    match symbol.gait() {
        Gait::Armillary => {
            let ring = i % 3;
            let a = share * TAU * 3.0 + ring as f32 * 0.7 + spin;
            let tilt = [0.0f32, 0.95, -0.95][ring as usize];
            let (x, y, z) = (a.cos() * r, a.sin() * r * tilt.cos(), a.sin() * h * 0.9 * tilt.sin());
            let yaw = ring as f32 * TAU / 3.0;
            ([x * yaw.cos() - y * yaw.sin(), x * yaw.sin() + y * yaw.cos(), z], a, 1.0)
        }
        Gait::Coil => {
            let u = (share + t * 0.14 * pace).fract();
            let a = u * TAU * 2.0 + spin + (i % 2) as f32 * core::f32::consts::PI;
            (round(a, r * (1.05 - 0.3 * u), h * (2.2 * u - 1.0)), a, ease(0.0, 0.12, u) * (1.0 - ease(0.85, 1.0, u)))
        }
        Gait::Pounce => {
            let a = share * TAU + spin * 0.25;
            let phase = (t * 0.9 * pace + hash(symbol.species, i, 91)).fract();
            let dart = if phase < 0.3 { (phase / 0.3 * core::f32::consts::PI).sin() } else { 0.0 };
            (round(a, r * (1.3 - 0.65 * dart), (hash(symbol.species, i, 92) - 0.5) * h * 1.5), a * 0.3, 1.0)
        }
        Gait::Swim => {
            let a = share * TAU + spin * 0.6;
            (round(a, r, h * 0.65 * (a * 3.0 + t * 3.0 * pace * way).sin()), a, 1.0)
        }
        Gait::Wings => {
            let side = (i % 2) as f32 * core::f32::consts::PI + t * 0.5 * way;
            let a = (i / 2) as f32 / n.div_ceil(2) as f32 * TAU + spin;
            let along = a.cos() * h * 0.75;
            let mut at = round(side, r, a.sin() * h * 0.75);
            at[0] -= side.sin() * along;
            at[1] += side.cos() * along;
            (at, side, 1.0)
        }
        Gait::Tread => {
            let a = share * TAU + spin * 0.2;
            let phase = (t * 0.7 * pace + share * 3.0).fract();
            let up = 1.0 - ease(0.0, 0.3, phase);
            let out = 1.0 + 0.18 * (i % 2) as f32;
            (round(a, r * out, -h * 0.9 + h * 1.5 * up * up), 0.0, ease(0.0, 0.1, phase) * (1.0 - 0.6 * ease(0.7, 1.0, phase)))
        }
    }
}

/// How many symbols a finished reading of this rank has.
fn most(rank: u8) -> u64 {
    4 + 2 * u64::from(rank.clamp(1, 5))
}

/// Where the reading has spun to; progress rises with the clock, so its square spins ever faster.
fn spun(m: &Motes, k: f32) -> f32 {
    m.time_s * 0.7 + k * k * 8.0
}

fn circling(p: &mut Painter<'_>, m: &Motes, symbol: Symbol, k: f32, height: f32) {
    let n = most(symbol.rank);
    let live = 2 + ((n - 2) as f32 * k).round() as u64;
    let (spin, size) = (spun(m, k), m.radius_uu * (0.15 + 0.04 * k));
    // Each leaves the line it came by, so the species' way of moving is drawn in the air; the higher
    // the level, the longer the line.
    let past = 0.45 + 0.12 * f32::from(symbol.rank);
    for i in 0..live {
        let at = |back: f32| seat(symbol, i, n, spin - back * 1.1, m.time_s - back, m.radius_uu, height);
        let (here, turn, show) = at(0.0);
        let line: [[f32; 3]; 16] = core::array::from_fn(|j| add(m.pos, at(past * (1.0 - j as f32 / 15.0)).0));
        // A symbol that has just come round again has no line from where it was.
        if line.windows(2).all(|w| distance(w[0], w[1]) < m.radius_uu * 0.8) {
            for (from, part) in [(0, 0.25), (5, 0.5), (10, 0.85)] {
                p.thread(&line[from..from + 6], size * 0.035, m.color, part * show * (0.5 + 0.5 * k));
            }
        }
        stamp(p, add(m.pos, here), size, turn, m.color, show * (0.7 + 0.3 * k));
    }
    // And a small ring over the head, turning against the rest.
    if symbol.rank >= 4 {
        for i in 0..10u64 {
            let a = i as f32 / 10.0 * TAU - spin * 0.8;
            let at = [a.cos() * m.radius_uu * 0.6, a.sin() * m.radius_uu * 0.6, height * 1.15];
            stamp(p, add(m.pos, at), size * 0.5, a, m.color, ease(0.3, 0.8, k));
        }
    }
    // What is being learned stands over it, inking in.
    let crown = add(m.pos, [0.0, 0.0, height * 1.55]);
    stamp(p, crown, m.radius_uu * (0.24 + 0.04 * f32::from(symbol.rank)), 0.0, m.color, ease(0.1, 1.0, k));
    if p.sees(add(m.pos, [0.0, 0.0, height * 1.3])) {
        p.wash(m.pos, m.radius_uu * 0.9, m.color, 0.2 * k * k);
    }
}

fn learned(p: &mut Painter<'_>, m: &Motes, symbol: Symbol, height: f32) {
    /// When the symbols have drawn together.
    const IN: f32 = 0.45;
    let t = m.time_s;
    // Up clear of the body first, then together: the body would hide them closing in on it.
    let (lifted, drawn) = (ease(0.0, IN * 0.6, t), ease(IN * 0.35, IN, t));
    let n = most(symbol.rank);
    for i in 0..n {
        let (at, turn, show) = seat(symbol, i, n, spun(m, 1.0) + t * 5.0, m.time_s, m.radius_uu, height);
        let at = [at[0] * (1.0 - drawn), at[1] * (1.0 - drawn), at[2] + (height * 1.35 - at[2]) * lifted];
        stamp(p, add(m.pos, at), m.radius_uu * 0.19, turn, m.color, show.max(lifted) * (1.0 - ease(IN - 0.1, IN, t)));
    }
    let rise = ease(IN, 1.3, t);
    let one = add(m.pos, [0.0, 0.0, height * (1.35 + 0.8 * rise)]);
    stamp(p, one, m.radius_uu * (0.4 + 0.3 * ease(IN - 0.1, IN + 0.3, t)), 0.0, lerp(m.color, WHITE, 0.3), ease(IN - 0.1, IN, t) * (1.0 - ease(0.9, 1.35, t)));
    let flash = ease(IN - 0.12, IN, t) * (1.0 - ease(IN, IN + 0.5, t));
    if flash > 0.01 && p.sees(add(m.pos, [0.0, 0.0, height * 1.3])) {
        p.wash(m.pos, m.radius_uu * 1.2, lerp(m.color, WHITE, 0.5), 0.9 * flash);
    }
    for i in 0..60u64 {
        let age = (t - IN) / (0.5 + 0.5 * hash(m.seed, i, 63));
        if !(0.0..1.0).contains(&age) {
            continue;
        }
        let (a, rise) = (hash(m.seed, i, 64) * TAU, hash(m.seed, i, 65) * 2.0 - 0.6);
        let at = |age: f32| {
            let d = m.radius_uu * (0.3 + 1.6 * (1.0 - (1.0 - age) * (1.0 - age)));
            add(m.pos, [a.cos() * d, a.sin() * d, rise * d * 0.7])
        };
        p.streak(at((age - 0.1).max(0.0)), at(age), 1.6, if i % 3 == 0 { WHITE } else { m.color }, 1.0 - age);
    }
}

/// A ping's quick reading: a few of the symbol sweeping up once and a blink of light.
fn scan(p: &mut Painter<'_>, m: &Motes, k: f32, height: f32) {
    let z = height * (2.0 * ease(0.0, 0.85, k) - 1.0);
    let gone = ease(0.85, 1.0, k);
    for i in 0..5u64 {
        let a = i as f32 / 5.0 * TAU + m.time_s * 4.0;
        let out = m.radius_uu * (1.0 + 0.3 * gone);
        stamp(p, add(m.pos, [a.cos() * out, a.sin() * out, z]), m.radius_uu * 0.13, a, m.color, 1.0 - gone);
    }
    // The line the band reads at, closed right round.
    let ring: [[f32; 3]; 25] = core::array::from_fn(|n| {
        let a = n as f32 / 24.0 * TAU;
        add(m.pos, [a.cos() * m.radius_uu, a.sin() * m.radius_uu, z - m.radius_uu * 0.1])
    });
    p.thread(&ring, m.radius_uu * 0.006, m.color, 0.9 * (1.0 - gone));
    let flash = ease(0.82, 0.9, k) * (1.0 - ease(0.9, 1.0, k));
    if flash > 0.01 && p.sees(add(m.pos, [0.0, 0.0, height * 1.3])) {
        p.wash(m.pos, m.radius_uu * 0.9, lerp(m.color, WHITE, 0.5), 0.6 * flash);
    }
}

/// Embers lifting off the seal and dying: `count` of them, each on its own loop.
fn embers(p: &mut Painter<'_>, m: &Motes, count: u64, height: f32, strength: f32) {
    for i in 0..count {
        let life = 1.3 + 1.4 * hash(m.seed, i, 1);
        let age = (m.time_s / life + hash(m.seed, i, 2)).fract();
        let a = hash(m.seed, i, 3) * TAU;
        let r = m.radius_uu * (0.25 + 0.7 * hash(m.seed, i, 4).sqrt());
        let at = |age: f32| {
            let sway = (age * 7.0 + a * 3.0).sin() * 9.0;
            add(m.pos, [a.cos() * r + sway, a.sin() * r - sway * 0.6, 4.0 + height * age * (0.5 + hash(m.seed, i, 5))])
        };
        let flicker = 0.65 + 0.35 * (m.time_s * 13.0 + i as f32).sin();
        let fade = ease(0.0, 0.12, age) * (1.0 - ease(0.55, 1.0, age));
        p.streak(at((age - 0.05).max(0.0)), at(age), 1.6 + 1.6 * hash(m.seed, i, 6), EMBER, strength * fade * flicker);
    }
}

/// A wisp `u` of the way along a spiral from the seal's edge to `end`.
fn spiral(m: &Motes, i: u64, u: f32, end: [f32; 3], turns: f32, bulge: f32) -> [f32; 3] {
    let a = hash(m.seed, i, 11) * TAU + u * turns * TAU;
    let r = m.radius_uu * (1.0 - u) * (0.65 + 0.35 * hash(m.seed, i, 12));
    let centre = lerp(m.pos, end, u * u);
    add(centre, [a.cos() * r, a.sin() * r, 6.0 + (u * core::f32::consts::PI).sin() * bulge * hash(m.seed, i, 13)])
}

/// A wisp: a ribbon of its own path behind its head.
fn wisp(p: &mut Painter<'_>, path: impl Fn(f32) -> [f32; 3], head: f32, size: f32, color: [f32; 3], strength: f32) {
    const PARTS: usize = 14;
    let points: [[f32; 3]; PARTS] = core::array::from_fn(|k| path((head - 0.032 * (PARTS - 1 - k) as f32).clamp(0.0, 1.0)));
    p.ribbon(&points, size, color, strength);
}

/// What the book is reading, drawn out of the creature and down into the pages.
fn draw_in(p: &mut Painter<'_>, m: &Motes, from: [f32; 3], open: f32) {
    let t = m.time_s;
    let lift = 0.18 * (from[0] - m.pos[0]).hypot(from[1] - m.pos[1]);
    for i in 0..6u64 {
        let head = (t * 0.6 + i as f32 / 6.0).fract();
        let sway = (hash(m.seed, i, 41) - 0.5) * 120.0;
        let path = |u: f32| {
            let bow = 4.0 * u * (1.0 - u);
            add(lerp(from, m.pos, u), [sway * bow, -sway * bow * 0.5, lift * bow * (0.4 + hash(m.seed, i, 42))])
        };
        // Wide where it leaves the creature, a thread by the time it reaches the eye.
        wisp(p, path, head, 1.6 * (1.0 - head) + 0.12, m.color, open * ease(0.0, 0.2, head) * (1.0 - ease(0.9, 1.0, head)));
    }
}

/// Script rising off the open pages, a knot of light in the casting hand, and the flash of the covers closing.
/// Sizes are centimetres at arm's length, so every mote stays small and the pages stay readable.
fn hands(p: &mut Painter<'_>, m: &Motes, [right, up, ahead]: [[f32; 3]; 3], palm: [f32; 3], [open, channel, cast]: [f32; 3], snap: Option<f32>) {
    let t = m.time_s;
    let along = |from: [f32; 3], x: f32, y: f32, z: f32| core::array::from_fn(|i| from[i] + right[i] * x + up[i] * y + ahead[i] * z);
    if open > 0.05 {
        for i in 0..34u64 {
            let life = 0.9 + 1.1 * hash(m.seed, i, 71);
            let age = (t / life + hash(m.seed, i, 72)).fract();
            let x = (hash(m.seed, i, 73) - 0.5) * 15.0;
            let y = (hash(m.seed, i, 74) - 0.5) * 7.0;
            let at = |age: f32| along(m.pos, x + (age * 6.0 + i as f32).sin() * 0.8, y + age * 9.0, -1.5 - 2.0 * age);
            let fade = ease(0.0, 0.2, age) * (1.0 - ease(0.5, 1.0, age));
            p.streak(at((age - 0.09).max(0.0)), at(age), 0.08 + 0.12 * hash(m.seed, i, 75), m.color, open * fade);
        }
        for i in 0..4u64 {
            let head = (t * 0.45 + i as f32 / 4.0).fract();
            let side = if i % 2 == 0 { 1.0 } else { -1.0 };
            let path = |u: f32| {
                let a = u * TAU * 1.2 + i as f32 * 2.1;
                along(m.pos, side * (8.0 - 5.0 * u) + a.cos() * 1.8, -4.0 + 14.0 * u, -2.0 + a.sin() * 1.8)
            };
            wisp(p, path, head, 0.16, m.color, open * ease(0.0, 0.2, head) * (1.0 - ease(0.7, 1.0, head)));
        }
    }
    if cast > 0.05 {
        // Held just off the palm, towards the eye and above it, where the hand does not hide it.
        let heart = along(palm, 0.0, 2.5, -1.0);
        // A soft envelope round the hand, then the hot point inside it.
        p.haze(heart, 5.0 + 0.5 * (t * 9.0).sin(), m.color, 0.45 * cast);
        p.glow(heart, 0.6 + 0.12 * (t * 17.0).sin(), m.color, cast);
        for i in 0..5u64 {
            let head = (t * 1.3 + i as f32 / 5.0).fract();
            let path = |u: f32| {
                // Each tongue comes in on its own tilted, flattened curl, never a ring.
                let a = u * TAU * 0.7 + hash(m.seed, i, 84) * TAU;
                let tilt = hash(m.seed, i, 85) * TAU;
                let r = (4.0 + 4.0 * hash(m.seed, i, 86)) * (1.0 - u);
                let (x, y) = (a.cos() * r, a.sin() * r * 0.35);
                along(heart, x * tilt.cos() - y * tilt.sin(), x * tilt.sin() + y * tilt.cos() - 3.0 * (1.0 - u), (1.0 - u) * 1.5)
            };
            wisp(p, path, head, 0.2, m.color, cast * ease(0.0, 0.2, head));
        }
        // Thrown out after the dino.
        for i in 0..30u64 {
            let age = (t * 1.7 + hash(m.seed, i, 81)).fract();
            let a = hash(m.seed, i, 82) * TAU;
            let at = |age: f32| {
                let spread = 1.0 + 11.0 * age * hash(m.seed, i, 83);
                along(heart, a.cos() * spread, a.sin() * spread, 75.0 * age)
            };
            let color = if i % 3 == 0 { EMBER } else { m.color };
            p.streak(at((age - 0.07).max(0.0)), at(age), 0.22, color, cast * (1.0 - age));
        }
    }
    // A seal of script turning in the working hand, just off the palm.
    let held = channel.max(cast);
    if held > 0.05 {
        let centre = along(palm, 0.0, if cast > channel { 2.5 } else { 0.0 }, -2.0);
        let turn = t * 1.6;
        let at = |r: f32, a: f32| along(centre, r * a.cos(), r * a.sin(), 0.0);
        let radius = 3.6 + 1.2 * cast;
        for (r, width) in [(radius, 0.11), (radius * 0.68, 0.07)] {
            let ring: [[f32; 3]; 33] = core::array::from_fn(|i| at(r, i as f32 / 32.0 * TAU));
            p.thread(&ring, width, m.color, held);
        }
        for i in 0..6 {
            let a = turn + i as f32 / 6.0 * TAU;
            // A six-pointed lattice inside, and a mark in each sixth of the band.
            p.thread(&[at(radius * 0.68, a), at(radius * 0.68, a + TAU / 3.0)], 0.05, m.color, held * 0.8);
            let b = -turn * 0.7 + i as f32 / 6.0 * TAU;
            p.thread(&[at(radius * 0.74, b), at(radius * 0.94, b + 0.14), at(radius * 0.76, b + 0.27), at(radius * 0.94, b + 0.36)], 0.07, WHITE, held * 0.85);
        }
        if channel > 0.05 && open > 0.5 {
            // Threads running from the pages into the seal.
            for i in 0..3u64 {
                let head = (t * 0.8 + i as f32 / 3.0).fract();
                let path = |u: f32| {
                    let bow = 4.0 * u * (1.0 - u);
                    let from = along(m.pos, (hash(m.seed, i, 95) - 0.5) * 8.0 - 3.0, (hash(m.seed, i, 96) - 0.5) * 6.0, -2.0);
                    add(lerp(from, centre, u), along([0.0; 3], 0.0, (3.0 + i as f32) * bow, -1.5 * bow))
                };
                wisp(p, path, head, 0.14, m.color, channel * ease(0.0, 0.2, head) * (1.0 - ease(0.85, 1.0, head)));
            }
        }
    }
    if let Some(k) = snap {
        let fade = 1.0 - ease(0.45, 1.0, k);
        p.glow(along(m.pos, 0.0, 0.0, -3.0), 1.5 + 2.0 * k, m.color, 0.7 * (1.0 - ease(0.0, 0.45, k)));
        for i in 0..56u64 {
            let a = hash(m.seed, i, 91) * TAU;
            let reach = 6.0 + 9.0 * hash(m.seed, i, 92);
            let at = |k: f32| {
                let r = 2.0 + reach * (1.0 - (1.0 - k) * (1.0 - k));
                along(m.pos, a.cos() * r, a.sin() * r * 0.8 - 3.0 * k * k, -2.0)
            };
            let color = if i % 4 == 0 { WHITE } else { m.color };
            p.streak(at((k - 0.12).max(0.0)), at(k), 0.18, color, fade);
        }
    }
}

/// Draws one seal's motes into `list`.
pub fn draw_motes(list: &mut DrawList, m: &Motes, vp: ViewProjection, seen: &dyn Fn([f32; 3]) -> bool) {
    let icon = match m.stage {
        MoteStage::Learn { symbol, .. } | MoteStage::Learned { symbol, .. } | MoteStage::Scan { symbol, .. } => symbol.icon,
        _ => TextureRef::White,
    };
    let mut p = Painter { list, vp, light: Vec::new(), paper: Vec::new(), inks: Vec::new(), icon, seen, known: Default::default() };
    let t = m.time_s;
    match m.stage {
        MoteStage::Aim { from } => {
            embers(&mut p, m, 18, 90.0, 0.55);
            // The throw: a thread from the book, gently over and down onto the seal, with motes running along it.
            let lift = 10.0 + 0.04 * (from[0] - m.pos[0]).hypot(from[1] - m.pos[1]);
            let arc = |u: f32| add(lerp(from, m.pos, u), [0.0, 0.0, 4.0 * u * (1.0 - u) * lift]);
            let line: [[f32; 3]; 24] = core::array::from_fn(|k| arc(k as f32 / 23.0));
            p.ribbon(&line, 1.6, m.color, 0.6);
            for i in 0..3u64 {
                let head = (t * 0.7 + i as f32 / 3.0).fract();
                let path = |u: f32| {
                    let curl = u * TAU * 2.0 + t * 3.0 + i as f32 * TAU / 3.0;
                    let r = 16.0 * u * (1.0 - u);
                    add(arc(u), [0.0, curl.cos() * r, curl.sin() * r])
                };
                wisp(&mut p, |u| path(u), (head * 1.45).min(1.0), 2.2, m.color, ease(0.0, 0.2, head) * (1.0 - ease(0.75, 1.0, head)));
            }
            for i in 0..26u64 {
                let u = (t * 0.55 + i as f32 / 26.0).fract();
                let stray = [0.0, hash(m.seed, i, 8) - 0.5, hash(m.seed, i, 9) - 0.5].map(|v| v * 40.0 * u * (1.0 - u));
                let at = |u: f32| add(arc(u), stray);
                let fade = ease(0.0, 0.18, u) * (0.35 + 0.65 * u);
                p.streak(at((u - 0.04).max(0.0)), at(u), 1.4 + 2.4 * u * hash(m.seed, i, 10), m.color, fade);
            }
        }
        MoteStage::Learn { progress, height_uu, symbol } => circling(&mut p, m, symbol, progress.clamp(0.0, 1.0), height_uu),
        MoteStage::Learned { height_uu, symbol } => learned(&mut p, m, symbol, height_uu),
        MoteStage::Scan { progress, height_uu, .. } => scan(&mut p, m, progress.clamp(0.0, 1.0), height_uu),
        MoteStage::Arrive => {
            if t < LANDING_S {
                // Gathering: ribbons wind in and up, faster and brighter until the instant of arrival.
                let k = t / LANDING_S;
                // A column standing up out of the seal, as tall as what is coming.
                let heart = add(m.pos, [0.0, 0.0, m.radius_uu * 1.2]);
                for i in 0..22 {
                    let head = (k * k * 1.35 - 0.35 * hash(m.seed, i, 31)).clamp(0.0, 1.0);
                    if head > 0.0 && head < 1.0 {
                        wisp(&mut p, |u| spiral(m, i, u, heart, 0.8, 30.0), head, 2.8, m.color, 0.35 + 0.65 * k);
                    }
                }
                embers(&mut p, m, 24, 160.0, k);
                // Light standing up where the body will be, swelling until it is there.
                for i in 0..4 {
                    let up = m.radius_uu * (0.15 + 0.3 * i as f32 * k);
                    p.haze(add(m.pos, [0.0, 0.0, up]), m.radius_uu * (0.45 - 0.07 * i as f32), m.color, 0.3 * k * k);
                }
            } else {
                let s = t - LANDING_S;
                // The instant of arrival is a flash, gone in a fifth of a second.
                p.haze(add(m.pos, [0.0, 0.0, m.radius_uu * 0.3]), m.radius_uu * 1.1, lerp(m.color, WHITE, 0.4), 0.8 * (1.0 - ease(0.0, 0.2, s)));
                // Sparks struck from the impact, falling back.
                for i in 0..90u64 {
                    let a = hash(m.seed, i, 51) * TAU;
                    let out = 140.0 + 420.0 * hash(m.seed, i, 52);
                    let up = 180.0 + 430.0 * hash(m.seed, i, 53);
                    let at = |s: f32| {
                        let d = m.radius_uu * 0.3 + out * (1.0 - (-s * 2.0).exp()) / 2.0;
                        add(m.pos, [a.cos() * d, a.sin() * d, (8.0 + up * s - 650.0 * s * s).max(2.0)])
                    };
                    let fade = 1.0 - ease(0.25, 0.45 + 0.6 * hash(m.seed, i, 54), s);
                    let color = if i % 3 == 0 { m.color } else { EMBER };
                    p.streak(at((s - 0.045).max(0.0)), at(s), 1.7, color, fade);
                }
                // The shock of the weight: a front racing out along the ground, gone in under half a second.
                let gone = ease(0.0, 0.42, s);
                if gone < 1.0 {
                    let front = m.radius_uu * (0.35 + 1.55 * (1.0 - (1.0 - gone) * (1.0 - gone)));
                    for i in 0..110u64 {
                        let a = (i as f32 + hash(m.seed, i, 55)) / 110.0 * TAU;
                        let r = front * (0.9 + 0.16 * hash(m.seed, i, 56));
                        let at = |r: f32| add(m.pos, [a.cos() * r, a.sin() * r, 6.0 + 34.0 * gone * hash(m.seed, i, 57)]);
                        let color = if i % 3 == 0 { m.color } else { WHITE };
                        p.streak(at(r - m.radius_uu * 0.22 * (1.0 - gone)), at(r), 2.2, color, (1.0 - gone) * 0.85);
                    }
                }
                // What is left drifts up and goes out.
                embers(&mut p, m, 30, 220.0, (1.0 - ease(0.4, 1.4, s)) * ease(0.0, 0.3, s));
            }
        }
        MoteStage::Store { into } => {
            let heart = add(m.pos, [0.0, 0.0, m.radius_uu * 0.4]);
            for i in 0..80u64 {
                // Each spark leaves a different part of the body, then all are drawn down into the book.
                let a = hash(m.seed, i, 61) * TAU;
                let r = m.radius_uu * 0.6 * hash(m.seed, i, 62).sqrt();
                let start = add(heart, [a.cos() * r, a.sin() * r, (hash(m.seed, i, 63) - 0.4) * m.radius_uu]);
                let swirl = [-a.sin() * 80.0, a.cos() * 80.0, 35.0 * hash(m.seed, i, 64)];
                let at = |u: f32| {
                    let bow = 4.0 * u * (1.0 - u);
                    add(lerp(start, into, u * u), [swirl[0] * bow, swirl[1] * bow, swirl[2] * bow])
                };
                let u = ((t - 0.3 * hash(m.seed, i, 65)) / 0.62).clamp(0.0, 1.0);
                if u > 0.0 && u < 1.0 {
                    let color = if i % 4 == 0 { WHITE } else { m.color };
                    p.streak(at((u - 0.07).max(0.0)), at(u), 2.4 * (1.0 - 0.75 * u), color, ease(0.0, 0.1, u));
                    // One in five draws its whole way behind it: the shape of the dino coming undone.
                    if i % 5 == 0 {
                        wisp(&mut p, |u| at(u), u, 3.0 * (1.0 - 0.7 * u), m.color, 0.8 * ease(0.0, 0.1, u));
                    }
                }
            }
            embers(&mut p, m, 20, 130.0, 1.0 - ease(0.5, 1.2, t));
        }
        MoteStage::Hands { right, up, palm, ahead, open, channel, cast, snap, reading } => {
            if let Some(from) = reading {
                draw_in(&mut p, m, from, open);
            }
            hands(&mut p, m, [right, up, ahead], palm, [open, channel, cast], snap);
        }
    }
    p.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A level eye 2 m up looking along +X with a 90 degree view.
    fn eye() -> ViewProjection {
        let aspect = 16.0 / 9.0;
        [[0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 0.0], [0.0, aspect, 0.0, 0.0], [0.0, -200.0 * aspect, 0.0, 0.0]]
    }

    fn motes(stage: MoteStage, time_s: f32) -> DrawList {
        let mut list = DrawList::new(1920.0, 1080.0);
        let m = Motes { stage, pos: [900.0, 0.0, 0.0], radius_uu: 300.0, color: [0.2, 0.8, 1.0], seed: 7, time_s };
        draw_motes(&mut list, &m, eye(), &|_| true);
        list
    }

    const REX: Symbol = Symbol { icon: TextureRef::White, species: 7, life: Life::Hunts, rank: 3 };

    #[test]
    fn a_dinos_own_symbol_moves_its_species_way_and_grows_with_its_level() {
        let inked = |symbol: Symbol| {
            motes(MoteStage::Learn { progress: 1.0, height_uu: 90.0, symbol }, 1.0).cmds.iter().filter_map(|c| match c {
                DrawCmd::Triangle { tex: TextureRef::ItemIcon { native_res, .. }, tris, .. } => {
                    assert_eq!(*native_res, 5, "the species' own picture");
                    Some(tris.iter().map(|t| [t[0].x, t[0].y]).collect::<Vec<_>>())
                }
                _ => None,
            }).flatten().collect::<Vec<_>>()
        };
        let of = |species, life, rank| Symbol { icon: TextureRef::ItemIcon { key: "dino_species", native_res: 5 }, species, life, rank };
        let symbol = |species, rank| of(species, Life::Grazes, rank);
        assert!(inked(symbol(0, 1)).len() < inked(symbol(0, 3)).len() && inked(symbol(0, 3)).len() < inked(symbol(0, 5)).len());
        assert_eq!((of(1, Life::Flies, 1).gait(), of(1, Life::Swims, 1).gait()), (Gait::Wings, Gait::Swim));
        let mut seen: Vec<Gait> = Vec::new();
        for life in [Life::Flies, Life::Swims, Life::Hunts, Life::Grazes] {
            for species in 0..32 {
                assert_ne!(inked(of(species, life, 2)), inked(of(species + 1, life, 2)), "two species of one kind");
                let gait = of(species, life, 2).gait();
                if !seen.contains(&gait) {
                    seen.push(gait);
                }
            }
        }
        assert_eq!(seen.len(), 6, "{seen:?}");
    }

    const HANDS: MoteStage = MoteStage::Hands { right: [0.0, 1.0, 0.0], up: [0.0, 0.0, 1.0], palm: [35.0, -11.0, 197.0], ahead: [1.0, 0.0, 0.0], open: 1.0, channel: 1.0, cast: 1.0, snap: Some(0.3), reading: Some([400.0, 0.0, 100.0]) };

    #[test]
    fn symbols_drawing_together_are_never_lost_in_the_body() {
        // A body as wide as two thirds of the round, standing in the way of anything in or behind it.
        let (middle, half) = ([900.0, 0.0, 0.0], [200.0, 200.0, 90.0]);
        let clear = |p: [f32; 3]| {
            (0..=40).all(|i| {
                let at = lerp([0.0, 0.0, 200.0], p, i as f32 / 40.0);
                (0..3).map(|n| ((at[n] - middle[n]) / half[n]).powi(2)).sum::<f32>() > 1.0
            })
        };
        for life in [Life::Flies, Life::Swims, Life::Hunts, Life::Grazes] {
            for species in 0..8 {
                let mut list = DrawList::new(1920.0, 1080.0);
                let icon = TextureRef::ItemIcon { key: "dino_species", native_res: 5 };
                let stage = MoteStage::Learned { height_uu: 90.0, symbol: Symbol { icon, species, life, rank: 3 } };
                let m = Motes { stage, pos: middle, radius_uu: 300.0, color: [1.0; 3], seed: 7, time_s: 0.3 };
                draw_motes(&mut list, &m, eye(), &clear);
                assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Triangle { tex, .. } if *tex == icon)), "{life:?} {species}");
            }
        }
    }

    #[test]
    fn learning_gathers_more_brighter_symbols_and_ends_in_nothing() {
        let light = |stage, time_s| {
            let list = motes(stage, time_s);
            list.cmds.iter().map(|c| if let DrawCmd::Triangle { tris, .. } = c { tris.iter().flatten().map(|v| v.color.r + v.color.g + v.color.b).sum::<f32>() } else { 0.0 }).sum::<f32>()
        };
        let learn = |progress| light(MoteStage::Learn { progress, height_uu: 90.0, symbol: REX }, 1.0);
        assert!(learn(0.1) * 2.0 < learn(0.5) && learn(0.5) * 1.5 < learn(1.0), "{} {} {}", learn(0.1), learn(0.5), learn(1.0));
        assert!(light(MoteStage::Learned { height_uu: 90.0, symbol: REX }, 1.5) < 1.0);
    }

    #[test]
    fn every_stage_draws_and_a_seal_behind_the_eye_draws_nothing() {
        for stage in [MoteStage::Aim { from: [60.0, 20.0, 160.0] }, MoteStage::Learn { progress: 0.5, height_uu: 90.0, symbol: REX }, MoteStage::Learned { height_uu: 90.0, symbol: REX }, MoteStage::Scan { progress: 0.5, height_uu: 90.0, symbol: REX }, MoteStage::Arrive, MoteStage::Store { into: [40.0, 0.0, 180.0] }, HANDS] {
            assert!(!motes(stage, 0.5).cmds.is_empty(), "{stage:?}");
        }
        let mut list = DrawList::new(1920.0, 1080.0);
        let behind = Motes { stage: MoteStage::Arrive, pos: [-900.0, 0.0, 0.0], radius_uu: 100.0, color: [1.0; 3], seed: 1, time_s: 1.0 };
        draw_motes(&mut list, &behind, eye(), &|_| true);
        assert!(list.cmds.is_empty());
        let walled = Motes { stage: MoteStage::Arrive, pos: [900.0, 0.0, 0.0], radius_uu: 100.0, color: [1.0; 3], seed: 1, time_s: 0.5 };
        draw_motes(&mut list, &walled, eye(), &|_| false);
        assert!(list.cmds.is_empty(), "nothing shows through a wall");
    }
}
