//! The rune a Dino Book lays on the ground: five stages by level, a design of its own for shiny
//! dinos, a small twist per variant, and the black "?" shown while a dino is being discovered.
//! Each stage adds shapes and height to the one before, so they differ with colour taken away.
//! Pure geometry: the preview sheet and the in-world rune are the same drawing.

use super::glyph_draw::{Canvas3D, GlyphProjector, draw_mini_rune, draw_runic_emblem, draw_variant_overlay};
use super::{DinoGlyphSpec, VariantKind};
use crate::color::Color;
use crate::draw_cmd::DrawList;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// Highest level of stages 1 to 4; anything above is stage 5.
pub const DEFAULT_STAGE_LEVELS: [u16; 4] = [50, 100, 200, 300];

pub fn stage_for_level(level: u16, bounds: [u16; 4]) -> u8 {
    1 + bounds.iter().filter(|&&b| level > b).count() as u8
}

#[derive(Clone, Copy, Debug)]
pub enum Rune<'a> {
    /// A dino still being discovered, `progress` of the way through (`0..=1`).
    Unknown { progress: f32 },
    Dino { spec: &'a DinoGlyphSpec, stage: u8, shiny: bool },
}

const CLEAR: Color = Color::rgba(0.0, 0.0, 0.0, 0.0);

/// Progressive piece-by-piece reveal weights (`0..=1`), matching `dino_motion::RuneBuildState`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuneBuild {
    pub fade: f32,
    pub scorch_alpha: f32,
    pub outer_ring_draw: f32,
    pub glyph_ring_draw: f32,
    pub star_sigils_draw: f32,
    pub crown_blades_draw: f32,
    pub pillar_alpha: f32,
    pub cracks_draw: f32,
    pub shiny_shards_alpha: f32,
    pub emblem_reveal: f32,
    pub spin_rad: f32,
    pub pulse: f32,
}

impl Default for RuneBuild {
    fn default() -> Self {
        Self {
            fade: 1.0,
            scorch_alpha: 1.0,
            outer_ring_draw: 1.0,
            glyph_ring_draw: 1.0,
            star_sigils_draw: 1.0,
            crown_blades_draw: 1.0,
            pillar_alpha: 1.0,
            cracks_draw: 1.0,
            shiny_shards_alpha: 1.0,
            emblem_reveal: 1.0,
            spin_rad: 0.0,
            pulse: 1.0,
        }
    }
}

/// Draws `rune` flat on the projector's ground plane. `base_scale` is the rune's radius on screen
/// in pixels, which sets the stroke widths.
pub fn draw_rune<P: GlyphProjector>(list: &mut DrawList, rune: Rune<'_>, proj: &P, base_scale: f32, time_s: f32, fade: f32) {
    draw_rune_built(list, rune, proj, base_scale, time_s, RuneBuild { fade, ..RuneBuild::default() });
}

/// Draws `rune` progressively with `build` factors so the ground rune grows piece by piece in sync
/// with `dino_motion::fx_timeline` and Ask 121's studio.
pub fn draw_rune_built<P: GlyphProjector>(list: &mut DrawList, rune: Rune<'_>, proj: &P, base_scale: f32, time_s: f32, build: RuneBuild) {
    let fade = build.fade.clamp(0.0, 1.0);
    if fade <= 0.01 {
        return;
    }
    let mut c = Canvas3D::new(proj, base_scale);
    match rune {
        Rune::Unknown { progress } => unknown(&mut c, progress, time_s, fade),
        Rune::Dino { spec, stage, shiny: false } => staged(&mut c, spec, stage.clamp(1, 5), time_s, fade, build),
        Rune::Dino { spec, stage, shiny: true } => shiny(&mut c, spec, stage.clamp(1, 5), time_s, fade, build),
    }
    c.flush(list);
}

/// Overall size of each stage.
pub fn stage_scale(stage: u8) -> f32 {
    [0.74, 0.86, 0.96, 1.02, 1.08][usize::from(stage.clamp(1, 5) - 1)]
}

fn at(r: f32, a: f32, z: f32) -> [f32; 3] {
    [a.cos() * r, a.sin() * r, z]
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t, a.a + (b.a - a.a) * t)
}

struct Ink {
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
}

impl Ink {
    fn of(spec: &DinoGlyphSpec, fade: f32) -> Self {
        Self {
            pri: spec.primary.with_alpha(fade),
            sec: spec.secondary.with_alpha(fade),
            glow: spec.glow.with_alpha(fade),
            scorch: spec.scorch.with_alpha(0.86 * fade),
        }
    }
}

fn staged<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, spec: &DinoGlyphSpec, stage: u8, time_s: f32, fade: f32, b: RuneBuild) {
    let ink = Ink::of(spec, fade);
    let Ink { pri, sec, glow, scorch } = ink;
    let k = stage_scale(stage);
    let turn = b.spin_rad + time_s * 0.18 * if spec.rune_seed & 1 == 0 { 1.0 } else { -1.0 };
    let breathe = (1.0 + 0.05 * (time_s * 2.0).sin()) * b.pulse.clamp(0.7, 1.45);
    let scorch_k = b.scorch_alpha.clamp(0.0, 1.0);
    let ring_k = b.outer_ring_draw.clamp(0.0, 1.0);
    let glyph_k = b.glyph_ring_draw.clamp(0.0, 1.0);
    let star_k = b.star_sigils_draw.clamp(0.0, 1.0);
    let crown_k = b.crown_blades_draw.clamp(0.0, 1.0);
    let crack_k = b.cracks_draw.clamp(0.0, 1.0);
    let pillar_k = b.pillar_alpha.clamp(0.0, 1.0);
    let emblem_k = b.emblem_reveal.clamp(0.0, 1.0);

    // Scorched ground under the strokes, and the light they throw.
    let reach = [0.98, 1.14, 1.20, 1.40, 1.75][usize::from(stage - 1)] * k;
    if scorch_k > 0.01 {
        c.radial_disc(reach * 1.12, 0.0, 40, scorch.with_alpha(0.90 * fade * scorch_k), false);
        c.radial_disc(reach * 1.25, 0.0, 40, pri.with_alpha((0.08 + 0.035 * f32::from(stage)) * fade * scorch_k * breathe), true);
    }

    // 1: one ring, four compass ticks, the dino's emblem.
    if ring_k > 0.01 {
        c.arc_3d(0.82 * k, 0.0, 0.0, TAU * ring_k, 56, 0.026, pri, glow, scorch);
        let ticks = (4.0 * ring_k).ceil() as usize;
        for i in 0..ticks {
            let a = turn + i as f32 * FRAC_PI_2;
            c.stroke_3d(&[at(0.82 * k, a, 0.0), at(0.97 * k, a, 0.0)], 0.030, pri, glow, scorch);
        }
    }

    // 2: a second ring and a band of letters between them.
    if stage >= 2 && glyph_k > 0.01 {
        c.arc_3d(1.04 * k, 0.0, 0.0, TAU * glyph_k, 64, 0.022, pri, glow, scorch);
        let runes = (18.0 * glyph_k).ceil() as u64;
        for i in 0..runes {
            let a = -turn * 1.3 + (i as f32 + 0.5) / 18.0 * TAU;
            draw_mini_rune(c, a, 0.93 * k, 0.062 * k, 0.0, spec.rune_seed.wrapping_add(i * 17), sec, glow.with_alpha(0.6 * fade), scorch);
        }
    }

    // 3: a six-pointed seal across the middle and four sigil discs on the ring.
    if stage >= 3 && star_k > 0.01 {
        for tri in 0..2 {
            let start = -turn + tri as f32 * PI;
            let pts: Vec<[f32; 3]> = (0..=3).map(|i| at(0.80 * k * star_k, start - FRAC_PI_2 + i as f32 * TAU / 3.0, 0.0)).collect();
            c.stroke_3d(&pts, 0.016, sec.with_alpha(0.92 * fade * star_k), glow.with_alpha(0.55 * fade * star_k), scorch);
        }
        let discs = (4.0 * star_k).ceil() as usize;
        for i in 0..discs {
            let a = turn + (i as f32 + 0.5) * FRAC_PI_2;
            disc_sigil(c, at(1.04 * k, a, 0.0), 0.15 * k * star_k, spec.rune_seed.wrapping_add(i as u64 * 31), &ink);
        }
    }

    // 4: a crown of flame points and six standing lights.
    if stage >= 4 && crown_k > 0.01 {
        c.arc_3d(1.14 * k, 0.0, 0.0, TAU * crown_k, 72, 0.014, sec, glow, scorch);
        let points = 24;
        for i in 0..(points as f32 * crown_k).ceil() as usize {
            let a = turn * 0.7 + i as f32 / points as f32 * TAU;
            let tip = (if i % 2 == 0 { 1.42 } else { 1.28 }) * k * (0.6 + 0.4 * crown_k);
            let half = PI / points as f32 * 0.72;
            let (l, t, r) = (at(1.15 * k, a - half, 0.0), at(tip, a + half * 0.35, 0.0), at(1.15 * k, a + half, 0.0));
            c.fill_poly_3d(&[l, t, r], pri.with_alpha(0.42 * fade * crown_k), false);
            c.stroke_3d(&[l, t, r], 0.014, pri.with_alpha(fade * crown_k), glow.with_alpha(fade * crown_k), scorch);
        }
        if pillar_k > 0.01 {
            for i in 0..6 {
                let p = at(1.04 * k, -turn * 1.6 + i as f32 / 6.0 * TAU, 0.0);
                c.vertical_pillar(p[0], p[1], 0.0, 0.55 * breathe * pillar_k, 0.055, glow.with_alpha(0.55 * fade * pillar_k));
                c.star_node(p[0], p[1], 0.55 * breathe * pillar_k, 0.028, glow.with_alpha(fade * pillar_k), true);
            }
        }
    }

    // 5: split earth, four stone blades, a second ring hanging in the air and a column of light.
    if stage >= 5 {
        if crack_k > 0.01 {
            for i in 0..10u64 {
                let h = spec.rune_seed.wrapping_mul(2862933555777941757).wrapping_add(i.wrapping_mul(3037000493));
                let base = i as f32 / 10.0 * TAU + 0.21;
                let mut crack = Vec::with_capacity(5);
                for s in 0..5 {
                    let t = s as f32 / 4.0 * crack_k;
                    let jag = (((h >> (s * 5 + 8)) & 0xF) as f32 / 15.0 - 0.5) * 0.26 * t;
                    crack.push(at((1.44 + 0.46 * t) * k, base + jag, 0.0));
                }
                c.stroke_3d(&crack, 0.030, Color::hex(0x0A0604, 0.92 * fade * crack_k), CLEAR, CLEAR);
                c.stroke_3d(&crack[..4], 0.010, glow.with_alpha(fade * crack_k), pri.with_alpha(fade * crack_k), CLEAR);
            }
        }
        if crown_k > 0.01 {
            for i in 0..4 {
                let a0 = -turn * 0.8 + i as f32 * FRAC_PI_2 + 0.16;
                let span = (FRAC_PI_2 - 0.32) * crown_k;
                c.arc_3d(1.55 * k, 0.0, a0, a0 + span, 20, 0.040, pri, glow, scorch);
                if span > 0.24 {
                    c.arc_3d(1.66 * k, 0.0, a0 + 0.12, a0 + span - 0.12, 16, 0.014, sec, glow, scorch);
                }
                blade(c, -turn * 0.8 + i as f32 * FRAC_PI_2, 1.55 * k, 0.17 * k, 1.20 * crown_k, &ink, fade);
            }
        }
        if pillar_k > 0.01 {
            let z = (0.62 + 0.05 * (time_s * 1.4).sin()) * pillar_k;
            c.arc_3d(0.92 * k, z, 0.0, TAU, 48, 0.028, sec.with_alpha(0.85 * fade * pillar_k), glow.with_alpha(0.7 * fade * pillar_k), CLEAR);
            for i in 0..8 {
                let a = -turn * 2.2 + i as f32 / 8.0 * TAU;
                c.stroke_3d(&[at(0.92 * k, a, z), at(1.10 * k, a, z + 0.20 * pillar_k)], 0.028, glow.with_alpha(fade * pillar_k), glow.with_alpha(fade * pillar_k), CLEAR);
            }
            c.vertical_pillar(0.0, 0.0, 0.0, 1.85 * breathe * pillar_k, 0.38, glow.with_alpha(0.50 * fade * pillar_k));
        }
    }

    if spec.variant != VariantKind::Standard && ring_k > 0.2 {
        draw_variant_overlay(c, spec.variant, turn, 0.0, sec, glow, scorch);
    }
    if emblem_k > 0.02 {
        draw_runic_emblem(c, spec, 0.54 * k * (0.7 + 0.3 * emblem_k), 0.03, pri.with_alpha(fade * emblem_k), sec.with_alpha(fade * emblem_k), glow.with_alpha(fade * emblem_k), scorch.with_alpha(0.86 * fade * emblem_k));
    }

    // Motes rising off the ground: more of them the higher the stage.
    if pillar_k > 0.05 {
        for i in 0..u32::from(stage - 1) * 5 {
            let phase = (time_s * 0.35 + i as f32 * 0.137) % 1.0;
            let a = i as f32 * 2.39996 + turn;
            let r = (0.25 + ((i * 37) % 11) as f32 / 11.0 * 0.9) * k;
            c.star_node(a.cos() * r, a.sin() * r, phase * (0.25 + 0.2 * f32::from(stage)), 0.016, glow.with_alpha((1.0 - phase) * fade * pillar_k), i % 4 == 0);
        }
    }
}

/// A small filled circle on the ground with a letter in it.
fn disc_sigil<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, at_: [f32; 3], r: f32, seed: u64, ink: &Ink) {
    let ring: Vec<[f32; 3]> = (0..=20).map(|i| {
        let a = i as f32 / 20.0 * TAU;
        [at_[0] + a.cos() * r, at_[1] + a.sin() * r, 0.0]
    }).collect();
    c.fill_poly_3d(&ring[..20], ink.scorch.with_alpha(ink.pri.a), false);
    c.curve_3d(&ring, 0.018, ink.pri, ink.glow, ink.scorch);
    let s = r * 0.55;
    let p = |x: f32, y: f32| [at_[0] + x * s, at_[1] + y * s, 0.0];
    let letter = match seed % 4 {
        0 => vec![p(-0.7, 0.8), p(0.0, -0.9), p(0.7, 0.8)],
        1 => vec![p(-0.8, -0.5), p(0.8, -0.5), p(-0.8, 0.6), p(0.8, 0.6)],
        2 => vec![p(0.0, -1.0), p(0.0, 1.0), p(0.7, 0.3), p(-0.7, -0.3)],
        _ => vec![p(-0.8, 0.0), p(0.0, -0.8), p(0.8, 0.0), p(0.0, 0.8), p(-0.8, 0.0)],
    };
    c.stroke_3d(&letter, 0.016, ink.sec, ink.glow, CLEAR);
}

/// A pointed stone standing on the circle of radius `r`, lit on one face.
fn blade<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, a: f32, r: f32, half: f32, height: f32, ink: &Ink, fade: f32) {
    let (s, co) = a.sin_cos();
    let (x, y) = (co * r, s * r);
    let left = [x + s * half, y - co * half, 0.0];
    let right = [x - s * half, y + co * half, 0.0];
    let front = [x - co * half, y - s * half, 0.0];
    let tip = [x * 0.93, y * 0.93, height];
    let stone = Color::hex(0x231B18, 0.97 * fade);
    c.fill_tri_3d(left, front, tip, stone, CLEAR, false);
    c.fill_tri_3d(front, right, tip, mix(stone, ink.pri, 0.45), CLEAR, false);
    c.stroke_3d(&[left, tip, right], 0.014, ink.glow, ink.glow, CLEAR);
    c.stroke_3d(&[front, tip], 0.010, ink.glow, ink.pri, CLEAR);
    c.star_node(tip[0], tip[1], tip[2], 0.030, ink.glow, true);
}

/// A shiny's rune shares nothing with the stages: a cut crystal of light in shifting colours,
/// with floating gems and glints. Level still sets its size.
fn shiny<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, spec: &DinoGlyphSpec, stage: u8, time_s: f32, fade: f32, b: RuneBuild) {
    let k = stage_scale(stage) * 1.04;
    let turn = b.spin_rad + time_s * 0.14;
    let shard_k = b.shiny_shards_alpha.clamp(0.0, 1.0);
    let ring_k = b.outer_ring_draw.clamp(0.0, 1.0);
    let emblem_k = b.emblem_reveal.clamp(0.0, 1.0);
    let pillar_k = b.pillar_alpha.clamp(0.0, 1.0);
    let prism = |t: f32, alpha: f32| {
        let h = (t + time_s * 0.12) * TAU;
        let ch = |shift: f32| 0.68 + 0.32 * (h + shift).cos();
        Color::rgba(ch(0.0), ch(-TAU / 3.0), ch(TAU / 3.0), alpha * fade)
    };
    let white = Color::rgba(1.0, 0.98, 0.92, fade);
    let night = Color::hex(0x0C0A1E, 0.88 * fade * b.scorch_alpha.clamp(0.0, 1.0));
    c.radial_disc(1.75 * k, 0.0, 40, night, false);
    c.radial_disc(1.90 * k, 0.0, 40, prism(0.0, 0.22 * b.scorch_alpha.clamp(0.0, 1.0)), true);

    // Twelve long and short crystal rays, each cut into a light and a dark face.
    if shard_k > 0.01 {
        for i in 0..12 {
            let a = turn + i as f32 / 12.0 * TAU;
            let long = i % 2 == 0;
            let (tip, half, base) = if long { (1.72, 0.14, 0.92) } else { (1.28, 0.17, 0.88) };
            let col = prism(i as f32 / 12.0, shard_k);
            let (t, l, r, root) = (at(tip * k * (0.65 + 0.35 * shard_k), a, 0.0), at(base * 1.12 * k, a - half, 0.0), at(base * 1.12 * k, a + half, 0.0), at(base * 0.82 * k, a, 0.0));
            c.fill_tri_3d(root, l, t, col.with_alpha(0.62 * fade * shard_k), CLEAR, false);
            c.fill_tri_3d(root, t, r, mix(col, night, 0.62).with_alpha(0.85 * fade * shard_k), CLEAR, false);
            c.stroke_3d(&[root, l, t, r, root], 0.012, white.with_alpha(0.9 * fade * shard_k), col, CLEAR);
            c.stroke_3d(&[root, t], 0.008, white.with_alpha(fade * shard_k), col, CLEAR);
        }
    }
    // Two squares turned against each other, and a thin eight-pointed web.
    if ring_k > 0.01 {
        for (n, r) in [(0, 0.90), (1, 0.90)] {
            let pts: Vec<[f32; 3]> = (0..=4).map(|i| at(r * k * ring_k, -turn + n as f32 * PI / 4.0 + i as f32 * FRAC_PI_2, 0.0)).collect();
            c.stroke_3d(&pts, 0.022, white.with_alpha(fade * ring_k), prism(0.25 + n as f32 * 0.5, ring_k), night);
        }
        let web: Vec<[f32; 3]> = (0..=8).map(|i| at(0.84 * k * ring_k, turn * 2.0 + (i * 3 % 8) as f32 * PI / 4.0, 0.0)).collect();
        c.stroke_3d(&web, 0.007, prism(0.6, 0.75 * ring_k), prism(0.6, 0.5 * ring_k), CLEAR);
    }

    if emblem_k > 0.02 {
        let pri = mix(white, prism(0.1, 1.0), 0.45).with_alpha(fade * emblem_k);
        let sec = prism(0.55, emblem_k);
        draw_runic_emblem(c, spec, 0.52 * k * (0.7 + 0.3 * emblem_k), 0.04, pri, sec, white.with_alpha(fade * emblem_k), night);
    }

    // Gems turning in the air above the rays.
    if shard_k > 0.05 {
        for i in 0..6 {
            let a = -turn * 2.0 + i as f32 / 6.0 * TAU;
            let z = (0.52 + 0.10 * (time_s * 1.6 + i as f32).sin()) * shard_k;
            gem(c, at(1.20 * k, a, z), 0.085 * k * shard_k, prism(i as f32 / 6.0, shard_k), white.with_alpha(fade * shard_k), fade);
            c.vertical_pillar(a.cos() * 1.20 * k, a.sin() * 1.20 * k, 0.0, (z - 0.14).max(0.0), 0.020, prism(i as f32 / 6.0, 0.35 * shard_k));
        }
    }
    if pillar_k > 0.01 {
        c.vertical_pillar(0.0, 0.0, 0.0, 1.25 * pillar_k, 0.24, white.with_alpha(0.20 * fade * pillar_k));
    }
    // Four-pointed glints.
    for i in 0..26u32 {
        let beat = (time_s * 0.9 + i as f32 * 0.271) % 1.0;
        let a = i as f32 * 2.39996;
        let r = (0.30 + ((i * 53) % 17) as f32 / 17.0 * 1.45) * k;
        let z = ((i * 29) % 9) as f32 / 9.0 * 0.85;
        let twinkle = (beat * PI).sin() * shard_k.max(0.15);
        c.star_node(a.cos() * r, a.sin() * r, z, 0.012 + 0.020 * twinkle, prism(i as f32 / 26.0, twinkle), true);
    }
}

fn gem<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, p: [f32; 3], s: f32, col: Color, edge: Color, fade: f32) {
    let top = [p[0], p[1], p[2] + s * 1.7];
    let bottom = [p[0], p[1], p[2] - s * 1.7];
    let left = [p[0] - s, p[1], p[2]];
    let right = [p[0] + s, p[1], p[2]];
    let front = [p[0], p[1] + s * 0.55, p[2]];
    for (a, b, lit) in [(left, front, 0.95), (front, right, 0.55)] {
        c.fill_tri_3d(top, a, b, col.with_alpha(lit * fade), CLEAR, false);
        c.fill_tri_3d(bottom, a, b, col.with_alpha(lit * 0.6 * fade), CLEAR, false);
    }
    c.stroke_3d(&[top, left, bottom, right, top], 0.008, edge, col, CLEAR);
    c.stroke_3d(&[top, front, bottom], 0.006, edge, col, CLEAR);
}

/// No colour and no emblem until the dino is known.
fn unknown<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, progress: f32, time_s: f32, fade: f32) {
    let black = Color::rgba(0.015, 0.012, 0.015, fade);
    let pale = Color::rgba(0.78, 0.80, 0.84, 0.90 * fade);
    let turn = time_s * 0.35;
    c.radial_disc(1.30, 0.0, 40, black.with_alpha(0.96 * fade), false);
    c.radial_disc(1.00, 0.0, 40, black.with_alpha(0.92 * fade), false);
    c.arc_3d(0.96, 0.0, 0.0, TAU, 56, 0.075, black, CLEAR, pale.with_alpha(0.55 * fade));
    for i in 0..10 {
        let a0 = turn + i as f32 / 10.0 * TAU;
        c.arc_3d(1.14, 0.0, a0, a0 + TAU / 10.0 * 0.55, 6, 0.026, black, CLEAR, pale.with_alpha(0.45 * fade));
    }
    // The question mark: high-resolution smooth hook, stem, and dot with no self-overlap seams.
    let s = 0.60;
    let mut hook: Vec<[f32; 3]> = (0..=28)
        .map(|i| {
            let a = PI + i as f32 / 28.0 * PI * 1.40;
            [a.cos() * 0.52 * s, (a.sin() * 0.46 - 0.42) * s, 0.02]
        })
        .collect();
    hook.extend([[0.0, -0.01 * s, 0.02], [0.0, 0.34 * s, 0.02]]);
    c.stroke_3d(&hook, 0.072, black, CLEAR, pale.with_alpha(0.75 * fade));
    let dot: Vec<[f32; 3]> = (0..=20).map(|i| {
        let a = i as f32 / 20.0 * TAU;
        [a.cos() * 0.115 * s, (0.76 + a.sin() * 0.115) * s, 0.02]
    }).collect();
    c.stroke_3d(&dot, 0.052, black, CLEAR, pale.with_alpha(0.75 * fade));
    c.fill_poly_3d(&dot[..20], black, false);
    // Discovery so far, sweeping round from the far side.
    let done = progress.clamp(0.0, 1.0);
    if done > 0.0 {
        c.arc_3d(1.30, 0.0, -FRAC_PI_2, -FRAC_PI_2 + TAU * done, 64, 0.034, pale, pale, black);
    }
    for i in 0..10u32 {
        let phase = (time_s * 0.22 + i as f32 * 0.1) % 1.0;
        let a = i as f32 * 2.39996 - turn;
        let r = 0.45 + (i % 5) as f32 * 0.15;
        c.vertical_pillar(a.cos() * r, a.sin() * r, 0.0, phase * 0.7, 0.045, black.with_alpha((1.0 - phase) * 0.8 * fade));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spell_book::glyph_draw::GroundPreviewProjector;
    use crate::spell_book::glyph_spec_for;

    fn tris(rune: Rune<'_>) -> usize {
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_rune(&mut list, rune, &GroundPreviewProjector::new(960.0, 540.0, 200.0, 0.0, 0.0), 200.0, 1.0, 1.0);
        list.cmds
            .iter()
            .map(|c| match c {
                crate::draw_cmd::DrawCmd::Triangle { tris, .. } => tris.len(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn every_stage_adds_to_the_one_before_and_shiny_is_its_own_drawing() {
        assert_eq!([1, 50, 51, 101, 201, 301, 999].map(|l| stage_for_level(l, DEFAULT_STAGE_LEVELS)), [1, 1, 2, 3, 4, 5, 5]);
        let spec = glyph_spec_for("Rex_Character_BP_C", None);
        let staged: Vec<usize> = (1..=5).map(|stage| tris(Rune::Dino { spec: &spec, stage, shiny: false })).collect();
        assert!(staged.windows(2).all(|w| w[1] > w[0] + w[0] / 10), "{staged:?}");
        let shiny = tris(Rune::Dino { spec: &spec, stage: 3, shiny: true });
        assert!(!staged.contains(&shiny) && shiny > 0);
        assert!(tris(Rune::Unknown { progress: 0.5 }) > tris(Rune::Unknown { progress: 0.0 }));
        // A rune is redrawn every frame.
        assert!(staged[4] < 9_000 && shiny < 9_000, "{staged:?} {shiny}");

        // Piece-by-piece reveal starts smaller and finishes identical to `draw_rune`.
        let count_build = |b: RuneBuild| {
            let mut list = DrawList::new(1920.0, 1080.0);
            draw_rune_built(&mut list, Rune::Dino { spec: &spec, stage: 5, shiny: false }, &GroundPreviewProjector::new(960.0, 540.0, 200.0, 0.0, 0.0), 200.0, 1.0, b);
            list.cmds.iter().map(|c| match c { crate::draw_cmd::DrawCmd::Triangle { tris, .. } => tris.len(), _ => 0 }).sum::<usize>()
        };
        let early = count_build(RuneBuild { scorch_alpha: 1.0, outer_ring_draw: 0.35, glyph_ring_draw: 0.0, star_sigils_draw: 0.0, crown_blades_draw: 0.0, pillar_alpha: 0.0, cracks_draw: 0.0, shiny_shards_alpha: 0.0, emblem_reveal: 0.0, spin_rad: 0.0, pulse: 1.0, fade: 1.0 });
        assert!(early > 0 && early < staged[4], "early={early} full={}", staged[4]);
        assert_eq!(count_build(RuneBuild::default()), staged[4]);
        // Low crown_k never inverts the outer stage-5 secondary arc.
        assert!(count_build(RuneBuild { crown_blades_draw: 0.05, ..RuneBuild::default() }) > 0);
    }
}
