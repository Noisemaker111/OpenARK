//! Pure-Rust vector geometry for Spell Book creature glyphs across 3 genuinely distinct
//! shape-language & motion directions:
//! - Direction A (`RunicGrimoire`): bold carved heraldic emblem + dark scorch + concentric
//!   habitat-shaped rune rings; **erupts upward from ground** on rising energy pillars.
//! - Direction B (`AstralStarMap`): pure delicate star-node constellations + thin starlight
//!   filaments + eccentric brass astrolabe orbits & compass needles; **stars spiral inward**
//!   and lock into a gimbaled celestial projection.
//! - Direction C (`PrimalTekRelic`): 100% hard-edged angular/faceted origami shard emblems +
//!   diamond/hex Obelisk prism locks + horizontal holo-scanlines (zero circles!); **materializes
//!   slice-by-slice via a rising hologram scan-plane**.

use super::{CastAnimation, CastSurface, DinoGlyphSpec, EmblemKind, GlyphDirection, Locomotion, OuterMotif, SizeClass, VariantKind};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawList, TextureRef};
use crate::geom::{FCanvasUVTri, circle_fan_tris, polyline_tris, segment_tris, solid_tri, strip_tris};
use std::f32::consts::{PI, TAU};

/// Maps a local 3D glyph point `(lx, ly, lz)` (where `lx, ly` are in `-1..1` on the glyph plane
/// and `lz >= 0` rises out of the ground along the surface normal) to screen `(x, y)` plus a
/// depth scale factor for line thickness.
pub trait GlyphProjector {
    fn project(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)>;
    fn is_3d(&self) -> bool;
}

/// Flat 2D projector for Spell Book pages, compact rows, and the all-dino contact sheet.
pub struct FlatProjector {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
}

impl GlyphProjector for FlatProjector {
    fn project(&self, lx: f32, ly: f32, _lz: f32) -> Option<([f32; 2], f32)> {
        Some(([self.cx + lx * self.radius, self.cy + ly * self.radius], 1.0))
    }

    fn is_3d(&self) -> bool {
        false
    }
}

/// Perspective 3D projector for offline previews of a glyph lying on sloped terrain / water / sky
/// and rising out of the ground.
pub struct GroundPreviewProjector {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
    pub cam_pitch_deg: f32,
    pub slope_pitch_deg: f32,
    pub slope_roll_deg: f32,
}

impl GroundPreviewProjector {
    pub fn new(cx: f32, cy: f32, radius: f32, slope_pitch_deg: f32, slope_roll_deg: f32) -> Self {
        Self { cx, cy, radius, cam_pitch_deg: 33.0, slope_pitch_deg, slope_roll_deg }
    }
}

impl GlyphProjector for GroundPreviewProjector {
    fn project(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)> {
        let (sr, cr) = self.slope_roll_deg.to_radians().sin_cos();
        let x1 = lx * cr + lz * sr;
        let y1 = ly;
        let z1 = -lx * sr + lz * cr;

        let (sp, cp) = self.slope_pitch_deg.to_radians().sin_cos();
        let x2 = x1;
        let y2 = y1 * cp - z1 * sp;
        let z2 = y1 * sp + z1 * cp;

        let (sc, cc) = self.cam_pitch_deg.to_radians().sin_cos();
        let cam_y = y2 * sc - z2 * cc;
        // +y runs down the screen toward the viewer, so it and height both bring a point nearer.
        let cam_depth = 3.6 - y2 * cc - z2 * sc;
        if cam_depth <= 0.4 {
            return None;
        }
        let persp = 3.6 / cam_depth;
        Some(([self.cx + x2 * self.radius * persp, self.cy + cam_y * self.radius * persp], persp))
    }

    fn is_3d(&self) -> bool {
        true
    }
}

/// Draws a flat 2D glyph in the chosen visual direction.
pub fn draw_glyph_2d(
    list: &mut DrawList,
    spec: &DinoGlyphSpec,
    dir: GlyphDirection,
    cx: f32,
    cy: f32,
    radius: f32,
    time_s: f32,
    detail_high: bool,
) {
    let proj = FlatProjector { cx, cy, radius };
    let anim = CastAnimation { progress: 0.62, time_s, slope_pitch_deg: 0.0, slope_roll_deg: 0.0, surface: CastSurface::Ground };
    draw_glyph_projected(list, spec, dir, &proj, radius, anim, detail_high);
}

/// Draws a 3D perspective rising glyph on a stylized terrain/water/sky vignette.
pub fn draw_glyph_ground_preview(
    list: &mut DrawList,
    spec: &DinoGlyphSpec,
    dir: GlyphDirection,
    cx: f32,
    cy: f32,
    radius: f32,
    anim: CastAnimation,
) {
    let proj = GroundPreviewProjector::new(cx, cy, radius, anim.slope_pitch_deg, anim.slope_roll_deg);
    draw_glyph_projected(list, spec, dir, &proj, radius, anim, true);
}

// ---------------------------------------------------------------------------
// Core 3D-projected triangle collector
// ---------------------------------------------------------------------------

pub(super) struct Canvas3D<'a, P: GlyphProjector> {
    proj: &'a P,
    base_scale: f32,
    dark_tris: Vec<FCanvasUVTri>,
    solid_tris: Vec<FCanvasUVTri>,
    glow_tris: Vec<FCanvasUVTri>,
}

impl<'a, P: GlyphProjector> Canvas3D<'a, P> {
    pub(super) fn new(proj: &'a P, base_scale: f32) -> Self {
        Self {
            proj,
            base_scale,
            dark_tris: Vec::with_capacity(128),
            solid_tris: Vec::with_capacity(256),
            glow_tris: Vec::with_capacity(256),
        }
    }

    pub(super) fn flush(self, list: &mut DrawList) {
        if !self.dark_tris.is_empty() {
            list.draw_fcanvas_tris(self.dark_tris, TextureRef::White, BlendMode::Translucent);
        }
        if !self.solid_tris.is_empty() {
            list.draw_fcanvas_tris(self.solid_tris, TextureRef::White, BlendMode::Translucent);
        }
        if !self.glow_tris.is_empty() {
            list.draw_fcanvas_tris(self.glow_tris, TextureRef::White, BlendMode::Additive);
        }
    }

    fn pt(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)> {
        self.proj.project(lx, ly, lz)
    }

    fn line_to(dst: &mut Vec<FCanvasUVTri>, a: [f32; 2], b: [f32; 2], width: f32, col: Color) {
        if col.a <= 0.002 || width <= 0.05 {
            return;
        }
        dst.extend_from_slice(&segment_tris(a, b, width.max(0.75), col));
    }

    pub(super) fn stroke_3d(&mut self, pts: &[[f32; 3]], width_rel: f32, core: Color, glow: Color, scorch: Color) {
        self.stroke_with(polyline_tris, pts, width_rel, core, glow, scorch);
    }

    /// `stroke_3d` for a circle or any curve without corners.
    pub(super) fn curve_3d(&mut self, pts: &[[f32; 3]], width_rel: f32, core: Color, glow: Color, scorch: Color) {
        self.stroke_with(strip_tris, pts, width_rel, core, glow, scorch);
    }

    fn stroke_with(&mut self, tris: fn(&[[f32; 2]], f32, Color) -> Vec<FCanvasUVTri>, pts: &[[f32; 3]], width_rel: f32, core: Color, glow: Color, scorch: Color) {
        if pts.len() < 2 {
            return;
        }
        let mut screen: Vec<([f32; 2], f32)> = Vec::with_capacity(pts.len());
        for p in pts {
            if let Some(q) = self.pt(p[0], p[1], p[2]) {
                screen.push(q);
            }
        }
        if screen.len() < 2 {
            return;
        }
        let avg_s: f32 = screen.iter().map(|(_, s)| *s).sum::<f32>() / screen.len() as f32;
        let w = (width_rel * self.base_scale * avg_s).max(0.9);
        let raw_pts: Vec<[f32; 2]> = screen.iter().map(|(p, _)| *p).collect();
        if scorch.a > 0.01 {
            self.dark_tris.extend(tris(&raw_pts, (w * 2.15).max(w + 2.0), scorch));
        }
        if core.a > 0.01 {
            self.solid_tris.extend(tris(&raw_pts, w, core));
        }
        if glow.a > 0.01 {
            self.glow_tris.extend(tris(&raw_pts, w * 2.1, glow.with_alpha(glow.a * 0.34)));
            self.glow_tris.extend(tris(&raw_pts, (w * 0.55).max(0.75), glow.with_alpha(glow.a * 0.62)));
        }
    }

    pub(super) fn fill_poly_3d(&mut self, pts: &[[f32; 3]], col: Color, additive: bool) {
        if pts.len() < 3 || col.a <= 0.002 {
            return;
        }
        let mut sc: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
        for p in pts {
            if let Some((q, _)) = self.pt(p[0], p[1], p[2]) {
                sc.push(q);
            }
        }
        if sc.len() < 3 {
            return;
        }
        let dst = if additive { &mut self.glow_tris } else { &mut self.solid_tris };
        for i in 1..sc.len() - 1 {
            dst.push(solid_tri(sc[0], sc[i], sc[i + 1], col));
        }
    }

    /// Filled faceted triangle (used by Direction C's angular Tek-Relic origami shards).
    pub(super) fn fill_tri_3d(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], col: Color, edge_col: Color, additive: bool) {
        let (Some((pa, _)), Some((pb, _)), Some((pc, _))) = (self.pt(a[0], a[1], a[2]), self.pt(b[0], b[1], b[2]), self.pt(c[0], c[1], c[2])) else {
            return;
        };
        if col.a > 0.005 {
            let dst = if additive { &mut self.glow_tris } else { &mut self.solid_tris };
            dst.push(solid_tri(pa, pb, pc, col));
        }
        if edge_col.a > 0.005 {
            self.stroke_3d(&[a, b, c, a], 0.018, edge_col, edge_col.with_alpha(0.55 * edge_col.a), Color::rgba(0.0, 0.0, 0.0, 0.0));
        }
    }

    pub(super) fn radial_disc(&mut self, r: f32, lz: f32, segs: usize, center_col: Color, additive: bool) {
        if center_col.a <= 0.002 || r <= 0.001 {
            return;
        }
        let Some((c, _)) = self.pt(0.0, 0.0, lz) else { return };
        let c_lin = center_col.to_linear();
        let e_lin = center_col.with_alpha(0.0).to_linear();
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * TAU;
            let (Some((p0, _)), Some((p1, _))) = (self.pt(a0.cos() * r, a0.sin() * r, lz), self.pt(a1.cos() * r, a1.sin() * r, lz)) else {
                continue;
            };
            let dst = if additive { &mut self.glow_tris } else { &mut self.dark_tris };
            dst.push(FCanvasUVTri {
                v0_pos: c,
                v0_uv: [0.0; 2],
                v0_color: c_lin,
                v1_pos: p0,
                v1_uv: [0.0; 2],
                v1_color: e_lin,
                v2_pos: p1,
                v2_uv: [0.0; 2],
                v2_color: e_lin,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn arc_3d(&mut self, r: f32, lz: f32, a_start: f32, a_end: f32, segs: usize, width_rel: f32, core: Color, glow: Color, scorch: Color) {
        let mut pts = Vec::with_capacity(segs + 1);
        for i in 0..=segs {
            let t = i as f32 / segs as f32;
            let a = a_start + (a_end - a_start) * t;
            pts.push([a.cos() * r, a.sin() * r, lz]);
        }
        self.curve_3d(&pts, width_rel, core, glow, scorch);
    }

    pub(super) fn star_node(&mut self, lx: f32, ly: f32, lz: f32, size_rel: f32, col: Color, spikes: bool) {
        let Some((p, s)) = self.pt(lx, ly, lz) else { return };
        let r = (size_rel * self.base_scale * s).max(1.4);
        self.glow_tris.extend(circle_fan_tris(p[0], p[1], r * 2.5, 10, col.with_alpha(col.a * 0.30)));
        self.solid_tris.extend(circle_fan_tris(p[0], p[1], r * 0.72, 8, Color::rgba(1.0, 1.0, 1.0, col.a)));
        if spikes {
            let long = r * 3.4;
            let thin = (r * 0.32).max(0.75);
            for (dx, dy) in [(long, 0.0), (0.0, long)] {
                Self::line_to(&mut self.glow_tris, [p[0] - dx, p[1] - dy], [p[0] + dx, p[1] + dy], thin, col.with_alpha(col.a * 0.90));
            }
        }
    }

    pub(super) fn vertical_pillar(&mut self, lx: f32, ly: f32, z0: f32, z1: f32, width_rel: f32, col: Color) {
        if !self.proj.is_3d() || z1 <= z0 || col.a <= 0.005 {
            return;
        }
        let (Some((p0, s0)), Some((p1, s1))) = (self.pt(lx, ly, z0), self.pt(lx, ly, z1)) else { return };
        let dx = p1[0] - p0[0];
        let dy = p1[1] - p0[1];
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.5 {
            return;
        }
        let nx = -dy / len;
        let ny = dx / len;
        let hw0 = (width_rel * self.base_scale * s0).max(1.2);
        let hw1 = (width_rel * 0.30 * self.base_scale * s1).max(0.5);
        let c0 = col.to_linear();
        let c1 = col.with_alpha(0.0).to_linear();
        let l0 = [p0[0] - nx * hw0, p0[1] - ny * hw0];
        let r0 = [p0[0] + nx * hw0, p0[1] + ny * hw0];
        let l1 = [p1[0] - nx * hw1, p1[1] - ny * hw1];
        let r1 = [p1[0] + nx * hw1, p1[1] + ny * hw1];
        self.glow_tris.push(FCanvasUVTri { v0_pos: l0, v0_uv: [0.0; 2], v0_color: c0, v1_pos: r0, v1_uv: [0.0; 2], v1_color: c0, v2_pos: r1, v2_uv: [0.0; 2], v2_color: c1 });
        self.glow_tris.push(FCanvasUVTri { v0_pos: l0, v0_uv: [0.0; 2], v0_color: c0, v1_pos: r1, v1_uv: [0.0; 2], v1_color: c1, v2_pos: l1, v2_uv: [0.0; 2], v2_color: c1 });
    }
}

fn cast_envelope(progress: f32) -> (f32, f32, f32) {
    let p = progress.clamp(0.0, 1.0);
    let ease_out = |t: f32| 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
    let fade = if p < 0.12 {
        ease_out(p / 0.12)
    } else if p > 0.82 {
        1.0 - ease_out((p - 0.82) / 0.18)
    } else {
        1.0
    };
    let rise = if p < 0.45 {
        ease_out(p / 0.45)
    } else if p > 0.82 {
        1.0 + (p - 0.82) * 1.2
    } else {
        1.0 + ((p - 0.45) * PI * 2.4).sin() * 0.04
    };
    let burst = if (0.36..=0.74).contains(&p) {
        ((p - 0.36) / 0.38 * PI).sin()
    } else {
        0.0
    };
    (fade, rise, burst)
}

/// Draws `spec` in `dir` through `proj`, with completely distinct shape language AND cast motion per direction!
pub fn draw_glyph_projected<P: GlyphProjector>(
    list: &mut DrawList,
    spec: &DinoGlyphSpec,
    dir: GlyphDirection,
    proj: &P,
    base_scale: f32,
    anim: CastAnimation,
    detail_high: bool,
) {
    let (fade, rise, burst) = cast_envelope(anim.progress);
    if fade <= 0.01 {
        return;
    }

    let mut c = Canvas3D::new(proj, base_scale);
    let pri = spec.primary.with_alpha(fade);
    let sec = spec.secondary.with_alpha(fade);
    let glow = spec.glow.with_alpha(fade);
    let scorch_alpha = match anim.surface {
        CastSurface::Snow => 0.94 * fade,
        CastSurface::DarkCave => 0.56 * fade,
        _ => 0.80 * fade,
    };
    let scorch = spec.scorch.with_alpha(scorch_alpha);
    let rot_dir = if spec.rune_seed & 1 == 0 { 1.0 } else { -1.0 };
    let rot_slow = anim.time_s * 0.24 * rot_dir;
    let rot_fast = -anim.time_s * 0.52 * rot_dir;
    let emblem_scale = match spec.size {
        SizeClass::Tiny => 0.50,
        SizeClass::Small => 0.54,
        SizeClass::Medium => 0.58,
        SizeClass::Large => 0.60,
        SizeClass::Massive => 0.62,
        SizeClass::Colossal => 0.64,
    };

    match dir {
        // =========================================================================
        // DIRECTION A: RUNIC GRIMOIRE — Carved Stone & Erupting Arcane Seal
        // Motion: scorch burns into ground -> carved rings lock -> bold emblem erupts upward on pillars!
        // =========================================================================
        GlyphDirection::RunicGrimoire => {
            let lift_z = if proj.is_3d() { 0.34 * rise } else { 0.0 };
            let snow_boost = if anim.surface == CastSurface::Snow { 0.96 } else { 0.86 };

            // In 3D mode, break up the terrain/water/air FIRST: radiating fissures, heaved rock
            // slabs & dirt clods with lit inner faces, flying pebbles, and wide ground bounce-light!
            if proj.is_3d() {
                draw_ground_eruption(&mut c, spec, anim.surface, rot_slow, rise, fade, burst, pri, sec, glow, scorch, detail_high);
            } else {
                c.radial_disc(1.32, 0.0, 32, pri.with_alpha((0.24 + 0.14 * burst) * fade), true);
                c.radial_disc(1.06, 0.0, 32, scorch.with_alpha(scorch_alpha * snow_boost), false);
            }

            draw_runic_frame(&mut c, spec, rot_slow, rot_fast, lift_z, fade, burst, pri, sec, glow, scorch, detail_high);
            if spec.variant != VariantKind::Standard && detail_high {
                draw_variant_overlay(&mut c, spec.variant, rot_slow, lift_z * 0.45, sec, glow, scorch);
            }
            draw_runic_emblem(&mut c, spec, emblem_scale, lift_z * 1.18, pri, sec, glow, scorch);

            if proj.is_3d() && detail_high {
                let pillar_h = 0.98 * rise + 0.38 * burst;
                let pillars = spec.spokes.clamp(4, 8);
                for i in 0..pillars {
                    let a = rot_slow * 1.15 + (i as f32 / pillars as f32) * TAU;
                    let r_p = if spec.outer_motif == OuterMotif::TitanFissures { 0.96 } else { 0.88 };
                    c.vertical_pillar(a.cos() * r_p, a.sin() * r_p, 0.0, pillar_h * 0.82, 0.052, pri.with_alpha(0.36 * fade));
                }
                c.vertical_pillar(0.0, 0.0, 0.0, pillar_h * 1.22, 0.20, glow.with_alpha((0.22 + 0.26 * burst) * fade));
                if spec.outer_motif == OuterMotif::TitanFissures {
                    // Giga / colossal ring breaks into staggered rising rage arcs!
                    for k in 0..4 {
                        let a0 = rot_fast * 0.6 + k as f32 * PI * 0.5 + 0.12;
                        c.arc_3d(0.84 + (k % 2) as f32 * 0.10, lift_z * (1.35 + k as f32 * 0.12), a0, a0 + 0.95, 10, 0.022, pri, glow, scorch);
                    }
                } else {
                    c.arc_3d(0.76, lift_z * 1.60, 0.0, TAU, 36, 0.017, sec.with_alpha(0.76 * fade), glow.with_alpha(0.65 * fade), Color::rgba(0.0, 0.0, 0.0, 0.0));
                }
                for i in 0..12 {
                    let phase = (anim.time_s * 0.55 + i as f32 * 0.083) % 1.0;
                    let a = rot_fast * 1.4 + i as f32 * 2.1;
                    let r = 0.28 + ((i * 37) % 10) as f32 * 0.082;
                    let z = phase * (1.18 * rise + 0.22);
                    c.star_node(a.cos() * r, a.sin() * r, z, 0.022, glow.with_alpha((1.0 - phase) * fade), i % 3 == 0);
                }
            }
        }

        // =========================================================================
        // DIRECTION B: ASTRAL STAR-MAP — Starlight Constellation & Gimbaled Brass Astrolabe
        // Motion: stars spiral inward along curved orbits -> lock into skeletal star-web -> gimbaled rings tilt in 3D!
        // =========================================================================
        GlyphDirection::AstralStarMap => {
            let converge = (anim.progress / 0.42).clamp(0.0, 1.0);
            let ease_conv = 1.0 - (1.0 - converge).powi(3);
            let swirl_rad = (1.0 - ease_conv) * 1.65;
            let z_hover = if proj.is_3d() { 0.30 * ease_conv + 0.06 * (anim.time_s * 1.8).sin() } else { 0.0 };

            // Deep starfield nebula wash (NO heavy black stone ring!)
            c.radial_disc(1.24, 0.0, 32, Color::hex(0x0A1432, 0.72 * fade), false);
            c.radial_disc(0.95, z_hover * 0.3, 28, pri.with_alpha((0.22 + 0.14 * burst) * fade), true);

            draw_astral_astrolabe(&mut c, spec, rot_slow, rot_fast, z_hover, anim.progress, fade, pri, sec, glow, detail_high);
            if spec.variant != VariantKind::Standard && detail_high {
                draw_variant_overlay(&mut c, spec.variant, rot_slow, z_hover * 0.5, sec, glow, Color::rgba(0.0, 0.0, 0.0, 0.0));
            }
            // Pure star-node constellation skeleton (radically different shape language from A & C!)
            draw_astral_constellation(&mut c, spec, emblem_scale * 1.06, z_hover, ease_conv, swirl_rad, pri, sec, glow, fade);
        }

        // =========================================================================
        // DIRECTION C: PRIMAL TEK-RELIC — 100% Hard-Edged Faceted Origami & Holo Scan-Plane
        // Motion: bright laser scan-plane sweeps upward, materializing faceted shard triangles + lock brackets!
        // =========================================================================
        GlyphDirection::PrimalTekRelic => {
            let scan_t = (anim.progress / 0.55).clamp(0.0, 1.0);
            let scan_z = if proj.is_3d() { scan_t * 0.88 } else { 0.0 };
            let lift_z = if proj.is_3d() { 0.24 * rise } else { 0.0 };

            // Angular octagonal dark holo-pad (zero circles!)
            draw_tek_relic_frame(&mut c, spec, rot_slow, rot_fast, lift_z, scan_z, scan_t, fade, burst, pri, sec, glow, scorch, detail_high);
            if spec.variant != VariantKind::Standard && detail_high {
                draw_variant_overlay(&mut c, spec.variant, rot_slow, lift_z * 0.5, sec, glow, scorch);
            }
            // Faceted low-poly/origami triangular beast shards (completely angular — zero curved strokes!)
            draw_tek_faceted_emblem(&mut c, spec, emblem_scale * 1.02, lift_z, scan_t, pri, sec, glow, fade);
        }
    }

    c.flush(list);
}

// ---------------------------------------------------------------------------
// Terrain-Breaking Ground / Water / Air Eruption (cracks, heaved rocks/dirt, bounce light!)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_ground_eruption<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    surface: CastSurface,
    rot_slow: f32,
    rise: f32,
    fade: f32,
    burst: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
    detail_high: bool,
) {
    let none = Color::rgba(0.0, 0.0, 0.0, 0.0);
    let seed = spec.rune_seed;

    // 1. Wide ambient environmental bounce-light washing over the surrounding terrain!
    c.radial_disc(1.95, 0.0, 36, pri.with_alpha((0.28 + 0.18 * burst) * fade), true);
    c.radial_disc(1.42, 0.0, 32, sec.with_alpha((0.18 + 0.12 * burst) * fade), true);

    match surface {
        CastSurface::Water => {
            // Churning dark abyss pit + broken white-cyan foam wave crests + rising spray droplets!
            c.radial_disc(1.18, 0.0, 32, Color::hex(0x03111A, 0.88 * fade), false);
            let foam = Color::hex(0xD8FAFF, 0.82 * fade);
            for ring in 0..3 {
                let rr = 1.05 + ring as f32 * 0.22 + rise * 0.08;
                let segs = 6 + ring * 2;
                for k in 0..segs {
                    let a0 = rot_slow * (1.0 - ring as f32 * 0.3) + (k as f32 / segs as f32) * TAU;
                    let span = (TAU / segs as f32) * 0.62;
                    c.arc_3d(rr, 0.02 + ring as f32 * 0.015, a0, a0 + span, 6, 0.024 - ring as f32 * 0.005, foam, glow.with_alpha(0.55 * fade), none);
                }
            }
            if detail_high {
                // Rising glistening water-spray arcs & splash droplets breaking the surface
                for i in 0..18 {
                    let h = seed.wrapping_mul(6364136223846793005).wrapping_add((i as u64).wrapping_mul(1442695040888963407));
                    let a = ((h & 0xFFFF) as f32 / 65535.0) * TAU + rot_slow * 0.5;
                    let r = 0.72 + (((h >> 16) & 0xFF) as f32 / 255.0) * 0.78;
                    let z = (0.08 + (((h >> 24) & 0xFF) as f32 / 255.0) * 0.72) * rise;
                    c.star_node(a.cos() * r, a.sin() * r, z, 0.022, foam, false);
                }
            }
        }
        CastSurface::Air => {
            // Torn swirling atmospheric wind-vortex ribbons + sunlit cloud wisps!
            c.radial_disc(1.12, 0.0, 28, scorch.with_alpha(0.55 * fade), false);
            let wisp = Color::hex(0xE8F6FF, 0.68 * fade);
            for k in 0..4 {
                let base_a = rot_slow * 1.4 + k as f32 * PI * 0.5;
                let mut ribbon = Vec::with_capacity(14);
                for j in 0..14 {
                    let t = j as f32 / 13.0;
                    let a = base_a + t * 2.1;
                    let r = 1.42 - t * 0.55;
                    let z = t * 1.05 * rise;
                    ribbon.push([a.cos() * r, a.sin() * r, z]);
                }
                c.stroke_3d(&ribbon, 0.020, wisp, glow.with_alpha(0.45 * fade), none);
            }
        }
        CastSurface::Ground | CastSurface::Snow | CastSurface::DarkCave => {
            // Sunken fractured earth pit directly beneath the glyph (dark scorched core!)
            let pit_col = match surface {
                CastSurface::Snow => Color::hex(0x161D24, 0.92 * fade),
                CastSurface::DarkCave => Color::hex(0x0B0509, 0.90 * fade),
                CastSurface::Ground => Color::hex(0x140D09, 0.90 * fade),
                _ => scorch,
            };
            c.radial_disc(1.06, 0.0, 32, pit_col, false);

            // 2. Shattered radial earth fissures tearing FAR outside the glyph ring (r = 0.45..1.72),
            //    dark jagged chasm edges with molten/elemental light glowing up out of the cracks!
            let crack_count = if spec.size == SizeClass::Colossal { 11 } else if spec.size == SizeClass::Tiny { 6 } else { 8 };
            for i in 0..crack_count {
                let h = seed.wrapping_mul(2862933555777941757).wrapping_add((i as u64).wrapping_mul(3037000493));
                let base_a = (i as f32 / crack_count as f32) * TAU + (((h & 0xFF) as f32 / 255.0) - 0.5) * 0.34;
                let max_r = if spec.outer_motif == OuterMotif::TitanFissures { 1.72 } else { 1.48 }
                    + (((h >> 8) & 0xFF) as f32 / 255.0) * 0.24;
                let mut crack = Vec::with_capacity(6);
                for s in 0..6 {
                    let t = s as f32 / 5.0;
                    let rr = 0.42 + t * (max_r - 0.42) * (0.45 + 0.55 * rise);
                    let jag = ((((h >> (s * 4 + 12)) & 0xF) as f32 / 15.0) - 0.5) * 0.20 * t;
                    let a = base_a + jag;
                    crack.push([a.cos() * rr, a.sin() * rr, 0.0]);
                }
                // Wide dark cracked earth trench
                c.stroke_3d(&crack, 0.046, Color::hex(0x0A0604, 0.92 * fade), none, none);
                // Bright elemental light blazing UP from inside the fissure!
                c.stroke_3d(&crack[..5], 0.017, glow.with_alpha(0.95 * fade), pri.with_alpha(0.85 * fade), none);

                // Secondary forked side-crack on every other fissure
                if detail_high && i % 2 == 0 {
                    let mid = crack[2];
                    let fork_a = base_a + if (h & 1) == 0 { 0.48 } else { -0.48 };
                    let tip = [mid[0] + fork_a.cos() * 0.44 * rise, mid[1] + fork_a.sin() * 0.44 * rise, 0.0];
                    c.stroke_3d(&[mid, tip], 0.026, Color::hex(0x0A0604, 0.85 * fade), none, none);
                    c.stroke_3d(&[mid, tip], 0.010, pri.with_alpha(0.85 * fade), glow.with_alpha(0.65 * fade), none);
                }
            }

            // 3. Heaved-up upturned rock slabs & dirt chunks tilted outward around the breach!
            //    Each slab has TWO faces: earthy/snowy shadowed outer crust + bright glyph-lit inner face!
            let (rock_top, rock_side, clod_col) = match surface {
                CastSurface::Snow => (Color::hex(0xC9D8E6, 0.96 * fade), Color::hex(0x6E8296, 0.96 * fade), Color::hex(0xE4EFF8, 0.92 * fade)),
                CastSurface::DarkCave => (Color::hex(0x2B222A, 0.98 * fade), Color::hex(0x181118, 0.98 * fade), Color::hex(0x3D303A, 0.92 * fade)),
                _ => (Color::hex(0x523E2E, 0.98 * fade), Color::hex(0x332419, 0.98 * fade), Color::hex(0x6B4F37, 0.94 * fade)),
            };
            let slab_count = if detail_high { 12 } else { 6 };
            for i in 0..slab_count {
                let h = seed.wrapping_mul(6364136223846793005).wrapping_add((i as u64).wrapping_mul(1442695040888963407));
                let a = (i as f32 / slab_count as f32) * TAU + (((h & 0xFF) as f32 / 255.0) - 0.5) * 0.25;
                let (sa, ca) = a.sin_cos();
                let (tx, ty) = (-sa, ca);
                let r_in = 0.88 + (((h >> 8) & 0xFF) as f32 / 255.0) * 0.16;
                let r_out = r_in + 0.24 + (((h >> 16) & 0xFF) as f32 / 255.0) * 0.14;
                let half_w = 0.11 + (((h >> 24) & 0xFF) as f32 / 255.0) * 0.08;
                let tilt_z = (0.12 + (((h >> 32) & 0xFF) as f32 / 255.0) * 0.18) * rise;

                // Inner lifted edge (facing the glowing pit) & outer grounded edge
                let in_l = [ca * r_in + tx * half_w * 0.85, sa * r_in + ty * half_w * 0.85, tilt_z];
                let in_r = [ca * r_in - tx * half_w * 0.85, sa * r_in - ty * half_w * 0.85, tilt_z * 0.92];
                let out_l = [ca * r_out + tx * half_w, sa * r_out + ty * half_w, 0.0];
                let out_r = [ca * r_out - tx * half_w, sa * r_out - ty * half_w, 0.0];
                let base_l = [ca * (r_in - 0.03) + tx * half_w * 0.78, sa * (r_in - 0.03) + ty * half_w * 0.78, 0.0];
                let base_r = [ca * (r_in - 0.03) - tx * half_w * 0.78, sa * (r_in - 0.03) - ty * half_w * 0.78, 0.0];

                // Dark shadow beneath the upturned slab
                c.fill_poly_3d(&[base_l, base_r, out_r, out_l], Color::rgba(0.02, 0.01, 0.01, 0.65 * fade), false);
                // Outer sloped rock/earth crust
                c.fill_poly_3d(&[in_l, in_r, out_r, out_l], if i % 2 == 0 { rock_top } else { rock_side }, false);
                // Inner broken underside face catching intense elemental bounce light!
                let lit_under = Color::rgba(
                    (rock_top.r * 0.30 + pri.r * 0.70).min(1.0),
                    (rock_top.g * 0.30 + pri.g * 0.70).min(1.0),
                    (rock_top.b * 0.30 + pri.b * 0.70).min(1.0),
                    0.96 * fade,
                );
                c.fill_poly_3d(&[base_l, base_r, in_r, in_l], lit_under, false);
                // Bright glowing rim along the cracked lip of the rock slab!
                c.stroke_3d(&[in_l, in_r], 0.012, glow.with_alpha(0.88 * fade), pri.with_alpha(0.65 * fade), none);
            }

            // 4. Kicked-up flying dirt crumbs, gravel pebbles & hovering rock chips!
            if detail_high {
                for i in 0..22 {
                    let h = seed.wrapping_mul(1103515245).wrapping_add((i as u64).wrapping_mul(2654435761));
                    let a = ((h & 0xFFFF) as f32 / 65535.0) * TAU + rot_slow * 0.35;
                    let r = 0.55 + (((h >> 16) & 0xFF) as f32 / 255.0) * 0.98;
                    let z = (0.06 + (((h >> 24) & 0xFF) as f32 / 255.0) * 0.78) * rise;
                    let sz = 0.024 + (((h >> 32) & 0xF) as f32 / 15.0) * 0.032;
                    let (sa, ca) = a.sin_cos();
                    let p0 = [ca * r, sa * r, z + sz];
                    let p1 = [ca * (r + sz) - sa * sz * 0.7, sa * (r + sz) + ca * sz * 0.7, z];
                    let p2 = [ca * (r - sz * 0.6) + sa * sz * 0.8, sa * (r - sz * 0.6) - ca * sz * 0.8, z - sz * 0.4];
                    c.fill_tri_3d(p0, p1, p2, clod_col, pri.with_alpha(0.55 * fade), false);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// DIRECTION A: Runic Grimoire Frame + Bold Heraldic Emblems
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_runic_frame<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    rot_slow: f32,
    rot_fast: f32,
    lift_z: f32,
    fade: f32,
    burst: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
    detail_high: bool,
) {
    let segs = if detail_high { 48 } else { 24 };
    let ring_radii: &[f32] = match spec.ring_count {
        1 => &[0.86],
        2 => &[0.92, 0.68],
        3 => &[0.96, 0.78, 0.62],
        _ => &[0.98, 0.84, 0.70, 0.58],
    };

    for (idx, &r) in ring_radii.iter().enumerate() {
        let z = if idx == 0 { 0.0 } else { lift_z * (idx as f32 * 0.16) };
        let col = if idx % 2 == 0 { pri } else { sec };
        let w = if idx == 0 { 0.034 } else { 0.020 };
        if spec.outer_motif == OuterMotif::TitanFissures && idx < 2 {
            // SHATTERED TECTONIC RING (Giganotosaurus / colossal): outer rings violently fractured
            // into staggered offset fault-arcs with shifting radii & tilted heights!
            let shards = if idx == 0 { 5 } else { 4 };
            for k in 0..shards {
                let a0 = rot_slow * (if idx == 0 { 0.8 } else { -1.1 }) + (k as f32 / shards as f32) * TAU + 0.14;
                let a1 = a0 + (TAU / shards as f32) - 0.34;
                let r_off = r + if k % 2 == 0 { 0.065 } else { -0.045 };
                let z_off = z + if k % 2 == 0 { lift_z * 0.24 } else { 0.0 };
                c.arc_3d(r_off, z_off, a0, a1, 10, w * 1.18, col, glow.with_alpha(0.80 * fade), scorch);
                // Jagged break end-caps
                let (s0, c0) = a0.sin_cos();
                let (s1, c1) = a1.sin_cos();
                c.stroke_3d(&[[c0 * (r_off - 0.06), s0 * (r_off - 0.06), z_off], [c0 * (r_off + 0.08), s0 * (r_off + 0.08), z_off]], 0.020, glow, glow, scorch);
                c.stroke_3d(&[[c1 * (r_off - 0.06), s1 * (r_off - 0.06), z_off], [c1 * (r_off + 0.08), s1 * (r_off + 0.08), z_off]], 0.020, glow, glow, scorch);
            }
        } else if spec.locomotion == Locomotion::Flyer && idx == 0 {
            for k in 0..4 {
                let a0 = rot_slow + k as f32 * PI * 0.5 + 0.14;
                let a1 = a0 + PI * 0.5 - 0.28;
                c.arc_3d(r, z, a0, a1, segs / 4, w * 1.1, col, glow.with_alpha(0.7 * fade), scorch);
            }
        } else if spec.locomotion == Locomotion::Swimmer && idx == 0 {
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = rot_slow + (i as f32 / segs as f32) * TAU;
                let rr = r + (a * 10.0).sin() * 0.048;
                pts.push([a.cos() * rr, a.sin() * rr, z]);
            }
            c.stroke_3d(&pts, w, col, glow.with_alpha(0.75 * fade), scorch);
        } else {
            c.arc_3d(r, z, 0.0, TAU, segs, w, col, glow.with_alpha((0.55 + 0.3 * burst) * fade), scorch);
        }
    }

    let n = spec.spokes.max(5);
    for i in 0..n {
        let a = rot_slow + (i as f32 / n as f32) * TAU;
        let (sa, ca) = a.sin_cos();
        let (tx, ty) = (-sa, ca);
        match spec.outer_motif {
            OuterMotif::CarvedPillars => {
                let p0 = [ca * 0.78, sa * 0.78, 0.0];
                let p1 = [ca * 1.07, sa * 1.07, 0.0];
                c.stroke_3d(&[p0, p1], 0.028, pri, glow, scorch);
                if detail_high {
                    let a_l = [ca * 0.90 + tx * 0.08, sa * 0.90 + ty * 0.08, 0.0];
                    let a_r = [ca * 0.90 - tx * 0.08, sa * 0.90 - ty * 0.08, 0.0];
                    c.stroke_3d(&[a_l, p1, a_r], 0.018, sec, glow.with_alpha(0.6 * fade), scorch);
                }
            }
            OuterMotif::PlayfulDots => {
                c.star_node(ca * 0.94, sa * 0.94, 0.0, 0.044, pri, false);
                let a_mid = a + PI / n as f32;
                c.star_node(a_mid.cos() * 0.74, a_mid.sin() * 0.74, 0.0, 0.024, sec, false);
                if detail_high {
                    let tip = [ca * 1.08, sa * 1.08, 0.0];
                    let leaf_l = [ca * 0.96 + tx * 0.06, sa * 0.96 + ty * 0.06, 0.0];
                    let leaf_r = [ca * 0.96 - tx * 0.06, sa * 0.96 - ty * 0.06, 0.0];
                    c.stroke_3d(&[leaf_l, tip, leaf_r], 0.017, sec, glow.with_alpha(0.45 * fade), scorch);
                }
            }
            OuterMotif::WindArcs => {
                let tail = [ca * 0.72 - tx * 0.11, sa * 0.72 - ty * 0.11, lift_z * 0.3];
                let mid = [ca * 0.96, sa * 0.96, lift_z * 0.5];
                let tip = [ca * 1.08 + tx * 0.17, sa * 1.08 + ty * 0.17, lift_z * 0.7];
                c.stroke_3d(&[tail, mid, tip], 0.023, sec, glow, scorch);
            }
            OuterMotif::TideWaves => {
                let p0 = [ca * 0.72, sa * 0.72, 0.0];
                let p1 = [ca * 0.92 + tx * 0.08, sa * 0.92 + ty * 0.08, 0.0];
                let p2 = [ca * 1.05, sa * 1.05, 0.0];
                let p3 = [ca * 0.96 - tx * 0.07, sa * 0.96 - ty * 0.07, 0.0];
                c.stroke_3d(&[p0, p1, p2, p3], 0.022, pri, glow, scorch);
            }
            OuterMotif::TitanFissures => {
                let p0 = [ca * 0.62, sa * 0.62, 0.0];
                let p1 = [ca * 0.80 + tx * 0.06, sa * 0.80 + ty * 0.06, 0.0];
                let p2 = [ca * 0.94 - tx * 0.05, sa * 0.94 - ty * 0.05, 0.0];
                let p3 = [ca * 1.13, sa * 1.13, lift_z * 0.35];
                c.stroke_3d(&[p0, p1, p2, p3], 0.026, if i % 2 == 0 { pri } else { sec }, glow, scorch);
            }
            _ => {
                let skew = match spec.outer_motif {
                    OuterMotif::ClawNotches => 0.11,
                    OuterMotif::SpiralVortex => 0.18,
                    _ => 0.0,
                };
                c.stroke_3d(&[[ca * 0.76, sa * 0.76, 0.0], [ca * 1.06 + tx * skew, sa * 1.06 + ty * skew, 0.0]], 0.022, sec, glow, scorch);
            }
        }
    }

    if detail_high && spec.ring_count >= 2 {
        let count = (spec.spokes * 2).clamp(8, 16);
        for i in 0..count {
            let a = rot_fast * 0.4 + (i as f32 / count as f32) * TAU;
            draw_mini_rune(c, a, 0.78, 0.058, lift_z * 0.25, spec.rune_seed.wrapping_add(i as u64 * 17), sec.with_alpha(0.85 * fade), glow.with_alpha(0.55 * fade), scorch);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_mini_rune<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, angle: f32, r: f32, sz: f32, lz: f32, seed: u64, col: Color, glow: Color, scorch: Color) {
    let (s, co) = angle.sin_cos();
    let (cx, cy) = (co * r, s * r);
    let map = |u: f32, v: f32| -> [f32; 3] { [cx + co * (v * sz) - s * (u * sz), cy + s * (v * sz) + co * (u * sz), lz] };
    let pts: Vec<[f32; 3]> = match seed % 5 {
        0 => vec![map(-0.5, -0.7), map(0.0, 0.8), map(0.5, -0.7)],
        1 => vec![map(-0.5, 0.6), map(0.0, 0.0), map(0.5, 0.6), map(0.0, -0.8)],
        2 => vec![map(-0.4, -0.7), map(-0.4, 0.7), map(0.5, 0.2), map(-0.4, -0.1)],
        3 => vec![map(-0.5, 0.0), map(0.0, 0.7), map(0.5, 0.0), map(0.0, -0.7), map(-0.5, 0.0)],
        _ => vec![map(-0.5, 0.7), map(0.5, 0.7), map(-0.5, -0.7), map(0.5, -0.7)],
    };
    c.stroke_3d(&pts, 0.013, col, glow, scorch);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_runic_emblem<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    s: f32,
    z: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
) {
    let pt = |x: f32, y: f32| -> [f32; 3] { [x * s, y * s, z] };
    let draw_path = |c: &mut Canvas3D<'_, P>, coords: &[(f32, f32)], col: Color, wm: f32| {
        let pts: Vec<[f32; 3]> = coords.iter().map(|&(x, y)| pt(x, y)).collect();
        c.stroke_3d(&pts, 0.032 * wm, col, glow.with_alpha(0.75 * col.a), scorch);
    };

    match spec.emblem {
        EmblemKind::RexJaw => {
            // Proud side-profile Tyrannosaurus skull + heavy 3-toed apex footprint stamp below!
            c.fill_poly_3d(&[pt(-0.68, -0.26), pt(-0.32, -0.74), pt(0.28, -0.64), pt(0.84, -0.30), pt(0.60, -0.06), pt(-0.18, -0.10)], pri.with_alpha(0.28 * pri.a), false);
            draw_path(c, &[(-0.72, 0.02), (-0.64, -0.40), (-0.30, -0.74), (0.26, -0.66), (0.76, -0.40), (0.88, -0.20), (0.62, -0.06), (-0.12, -0.12)], pri, 1.25);
            draw_path(c, &[(0.04, -0.10), (0.16, 0.08), (0.26, -0.10), (0.40, 0.10), (0.50, -0.09), (0.64, 0.08), (0.74, -0.12)], glow, 0.85);
            draw_path(c, &[(-0.56, 0.14), (-0.18, 0.40), (0.38, 0.48), (0.76, 0.30), (0.52, 0.18), (0.04, 0.22), (-0.28, 0.04)], pri, 1.15);
            // Iconic 3-toed Rex stomp-print crest underneath the jaw!
            draw_path(c, &[(-0.44, 0.72), (-0.24, 0.56), (-0.10, 0.84), (0.04, 0.56), (0.24, 0.80), (0.18, 0.54), (0.44, 0.68)], sec, 0.92);
            c.star_node(pt(-0.12, -0.42)[0], pt(-0.12, -0.42)[1], z, 0.034, glow, true);
        }
        EmblemKind::DodoBird => {
            c.fill_poly_3d(&[pt(-0.56, 0.18), pt(-0.46, -0.16), pt(0.05, -0.16), pt(0.42, 0.18), pt(0.24, 0.56), pt(-0.34, 0.56)], pri.with_alpha(0.28 * pri.a), false);
            draw_path(c, &[(-0.58, 0.22), (-0.48, -0.10), (-0.10, -0.20), (0.22, -0.04), (0.38, 0.26), (0.22, 0.56), (-0.24, 0.60), (-0.54, 0.44), (-0.58, 0.22)], pri, 1.15);
            draw_path(c, &[(0.14, -0.06), (0.18, -0.44), (0.34, -0.62), (0.56, -0.56), (0.58, -0.34)], pri, 1.10);
            draw_path(c, &[(0.54, -0.52), (0.86, -0.46), (0.94, -0.24), (0.82, -0.10), (0.74, -0.24), (0.50, -0.26)], sec, 1.10);
            draw_path(c, &[(0.28, -0.62), (0.16, -0.84), (0.36, -0.66), (0.42, -0.86)], sec, 0.78);
            draw_path(c, &[(-0.56, 0.14), (-0.82, -0.04), (-0.68, -0.22), (-0.50, -0.08)], sec, 0.90);
            draw_path(c, &[(-0.26, 0.12), (0.04, 0.08), (0.14, 0.28), (-0.14, 0.36)], glow, 0.80);
            draw_path(c, &[(-0.14, 0.58), (-0.14, 0.82), (-0.28, 0.86), (-0.14, 0.82), (0.02, 0.86)], sec, 0.85);
            draw_path(c, &[(0.14, 0.56), (0.14, 0.82), (0.04, 0.86), (0.14, 0.82), (0.28, 0.86)], sec, 0.85);
            c.star_node(pt(0.40, -0.46)[0], pt(0.40, -0.46)[1], z, 0.028, glow, false);
        }
        EmblemKind::ArgentWings => {
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(0.0, -0.12), (sign * 0.26, -0.44), (sign * 0.66, -0.62), (sign * 0.98, -0.42), (sign * 0.78, -0.16), (sign * 0.90, 0.02), (sign * 0.64, 0.12), (sign * 0.72, 0.28), (sign * 0.34, 0.22), (0.0, 0.14)], pri, 1.15);
                draw_path(c, &[(sign * 0.16, -0.16), (sign * 0.52, -0.34), (sign * 0.72, -0.22)], sec, 0.82);
                draw_path(c, &[(sign * 0.18, 0.00), (sign * 0.48, -0.06), (sign * 0.62, 0.08)], glow, 0.75);
                draw_path(c, &[(sign * 0.10, 0.30), (sign * 0.24, 0.54), (sign * 0.36, 0.48)], sec, 0.85);
            }
            draw_path(c, &[(-0.14, -0.42), (-0.06, -0.78), (0.12, -0.84), (0.26, -0.68), (0.12, -0.64), (0.14, -0.42)], sec, 1.05);
            draw_path(c, &[(-0.22, 0.66), (-0.08, 0.34), (0.0, 0.78), (0.08, 0.34), (0.22, 0.66)], pri, 0.95);
            c.star_node(pt(0.06, -0.70)[0], pt(0.06, -0.70)[1], z, 0.026, glow, true);
        }
        EmblemKind::MegalodonFin => {
            c.fill_poly_3d(&[pt(-0.18, -0.10), pt(0.04, -0.88), pt(0.32, -0.26), pt(0.24, 0.04)], pri.with_alpha(0.28 * pri.a), false);
            draw_path(c, &[(-0.26, -0.06), (-0.08, -0.58), (0.16, -0.92), (0.20, -0.46), (0.34, -0.14)], pri, 1.30);
            draw_path(c, &[(-0.78, 0.26), (-0.34, -0.06), (0.34, -0.14), (0.90, 0.04), (0.58, 0.26), (0.06, 0.30), (-0.42, 0.24), (-0.78, 0.26)], pri, 1.10);
            draw_path(c, &[(-0.76, 0.24), (-0.98, -0.22), (-0.64, 0.08), (-0.76, 0.24), (-0.94, 0.66), (-0.58, 0.34)], sec, 1.05);
            draw_path(c, &[(0.18, 0.26), (0.04, 0.68), (0.38, 0.32)], sec, 0.95);
            for i in 0..3 {
                let gx = 0.22 + i as f32 * 0.09;
                draw_path(c, &[(gx, -0.02), (gx - 0.04, 0.14)], glow, 0.72);
            }
            draw_path(c, &[(-0.34, 0.68), (-0.18, 0.48), (-0.02, 0.72), (0.14, 0.48), (0.30, 0.72), (0.46, 0.50), (0.60, 0.68)], glow, 0.88);
            c.star_node(pt(0.62, 0.00)[0], pt(0.62, 0.00)[1], z, 0.028, glow, false);
        }
        EmblemKind::GigaTitanMaw => {
            // RADICALLY DIFFERENT FROM REX: Symmetrical FRONT-FACING colossal gaping jaws +
            // towering jagged dorsal spine crown + vertical volcanic heart-rage fissure!
            c.fill_poly_3d(&[pt(-0.66, -0.18), pt(-0.46, -0.68), pt(0.0, -0.94), pt(0.46, -0.68), pt(0.66, -0.18), pt(0.46, 0.74), pt(0.0, 0.94), pt(-0.46, 0.74)], pri.with_alpha(0.24 * pri.a), false);
            for sign in [-1.0f32, 1.0] {
                // Towering flared brow ridge + colossal armored cheekbones
                draw_path(c, &[(0.0, -0.96), (sign * 0.20, -0.68), (sign * 0.50, -0.82), (sign * 0.64, -0.44), (sign * 0.88, -0.22), (sign * 0.70, 0.12), (sign * 0.56, 0.66), (0.0, 0.96)], pri, 1.32);
                // Massive inward-curved outer fangs (upper & lower, framing the gaping vertical throat!)
                draw_path(c, &[(sign * 0.56, -0.26), (sign * 0.38, 0.08), (sign * 0.48, -0.22), (sign * 0.24, -0.04), (sign * 0.18, -0.32)], glow, 0.95);
                draw_path(c, &[(sign * 0.48, 0.52), (sign * 0.34, 0.22), (sign * 0.22, 0.56), (sign * 0.14, 0.28)], sec, 0.92);
                // Slanted predator eyes glowing under the horned brow
                draw_path(c, &[(sign * 0.20, -0.46), (sign * 0.52, -0.56), (sign * 0.40, -0.36)], glow, 0.92);
                c.star_node(pt(sign * 0.36, -0.48)[0], pt(sign * 0.36, -0.48)[1], z, 0.032, glow, true);
            }
            // Central Giga Rage Heart-Core splitting straight down the gaping maw!
            draw_path(c, &[(0.0, -0.30), (-0.16, 0.02), (0.0, 0.38), (0.16, 0.02), (0.0, -0.30)], sec, 1.05);
            draw_path(c, &[(0.0, -0.96), (0.0, -0.34)], sec, 0.95);
            draw_path(c, &[(0.0, 0.42), (0.0, 0.96)], sec, 0.95);
            c.star_node(pt(0.0, 0.02)[0], pt(0.0, 0.02)[1], z, 0.044, glow, true);
        }
        EmblemKind::RaptorClaw => {
            // Sweeping sickle-claw slash triad!
            draw_path(c, &[(-0.56, 0.64), (-0.42, 0.08), (-0.06, -0.48), (0.58, -0.78), (0.16, -0.22), (-0.08, 0.34), (-0.56, 0.64)], pri, 1.25);
            draw_path(c, &[(-0.78, 0.28), (-0.44, -0.28), (0.14, -0.68)], sec, 0.95);
            draw_path(c, &[(-0.18, 0.78), (0.18, 0.26), (0.74, -0.22)], glow, 0.95);
        }
        EmblemKind::TrikeHorns => {
            // Wide armored frill crown + 3 forward-pointing charging horns!
            draw_path(c, &[(-0.84, -0.18), (-0.64, -0.72), (0.0, -0.84), (0.64, -0.72), (0.84, -0.18), (0.44, 0.14), (0.0, 0.64), (-0.44, 0.14), (-0.84, -0.18)], pri, 1.20);
            draw_path(c, &[(-0.46, -0.24), (-0.68, 0.64), (-0.28, 0.08)], glow, 1.05);
            draw_path(c, &[(0.46, -0.24), (0.68, 0.64), (0.28, 0.08)], glow, 1.05);
            draw_path(c, &[(0.0, 0.22), (0.0, 0.86)], sec, 1.15);
        }
        EmblemKind::StegoPlates => {
            // Arched back crowned with 5 giant diamond back-plates + spiked thagomizer tail!
            draw_path(c, &[(-0.84, 0.34), (-0.36, -0.12), (0.28, -0.06), (0.78, 0.42)], pri, 1.20);
            for (px, py, h) in [(-0.46, -0.04, 0.46), (-0.16, -0.14, 0.66), (0.16, -0.10, 0.60), (0.46, 0.10, 0.42)] {
                draw_path(c, &[(px - 0.12, py), (px, py - h), (px + 0.12, py)], sec, 1.0);
            }
            draw_path(c, &[(-0.78, 0.32), (-0.96, 0.04), (-0.64, 0.26), (-0.88, 0.66)], glow, 0.95);
        }
        EmblemKind::SauropodNeck => {
            // Towering S-curved bronto neck rising above a wide domed body!
            draw_path(c, &[(-0.78, 0.54), (-0.34, 0.14), (0.12, 0.18), (0.26, -0.58), (0.58, -0.78), (0.78, -0.66), (0.48, -0.44), (0.34, 0.34), (0.06, 0.56), (-0.44, 0.54)], pri, 1.22);
            draw_path(c, &[(-0.34, 0.52), (-0.36, 0.86), (-0.10, 0.54), (0.08, 0.86), (0.24, 0.44), (0.34, 0.84)], sec, 1.0);
        }
        EmblemKind::SpinoSail => {
            // Giant fan-shaped ribbed aquatic dorsal sail + long narrow crocodile snout!
            draw_path(c, &[(-0.72, 0.26), (-0.54, -0.52), (-0.06, -0.86), (0.38, -0.54), (0.46, 0.18), (-0.72, 0.26)], pri, 1.22);
            for rx in [-0.40, -0.14, 0.12, 0.32] {
                draw_path(c, &[(rx, 0.20), (rx * 1.15, -0.62 + rx.abs() * 0.5)], sec, 0.82);
            }
            draw_path(c, &[(0.40, 0.24), (0.94, 0.16), (0.86, 0.42), (0.36, 0.44)], glow, 1.05);
        }
        EmblemKind::PteroCrest => {
            // Swept-back spear-crest head + needle beak + angular glider wings!
            draw_path(c, &[(-0.88, -0.56), (0.04, -0.22), (0.92, -0.12), (0.14, 0.08), (-0.42, -0.18)], pri, 1.20);
            draw_path(c, &[(-0.82, 0.52), (-0.18, 0.12), (0.0, 0.72), (0.28, 0.16), (0.84, 0.56)], sec, 1.02);
        }
        EmblemKind::WyvernDragon => {
            // Serpentine coiled dragon neck + twin horned bat-wings + elemental flame breath!
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(0.0, 0.04), (sign * 0.48, -0.78), (sign * 0.94, -0.24), (sign * 0.66, 0.22), (sign * 0.34, 0.08), (0.0, 0.32)], pri, 1.15);
            }
            draw_path(c, &[(0.0, 0.78), (-0.22, 0.42), (0.0, -0.68), (0.22, -0.44), (0.0, -0.88)], glow, 1.08);
        }
        EmblemKind::RockDrakeHood => {
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(0.0, -0.24), (sign * 0.34, -0.78), (sign * 0.74, -0.44), (sign * 0.84, 0.08), (sign * 0.34, 0.22)], pri, 1.15);
                draw_path(c, &[(sign * 0.16, -0.20), (sign * 0.54, -0.48)], sec, 0.85);
            }
            draw_path(c, &[(-0.24, 0.12), (0.0, 0.76), (0.24, 0.12)], glow, 1.05);
            c.star_node(pt(0.0, -0.06)[0], pt(0.0, -0.06)[1], z, 0.032, glow, true);
        }
        EmblemKind::ReaperTail => {
            // Coiled xenomorph blade-tail + alien crescent crest!
            draw_path(c, &[(-0.56, 0.68), (-0.74, 0.02), (-0.34, -0.64), (0.36, -0.66), (0.68, -0.14), (0.34, 0.32), (-0.12, 0.14), (0.12, -0.22)], pri, 1.25);
            draw_path(c, &[(0.32, 0.32), (0.76, 0.62), (0.18, 0.78)], glow, 1.05);
        }
        EmblemKind::AnkyloClub => {
            draw_path(c, &[(-0.64, 0.22), (-0.42, -0.36), (0.14, -0.44), (0.52, -0.14), (0.54, 0.26), (-0.64, 0.22)], pri, 1.20);
            draw_path(c, &[(-0.62, 0.22), (-0.88, 0.54), (-0.62, 0.76), (-0.36, 0.52), (-0.62, 0.22)], sec, 1.15);
            for (x, y) in [(-0.34, -0.36), (-0.08, -0.46), (0.20, -0.40), (0.44, -0.22)] {
                draw_path(c, &[(x, y), (x * 1.22, y - 0.24)], glow, 0.85);
            }
        }
        EmblemKind::KrakenTentacles => {
            // Bulbous kraken mantle + 6 curling symmetrical tentacles!
            draw_path(c, &[(-0.32, -0.12), (-0.38, -0.62), (0.0, -0.88), (0.38, -0.62), (0.32, -0.12)], pri, 1.20);
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(sign * 0.28, -0.12), (sign * 0.76, 0.26), (sign * 0.56, 0.74)], sec, 1.0);
                draw_path(c, &[(sign * 0.14, -0.06), (sign * 0.36, 0.52), (sign * 0.18, 0.84)], glow, 0.92);
            }
        }
        EmblemKind::WhaleFluke => {
            // Sweeping ocean whale tail-fluke rising out of curved waves!
            draw_path(c, &[(0.0, 0.72), (0.0, 0.04), (-0.42, -0.22), (-0.88, -0.58), (-0.38, -0.64), (0.0, -0.28), (0.38, -0.64), (0.88, -0.58), (0.42, -0.22), (0.0, 0.04)], pri, 1.22);
            draw_path(c, &[(-0.68, 0.58), (-0.34, 0.42), (0.0, 0.62), (0.34, 0.42), (0.68, 0.58)], sec, 0.92);
        }
        EmblemKind::MammothTusks => {
            // Twin sweeping curved ivory tusks framing a curling trunk!
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(sign * 0.26, -0.24), (sign * 0.78, 0.08), (sign * 0.82, 0.64), (sign * 0.42, 0.78)], glow, 1.18);
                draw_path(c, &[(sign * 0.24, -0.54), (sign * 0.76, -0.44), (sign * 0.66, -0.06)], sec, 0.95);
            }
            draw_path(c, &[(0.0, -0.68), (0.0, 0.44), (0.22, 0.56), (0.14, 0.34)], pri, 1.20);
        }
        EmblemKind::WolfFang => {
            // Pointed-ear lupine howling mask + sharp jaw fangs!
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(0.0, -0.48), (sign * 0.44, -0.88), (sign * 0.58, -0.22), (sign * 0.44, 0.26), (0.0, 0.78)], pri, 1.18);
                draw_path(c, &[(sign * 0.16, -0.18), (sign * 0.36, -0.28)], glow, 0.90);
            }
            draw_path(c, &[(-0.22, 0.28), (-0.12, 0.52), (0.0, 0.32), (0.12, 0.52), (0.22, 0.28)], sec, 0.92);
        }
        EmblemKind::MantisScythe => {
            // Twin serrated raptorial scythe blades + triangular insect head!
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(sign * 0.14, 0.18), (sign * 0.76, -0.18), (sign * 0.58, -0.78), (sign * 0.28, -0.42)], pri, 1.18);
            }
            draw_path(c, &[(-0.34, -0.34), (0.34, -0.34), (0.0, 0.26), (-0.34, -0.34)], sec, 1.05);
            draw_path(c, &[(0.0, 0.26), (0.0, 0.82)], glow, 0.92);
        }
        EmblemKind::TurtleShell => {
            // Hexagonal armored carapace dome + 4 flippers!
            draw_path(c, &[(-0.44, -0.52), (0.44, -0.52), (0.64, 0.0), (0.44, 0.54), (-0.44, 0.54), (-0.64, 0.0), (-0.44, -0.52)], pri, 1.22);
            draw_path(c, &[(-0.26, -0.26), (0.26, -0.26), (0.36, 0.0), (0.26, 0.26), (-0.26, 0.26), (-0.36, 0.0), (-0.26, -0.26)], sec, 0.88);
            draw_path(c, &[(0.0, -0.52), (0.0, -0.84)], glow, 1.0);
        }
        EmblemKind::ShoulderCritter => {
            // Cute expressive shoulder-companion crest with big ears/plumes & glowing lantern bulb!
            for sign in [-1.0f32, 1.0] {
                draw_path(c, &[(sign * 0.18, -0.34), (sign * 0.62, -0.78), (sign * 0.56, -0.14)], sec, 1.05);
            }
            draw_path(c, &[(-0.48, 0.06), (-0.34, -0.36), (0.34, -0.36), (0.48, 0.06), (0.32, 0.54), (-0.32, 0.54), (-0.48, 0.06)], pri, 1.15);
            c.star_node(pt(0.0, -0.62)[0], pt(0.0, -0.62)[1], z, 0.040, glow, true);
        }
        _ => {
            draw_procedural_emblem(c, spec, s, z, pri, sec, glow, scorch, 0.030);
        }
    }

    // Per-species non-color structural signature (for non-showcase siblings) so no two species
    // sharing a family emblem ever produce the same monochrome silhouette!
    let is_showcase = matches!(spec.species_key.as_str(), "rex" | "dodo" | "argent" | "argentavis" | "megalodon" | "gigant" | "giganotosaurus");
    if !is_showcase && spec.emblem != EmblemKind::Procedural {
        let seed = spec.rune_seed;
        let nodes = 3 + ((seed as usize) % 4);
        let rot = (((seed >> 6) & 0xFF) as f32 / 255.0) * TAU;
        let r_sig = 0.56 + (((seed >> 14) & 0x7) as f32) * 0.025;
        let mut chord = Vec::with_capacity(nodes + 1);
        for i in 0..=nodes {
            let step = if nodes == 5 { 2 } else { 1 };
            let a = rot + ((i * step) as f32 / nodes as f32) * TAU;
            chord.push([a.cos() * r_sig, a.sin() * r_sig, z * 0.65]);
        }
        c.stroke_3d(&chord, 0.014, sec.with_alpha(0.72 * sec.a), glow.with_alpha(0.45 * glow.a), scorch);
        // Asymmetric species crest mark on one quadrant
        let ca = rot + 0.5;
        c.stroke_3d(&[[ca.cos() * 0.62, ca.sin() * 0.62, z * 0.5], [ca.cos() * 0.84, ca.sin() * 0.84, z * 0.5]], 0.022, glow, glow, scorch);
    }
}

// ---------------------------------------------------------------------------
// DIRECTION B: Astral Star-Map — Gimbaled Astrolabe + Pure Star Constellations
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_astral_astrolabe<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    rot_slow: f32,
    rot_fast: f32,
    z_hover: f32,
    progress: f32,
    fade: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    detail_high: bool,
) {
    let gold = Color::hex(0xE8C87A, 0.90 * fade);
    let faint_gold = Color::hex(0xC9A858, 0.45 * fade);
    let starlight = Color::rgba((glow.r * 0.45 + 0.55).min(1.0), (glow.g * 0.45 + 0.55).min(1.0), (glow.b * 0.45 + 0.55).min(1.0), fade);
    let none = Color::rgba(0.0, 0.0, 0.0, 0.0);
    let segs = if detail_high { 56 } else { 24 };

    // Outer ultra-thin brass celestial meridian + crescent moon arc (NO thick stone rings!)
    c.arc_3d(1.00, 0.0, 0.0, TAU, segs, 0.011, gold, faint_gold, none);
    c.arc_3d(0.92, 0.0, rot_slow, rot_slow + PI * 1.35, segs, 0.008, faint_gold, none, none);

    // 3D Gimbaled tilted planetarium rings (tilts dynamically through Z space!)
    let tilt_a = 0.48 + (progress * TAU * 0.5).sin() * 0.22;
    let tilt_b = -0.44 + (progress * TAU * 0.5).cos() * 0.22;
    for &(tilt, yaw, r, col) in &[(tilt_a, rot_slow * 1.4, 0.84, pri), (tilt_b, rot_fast * 0.9, 0.72, sec)] {
        let mut ring = Vec::with_capacity(segs + 1);
        let (sy, cy) = yaw.sin_cos();
        let (st, ct) = tilt.sin_cos();
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * TAU;
            let x0 = a.cos() * r;
            let y0 = a.sin() * r;
            // Tilt out of plane in 3D, or squash into an orbital ellipse in 2D!
            let y1 = y0 * ct;
            let z1 = if c.proj.is_3d() { (z_hover + y0 * st).max(0.02) } else { 0.0 };
            let rx = x0 * cy - y1 * sy;
            let ry = x0 * sy + y1 * cy;
            ring.push([rx, ry, z1]);
        }
        c.stroke_3d(&ring, 0.011, col.with_alpha(0.80 * fade), starlight.with_alpha(0.35 * fade), none);
    }

    // 4-point celestial compass needles extending far past the circle (signature Astral silhouette!)
    if detail_high {
        for k in 0..4 {
            let a = k as f32 * PI * 0.5;
            let (sa, ca) = a.sin_cos();
            let (tx, ty) = (-sa, ca);
            let p_in = [ca * 0.86, sa * 0.86, 0.0];
            let p_tip = [ca * 1.18, sa * 1.18, 0.0];
            let p_l = [ca * 0.98 + tx * 0.05, sa * 0.98 + ty * 0.05, 0.0];
            let p_r = [ca * 0.98 - tx * 0.05, sa * 0.98 - ty * 0.05, 0.0];
            c.fill_poly_3d(&[p_in, p_l, p_tip, p_r], gold.with_alpha(0.75 * fade), false);
            c.star_node(ca * 1.00, sa * 1.00, 0.0, 0.032, starlight, true);
        }
        // Subtle constellation dust field
        for i in 0..14 {
            let h = spec.rune_seed.wrapping_mul(6364136223846793005).wrapping_add((i as u64).wrapping_mul(1442695040888963407));
            let a = ((h & 0xFFFF) as f32 / 65535.0) * TAU + rot_slow * 0.25;
            let r = 0.25 + (((h >> 16) & 0xFF) as f32 / 255.0) * 0.68;
            let z = if c.proj.is_3d() { (((h >> 24) & 0xFF) as f32 / 255.0) * 0.75 } else { 0.0 };
            c.star_node(a.cos() * r, a.sin() * r, z, 0.013, starlight.with_alpha(0.65 * fade), false);
        }
    }
}

/// Pure star-chart skeleton for Direction B: bright twinkling stars connected by ultra-thin constellation lines!
#[allow(clippy::too_many_arguments)]
fn draw_astral_constellation<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    s: f32,
    z: f32,
    ease_conv: f32,
    swirl_rad: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    fade: f32,
) {
    // Full-body posture constellations (entirely different from A's close-up heraldic emblems!)
    let (stars, edges): (Vec<(f32, f32, bool)>, Vec<(usize, usize)>) = match spec.emblem {
        // Rex: full striding bipedal T-Rex skeleton constellation (head -> spine -> tail + legs!)
        EmblemKind::RexJaw => (
            vec![
                (0.72, -0.58, true),  // 0 snout tip
                (0.46, -0.70, true),  // 1 crown
                (0.56, -0.34, false), // 2 lower jaw
                (0.24, -0.38, false), // 3 neck
                (0.02, -0.14, true),  // 4 chest/shoulder
                (-0.24, 0.04, true),  // 5 hip
                (-0.58, 0.14, false), // 6 mid tail
                (-0.92, -0.08, true), // 7 tail tip
                (0.24, 0.08, false),  // 8 tiny arm
                (-0.18, 0.44, false), // 9 knee
                (-0.34, 0.78, true),  // 10 hind foot
                (0.06, 0.68, false),  // 11 front foot
            ],
            vec![(0, 1), (1, 3), (0, 2), (2, 3), (3, 4), (4, 5), (5, 6), (6, 7), (4, 8), (5, 9), (9, 10), (5, 11)],
        ),
        // Dodo: charming plump star-constellation with big beak triangle & round belly
        EmblemKind::DodoBird => (
            vec![
                (0.78, -0.36, true),  // 0 beak tip
                (0.44, -0.62, true),  // 1 head crown
                (0.38, -0.26, false), // 2 throat
                (0.18, -0.02, false), // 3 chest
                (-0.24, -0.16, true), // 4 round back
                (-0.68, -0.18, false),// 5 curly tail
                (-0.52, 0.28, false), // 6 rear belly
                (0.08, 0.46, true),   // 7 belly bottom
                (-0.14, 0.80, false), // 8 left foot
                (0.18, 0.80, false),  // 9 right foot
            ],
            vec![(0, 1), (0, 2), (1, 2), (2, 3), (3, 4), (4, 5), (4, 6), (6, 7), (7, 3), (7, 8), (7, 9)],
        ),
        // Argentavis: soaring sky-constellation (Cygnus-style wide cross of stars!)
        EmblemKind::ArgentWings => (
            vec![
                (0.0, -0.82, true),   // 0 raptor crown
                (0.0, -0.24, true),   // 1 heart star
                (0.0, 0.34, false),   // 2 tail base
                (-0.26, 0.78, false), // 3 left tail
                (0.26, 0.78, false),  // 4 right tail
                (-0.46, -0.48, true), // 5 left elbow
                (-0.96, -0.16, true), // 6 left wingtip
                (-0.62, 0.16, false), // 7 left trailing feather
                (0.46, -0.48, true),  // 8 right elbow
                (0.96, -0.16, true),  // 9 right wingtip
                (0.62, 0.16, false),  // 10 right trailing feather
            ],
            vec![(0, 1), (1, 2), (2, 3), (2, 4), (1, 5), (5, 6), (6, 7), (7, 1), (1, 8), (8, 9), (9, 10), (10, 1)],
        ),
        // Megalodon: sweeping oceanic shark constellation (dorsal apex + forked tail)
        EmblemKind::MegalodonFin => (
            vec![
                (0.92, -0.02, true),  // 0 snout
                (0.32, -0.22, false), // 1 upper body
                (0.08, -0.88, true),  // 2 dorsal fin peak
                (-0.24, -0.14, false),// 3 dorsal rear
                (-0.74, 0.16, true),  // 4 tail peduncle
                (-0.98, -0.34, true), // 5 upper fluke
                (-0.90, 0.64, false), // 6 lower fluke
                (0.04, 0.24, false),  // 7 belly
                (0.20, 0.68, true),   // 8 pectoral tip
                (0.54, 0.22, false),  // 9 jaw
            ],
            vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (4, 6), (4, 7), (7, 8), (7, 9), (9, 0), (1, 7)],
        ),
        // Giganotosaurus: towering colossal constellation spanning the full astrolabe!
        EmblemKind::GigaTitanMaw => (
            vec![
                (0.86, -0.52, true),  // 0 massive snout
                (0.48, -0.78, true),  // 1 high crown
                (0.76, -0.12, true),  // 2 gaping lower jaw
                (0.18, -0.42, true),  // 3 thick neck
                (-0.18, -0.52, true), // 4 spiked dorsal hump
                (-0.46, -0.10, true), // 5 massive hip
                (-0.96, 0.18, true),  // 6 whip tail tip
                (-0.42, 0.42, false), // 7 knee
                (-0.56, 0.84, true),  // 8 hind claw
                (0.04, 0.80, true),   // 9 forward claw
                (0.08, 0.12, false),  // 10 chest star
            ],
            vec![(0, 1), (0, 2), (1, 3), (2, 3), (3, 4), (4, 5), (5, 6), (3, 10), (10, 5), (5, 7), (7, 8), (10, 9)],
        ),
        _ => {
            // Procedural symmetrical constellation for every other dino
            let seed = spec.rune_seed;
            let mut pts = vec![(0.0, -0.78, true), (0.0, 0.0, true), (0.0, 0.74, false)];
            let mut ed = vec![(0, 1), (1, 2)];
            for i in 0..3 {
                let x = 0.34 + (((seed >> (i * 5)) & 0x7) as f32) * 0.08;
                let y = -0.45 + i as f32 * 0.44;
                let li = pts.len();
                pts.push((-x, y, i == 0));
                let ri = pts.len();
                pts.push((x, y, i == 0));
                ed.push((1, li));
                ed.push((1, ri));
                if i > 0 {
                    ed.push((li - 2, li));
                    ed.push((ri - 2, ri));
                }
            }
            (pts, ed)
        }
    };

    // Apply orbital spiral convergence during cast intro!
    let (sw_s, sw_c) = swirl_rad.sin_cos();
    let rad_expand = 1.0 + (1.0 - ease_conv) * 0.55;
    let world_stars: Vec<[f32; 3]> = stars
        .iter()
        .enumerate()
        .map(|(i, &(x, y, _))| {
            let rx = (x * sw_c - y * sw_s) * s * rad_expand;
            let ry = (x * sw_s + y * sw_c) * s * rad_expand;
            let rz = z + if c.proj.is_3d() { ((i as f32 * 0.7).sin() * 0.08) * ease_conv } else { 0.0 };
            [rx, ry, rz]
        })
        .collect();

    // Ultra-thin luminous constellation filaments (fade in as stars converge)
    let line_alpha = ((ease_conv - 0.25) / 0.75).clamp(0.15, 1.0) * fade;
    let none = Color::rgba(0.0, 0.0, 0.0, 0.0);
    for &(a, b) in &edges {
        c.stroke_3d(&[world_stars[a], world_stars[b]], 0.011, pri.with_alpha(0.82 * line_alpha), glow.with_alpha(0.65 * line_alpha), none);
    }
    // Twinkling magnitude stars at every anatomical node!
    for (i, p) in world_stars.iter().enumerate() {
        let major = stars[i].2;
        let col = if major { glow } else { sec };
        c.star_node(p[0], p[1], p[2], if major { 0.036 } else { 0.022 }, col.with_alpha(fade), major);
    }
}

// ---------------------------------------------------------------------------
// DIRECTION C: Primal Tek-Relic — 100% Angular Origami Shards & Holo Scan-Plane
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_tek_relic_frame<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    rot_slow: f32,
    rot_fast: f32,
    lift_z: f32,
    scan_z: f32,
    scan_t: f32,
    fade: f32,
    burst: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
    detail_high: bool,
) {
    // Hard-edged angular octagon/hexagon dark pad (NO circles anywhere in Direction C!)
    let sides = match spec.size {
        SizeClass::Tiny => 6,
        SizeClass::Colossal => 10,
        _ => 8,
    };
    let mut pad_poly = Vec::with_capacity(sides);
    for i in 0..sides {
        let a = PI / sides as f32 + (i as f32 / sides as f32) * TAU;
        pad_poly.push([a.cos() * 1.04, a.sin() * 1.04, 0.0]);
    }
    c.fill_poly_3d(&pad_poly, scorch.with_alpha(0.84 * fade), false);

    // Outer & inner angular Obelisk frames
    let draw_ngon = |c: &mut Canvas3D<'_, P>, r: f32, z: f32, rot: f32, w: f32, col: Color| {
        let mut pts = Vec::with_capacity(sides + 1);
        for i in 0..=sides {
            let a = rot + (i as f32 / sides as f32) * TAU;
            pts.push([a.cos() * r, a.sin() * r, z]);
        }
        c.stroke_3d(&pts, w, col, glow.with_alpha((0.55 + 0.25 * burst) * fade), scorch);
    };
    draw_ngon(c, 0.98, 0.0, PI / sides as f32, 0.028, pri);
    draw_ngon(c, 0.80, lift_z * 0.22, PI / sides as f32, 0.015, sec.with_alpha(0.85 * fade));

    // Signature ARK Specimen Implant vertical diamond frame!
    let dia = [[0.0, -1.06, 0.0], [0.76, 0.0, 0.0], [0.0, 1.06, 0.0], [-0.76, 0.0, 0.0], [0.0, -1.06, 0.0]];
    c.stroke_3d(&dia, 0.017, glow.with_alpha(0.70 * fade), glow, scorch);

    // 4 Corner Obelisk snap-lock brackets (snap inward as scan_t progresses!)
    if detail_high {
        let lock_pull = 1.0 + (1.0 - scan_t) * 0.24;
        for k in 0..4 {
            let a = k as f32 * PI * 0.5 + PI * 0.25;
            let (sa, ca) = a.sin_cos();
            let (tx, ty) = (-sa, ca);
            let r_tip = 1.12 * lock_pull;
            let r_arm = 0.96 * lock_pull;
            let tip = [ca * r_tip, sa * r_tip, lift_z * 0.15];
            let l = [ca * r_arm + tx * 0.11, sa * r_arm + ty * 0.11, lift_z * 0.15];
            let r = [ca * r_arm - tx * 0.11, sa * r_arm - ty * 0.11, lift_z * 0.15];
            c.stroke_3d(&[l, tip, r], 0.024, pri, glow, scorch);
        }
        // Horizontal holo-scanlines across the pad
        let none = Color::rgba(0.0, 0.0, 0.0, 0.0);
        for k in -3..=3 {
            let ly = k as f32 * 0.22;
            let half_x = (0.76f32 * 0.76 - ly * ly).max(0.02).sqrt();
            c.stroke_3d(&[[-half_x, ly, 0.01], [half_x, ly, 0.01]], 0.007, sec.with_alpha(0.24 * fade), none, none);
        }
    }

    // 3D Rising Laser Scan-Plane (Direction C's unique vertical hologram sweep motion!)
    if c.proj.is_3d() && detail_high {
        draw_ngon(c, 0.94, scan_z, PI / sides as f32 + rot_slow * 0.15, 0.024, glow);
        // 4 vertical corner laser beams connecting ground pad to rising scan-plane
        for k in 0..4 {
            let a = k as f32 * PI * 0.5 + PI * 0.25 + rot_fast * 0.05;
            c.vertical_pillar(a.cos() * 0.92, a.sin() * 0.92, 0.0, scan_z + 0.18, 0.026, glow.with_alpha(0.45 * fade));
        }
    }
}

/// 100% hard-edged angular origami / low-poly faceted triangle shards for Direction C!
#[allow(clippy::too_many_arguments)]
fn draw_tek_faceted_emblem<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    s: f32,
    z: f32,
    scan_t: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    fade: f32,
) {
    let pt = |x: f32, y: f32| -> [f32; 3] { [x * s, y * s, z] };
    // Progressive slice reveal during cast!
    let facets: Vec<([(f32, f32); 3], bool)> = match spec.emblem {
        // Rex: sharp faceted angular armored tyrannosaur diamond-crest
        EmblemKind::RexJaw => vec![
            ([(-0.74, -0.06), (-0.36, -0.74), (0.16, -0.48)], false),
            ([(-0.36, -0.74), (0.34, -0.62), (0.16, -0.48)], true),
            ([(0.16, -0.48), (0.86, -0.24), (0.44, 0.04)], false),
            ([(0.16, -0.48), (0.44, 0.04), (-0.28, 0.02)], true),
            ([(-0.56, 0.24), (0.04, 0.34), (-0.18, 0.66)], false),
            ([(0.04, 0.34), (0.76, 0.44), (0.32, 0.72)], true),
            ([(0.04, 0.34), (0.32, 0.72), (-0.18, 0.66)], false),
        ],
        // Dodo: faceted geometric origami bird (completely angular diamond body + triangle beak!)
        EmblemKind::DodoBird => vec![
            ([(-0.58, 0.20), (-0.20, -0.26), (0.28, 0.24)], false),
            ([(-0.58, 0.20), (0.28, 0.24), (-0.14, 0.64)], true),
            ([(0.06, -0.04), (0.38, -0.68), (0.56, -0.22)], false),
            ([(0.44, -0.56), (0.94, -0.28), (0.56, -0.22)], true),
            ([(-0.58, 0.20), (-0.84, -0.14), (-0.42, -0.06)], true),
            ([(-0.18, 0.64), (-0.26, 0.88), (-0.04, 0.88)], false),
            ([(0.12, 0.60), (0.04, 0.88), (0.26, 0.88)], false),
        ],
        // Argentavis: stealth-fighter faceted geometric wings + diamond raptor head!
        EmblemKind::ArgentWings => vec![
            ([(0.0, -0.86), (-0.18, -0.42), (0.18, -0.42)], true),
            ([(0.0, -0.42), (-0.54, -0.64), (-0.22, 0.16)], false),
            ([(-0.54, -0.64), (-0.98, -0.24), (-0.52, 0.16)], true),
            ([(0.0, -0.42), (0.54, -0.64), (0.22, 0.16)], false),
            ([(0.54, -0.64), (0.98, -0.24), (0.52, 0.16)], true),
            ([(-0.22, 0.16), (0.22, 0.16), (0.0, 0.82)], true),
        ],
        // Megalodon: angular razor-shark stealth triangles!
        EmblemKind::MegalodonFin => vec![
            ([(-0.24, -0.04), (0.16, -0.94), (0.34, -0.10)], true),
            ([(-0.76, 0.22), (0.34, -0.10), (0.92, 0.08)], false),
            ([(-0.76, 0.22), (0.92, 0.08), (0.12, 0.34)], true),
            ([(-0.76, 0.22), (-0.98, -0.30), (-0.54, 0.12)], false),
            ([(-0.76, 0.22), (-0.92, 0.68), (-0.50, 0.32)], true),
            ([(0.06, 0.30), (0.38, 0.30), (0.02, 0.74)], false),
        ],
        // Giganotosaurus: massive armored obsidian apex prism-jaw + dorsal crystal spikes!
        EmblemKind::GigaTitanMaw => vec![
            ([(-0.84, 0.50), (-0.52, -0.34), (-0.18, 0.14)], false),
            ([(-0.52, -0.34), (-0.14, -0.88), (0.18, -0.46)], true),
            ([(-0.14, -0.88), (0.44, -0.64), (0.18, -0.46)], false),
            ([(0.18, -0.46), (0.94, -0.20), (0.46, 0.06)], true),
            ([(-0.18, 0.14), (0.18, -0.46), (0.46, 0.06)], false),
            ([(-0.54, 0.26), (0.10, 0.42), (-0.14, 0.74)], false),
            ([(0.10, 0.42), (0.86, 0.56), (0.36, 0.82)], true),
            ([(0.10, 0.42), (0.36, 0.82), (-0.14, 0.74)], false),
        ],
        _ => {
            let h = 0.72;
            vec![
                ([(0.0, -h), (-0.58, -0.10), (0.0, 0.14)], false),
                ([(0.0, -h), (0.58, -0.10), (0.0, 0.14)], true),
                ([(-0.58, -0.10), (0.0, 0.14), (-0.34, 0.68)], true),
                ([(0.58, -0.10), (0.0, 0.14), (0.34, 0.68)], false),
                ([(-0.34, 0.68), (0.34, 0.68), (0.0, 0.14)], false),
            ]
        }
    };

    let visible = ((facets.len() as f32 * (0.35 + 0.65 * scan_t)).ceil() as usize).clamp(1, facets.len());
    for (tri, alt) in facets.iter().take(visible) {
        let fill = if *alt { sec.with_alpha(0.32 * fade) } else { pri.with_alpha(0.36 * fade) };
        let edge = if *alt { glow.with_alpha(0.92 * fade) } else { pri.with_alpha(0.95 * fade) };
        c.fill_tri_3d(pt(tri[0].0, tri[0].1), pt(tri[1].0, tri[1].1), pt(tri[2].0, tri[2].1), fill, edge, false);
    }
}

// ---------------------------------------------------------------------------
// Shared Variant Overlays & Procedural Emblem Fallback
// ---------------------------------------------------------------------------

pub(super) fn draw_variant_overlay<P: GlyphProjector>(c: &mut Canvas3D<'_, P>, variant: VariantKind, rot: f32, lz: f32, sec: Color, glow: Color, scorch: Color) {
    match variant {
        VariantKind::Tek => {
            for i in 0..6 {
                let a = rot * 0.4 + (i as f32 / 6.0) * TAU;
                let (sa, ca) = a.sin_cos();
                c.stroke_3d(&[[ca * 0.68, sa * 0.68, lz], [ca * 0.88, sa * 0.88, lz]], 0.016, sec, glow, scorch);
                c.star_node(ca * 0.88, sa * 0.88, lz, 0.028, glow, false);
            }
        }
        VariantKind::Aberrant => {
            for k in 0..3 {
                let base_a = rot + k as f32 * TAU / 3.0;
                let mut pts = Vec::with_capacity(9);
                for j in 0..9 {
                    let t = j as f32 / 8.0;
                    let a = base_a + t * 0.9;
                    let r = 0.66 + (t * PI * 2.0).sin() * 0.07;
                    pts.push([a.cos() * r, a.sin() * r, lz]);
                }
                c.stroke_3d(&pts, 0.016, sec, glow, scorch);
            }
        }
        VariantKind::XVariant => {
            for k in 0..4 {
                let a = PI * 0.25 + k as f32 * PI * 0.5;
                c.stroke_3d(&[[a.cos() * 0.65, a.sin() * 0.65, lz], [a.cos() * 1.08, a.sin() * 1.08, lz]], 0.020, sec, glow, scorch);
            }
        }
        VariantKind::RVariant => {
            for sign in [-1.0f32, 1.0] {
                c.stroke_3d(&[[-0.22, sign * 0.82, lz], [0.0, sign * 0.98, lz], [0.22, sign * 0.82, lz]], 0.020, sec, glow, scorch);
            }
        }
        VariantKind::Alpha | VariantKind::Corrupted | VariantKind::Skeletal => {
            for k in 0..6 {
                let a = rot + k as f32 * TAU / 6.0;
                c.star_node(a.cos() * 1.04, a.sin() * 1.04, lz, 0.030, glow, true);
            }
        }
        VariantKind::Standard => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_procedural_emblem<P: GlyphProjector>(
    c: &mut Canvas3D<'_, P>,
    spec: &DinoGlyphSpec,
    s: f32,
    z: f32,
    pri: Color,
    sec: Color,
    glow: Color,
    scorch: Color,
    stroke_w: f32,
) {
    let seed = spec.rune_seed;
    // Rotate & skew each procedural creature's posture so no two procedural dinos share a silhouette!
    let tilt = ((((seed >> 20) & 0xF) as f32 / 15.0) - 0.5) * 0.75;
    let (st, ct) = tilt.sin_cos();
    let pt = |x: f32, y: f32| -> [f32; 3] { [(x * ct - y * st) * s, (x * st + y * ct) * s, z] };
    let top_h = 0.50 + ((seed & 0xF) as f32 / 15.0) * 0.42;
    let mid_w = 0.36 + (((seed >> 4) & 0xF) as f32 / 15.0) * 0.54;
    let bot_w = 0.18 + (((seed >> 8) & 0xF) as f32 / 15.0) * 0.52;
    let wing_y = match spec.locomotion {
        Locomotion::Flyer => -0.48,
        Locomotion::Swimmer | Locomotion::Amphibious => 0.16,
        _ => -0.18 + (((seed >> 24) & 0x7) as f32 / 7.0) * 0.36,
    };
    let asym = (((seed >> 28) & 0x7) as f32 / 7.0) * 0.28;

    for (k, sign) in [-1.0f32, 1.0].into_iter().enumerate() {
        let m_w = mid_w * (if k == 0 { 1.0 - asym * 0.5 } else { 1.0 + asym * 0.5 });
        let limb = [pt(0.0, -top_h), pt(sign * m_w * 0.65, wing_y - 0.18), pt(sign * m_w, wing_y + 0.14), pt(sign * bot_w, 0.52), pt(0.0, 0.74)];
        c.stroke_3d(&limb, stroke_w * 1.1, pri, glow.with_alpha(0.7 * pri.a), scorch);
        let horn_x = sign * (0.24 + (((seed >> 12) & 0x7) as f32 * 0.09));
        let horn_y = -0.22 - (((seed >> 16) & 0x7) as f32 * 0.08);
        c.stroke_3d(&[pt(sign * 0.12, -0.05), pt(horn_x, horn_y)], stroke_w * 0.85, sec, glow.with_alpha(0.55 * sec.a), scorch);
    }
    // Species-specific cross-bar / crest stroke
    let bar_y = -0.35 + (((seed >> 32) & 0xF) as f32 / 15.0) * 0.70;
    c.stroke_3d(&[pt(-mid_w * 0.75, bar_y), pt(mid_w * 0.75, bar_y + asym * 0.5)], stroke_w * 0.85, sec, glow, scorch);
    c.stroke_3d(&[pt(0.0, -top_h * 0.85), pt(0.0, 0.66)], stroke_w * 0.8, glow, glow, scorch);
    c.star_node(pt(0.0, -0.08)[0], pt(0.0, -0.08)[1], z, 0.032, glow, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;
    use crate::spell_book::glyph_spec_for;

    fn tri_count(list: &DrawList) -> usize {
        list.cmds.iter().map(|c| if let DrawCmd::Triangle { tris, .. } = c { tris.len() } else { 0 }).sum()
    }

    #[test]
    fn three_directions_have_distinct_shape_language_and_motion() {
        let rex = glyph_spec_for("Rex_Character_BP_C", Some("Tyrannosaurus Rex"));
        let counts: Vec<usize> = GlyphDirection::ALL
            .iter()
            .map(|&d| {
                let mut list = DrawList::new(400.0, 400.0);
                draw_glyph_ground_preview(&mut list, &rex, d, 200.0, 220.0, 110.0, CastAnimation::default());
                tri_count(&list)
            })
            .collect();
        // Every direction emits rich geometry and all three have distinct geometric signatures (not color swaps!).
        assert!(counts.iter().all(|&n| n > 40), "{counts:?}");
        assert_ne!(counts[0], counts[1], "Runic vs Astral must differ in geometry");
        assert_ne!(counts[1], counts[2], "Astral vs Tek must differ in geometry");
        assert_ne!(counts[0], counts[2], "Runic vs Tek must differ in geometry");

        // Motion changes geometry across cast progress for every direction.
        for &d in &GlyphDirection::ALL {
            let mut early = DrawList::new(400.0, 400.0);
            let mut peak = DrawList::new(400.0, 400.0);
            draw_glyph_ground_preview(&mut early, &rex, d, 200.0, 220.0, 110.0, CastAnimation { progress: 0.18, time_s: 0.4, ..CastAnimation::default() });
            draw_glyph_ground_preview(&mut peak, &rex, d, 200.0, 220.0, 110.0, CastAnimation { progress: 0.62, time_s: 1.5, ..CastAnimation::default() });
            assert_ne!(early.cmds, peak.cmds, "{d:?} must animate between rise and peak");
        }

        // HQ feedback: ground eruption must emit rich terrain-break geometry (fissures, heaved rocks, dirt clods) beyond a flat 2D ring!
        let mut flat = DrawList::new(400.0, 400.0);
        let mut ground = DrawList::new(400.0, 400.0);
        draw_glyph_2d(&mut flat, &rex, GlyphDirection::RunicGrimoire, 200.0, 200.0, 110.0, 1.4, true);
        draw_glyph_ground_preview(&mut ground, &rex, GlyphDirection::RunicGrimoire, 200.0, 220.0, 110.0, CastAnimation::default());
        assert!(
            tri_count(&ground) > tri_count(&flat) + 120,
            "3D ground cast ({} tris) must add fissures, upturned rocks & kicked-up dirt over 2D flat ring ({} tris)",
            tri_count(&ground),
            tri_count(&flat)
        );
    }
}
