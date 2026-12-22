//! 3D world-space rising Spell Book glyphs, terrain slope tangent projection, dynamic point
//! light envelope, and spatial 3D audio playback on the client (`ark-render`).
//!
//! Uses the exact same `ark_ui::spell_book::glyph_draw::draw_glyph_projected` geometry that renders
//! offline previews, projected onto real sloped terrain / snow / dark caves / water / air via UE4's
//! `ViewProjectionMatrix`.

use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::glyph_draw::{GlyphProjector, draw_glyph_projected};
use ::ark_ui::spell_book::{CastAnimation, CastSurface, DinoGlyphSpec, GlyphDirection, glyph_spec_for};
use ark_contracts::spell_book::{SoundSettings, VisualDirection, WireCastFx};
use crate::ue::{sym, wide};
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, Validity};

/// Maximum simultaneous rising world glyphs so even mass tribe summons stay silky smooth.
pub const MAX_ACTIVE_CASTS: usize = 16;
const NEAR_CLIP_W: f32 = 20.0;

const SYM_PLAY_SOUND_AT_LOC: &str =
    "?PlaySoundAtLocation@UGameplayStatics@@SAXPEAVUObject@@PEAVUSoundBase@@VFVector@@MMMPEAVUSoundAttenuation@@_N@Z";
const SYM_STATIC_FIND_OBJECT: &str =
    "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_SOUND_BASE_CLASS: &str = "?StaticClass@USoundBase@@SAPEAVUClass@@XZ";
const ANY_PACKAGE: usize = usize::MAX;

/// Builds an orthonormal tangent frame `(right, forward, up)` aligned to `surface_normal` and
/// rotated by `yaw_deg` around `up`, so the glyph hugs hills, ramps, stairs, water, or sky cleanly.
pub fn surface_basis(surface_normal: [f32; 3], yaw_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let nlen = (surface_normal[0].powi(2) + surface_normal[1].powi(2) + surface_normal[2].powi(2)).sqrt();
    let up = if nlen.is_finite() && nlen > 1e-4 {
        [surface_normal[0] / nlen, surface_normal[1] / nlen, surface_normal[2] / nlen]
    } else {
        [0.0, 0.0, 1.0]
    };
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    let desired_fwd = [cy, sy, 0.0];
    // Project desired_fwd onto the tangent plane orthogonal to `up`.
    let dot = desired_fwd[0] * up[0] + desired_fwd[1] * up[1] + desired_fwd[2] * up[2];
    let mut fx = desired_fwd[0] - up[0] * dot;
    let mut fy = desired_fwd[1] - up[1] * dot;
    let mut fz = desired_fwd[2] - up[2] * dot;
    let mut flen = (fx * fx + fy * fy + fz * fz).sqrt();
    if !flen.is_finite() || flen < 1e-4 {
        fx = 1.0 - up[0] * up[0];
        fy = -up[1] * up[0];
        fz = -up[2] * up[0];
        flen = (fx * fx + fy * fy + fz * fz).sqrt().max(1e-4);
    }
    let fwd = [fx / flen, fy / flen, fz / flen];
    // Right = cross(up, fwd) in UE4 left-handed Z-up (+X fwd, +Y right, +Z up).
    let right = [
        up[1] * fwd[2] - up[2] * fwd[1],
        up[2] * fwd[0] - up[0] * fwd[2],
        up[0] * fwd[1] - up[1] * fwd[0],
    ];
    (right, fwd, up)
}

/// Projects local glyph space `(lx, ly, lz)` onto real UE4 3D world space via `ViewProjectionMatrix`.
pub struct WorldGlyphProjector {
    pub origin: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub radius_uu: f32,
    pub rise_height_uu: f32,
    pub vp: [[f32; 4]; 4],
    pub clip_x: f32,
    pub clip_y: f32,
}

impl WorldGlyphProjector {
    pub fn new(
        origin: [f32; 3],
        normal: [f32; 3],
        yaw_deg: f32,
        radius_uu: f32,
        vp: [[f32; 4]; 4],
        clip_x: f32,
        clip_y: f32,
    ) -> Self {
        let (right, forward, up) = surface_basis(normal, yaw_deg);
        Self {
            origin,
            right,
            forward,
            up,
            radius_uu: radius_uu.max(40.0),
            rise_height_uu: (radius_uu * 1.15).max(80.0),
            vp,
            clip_x,
            clip_y,
        }
    }

    /// Approximate screen-space pixel radius of the glyph at its center (drives stroke thickness).
    pub fn screen_radius_px(&self) -> f32 {
        let (Some((c, _)), Some((e, _))) = (self.project(0.0, 0.0, 0.0), self.project(1.0, 0.0, 0.0)) else {
            return 64.0;
        };
        ((e[0] - c[0]).powi(2) + (e[1] - c[1]).powi(2)).sqrt().clamp(14.0, 420.0)
    }
}

impl GlyphProjector for WorldGlyphProjector {
    fn project(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)> {
        let wx = self.origin[0] + self.right[0] * (lx * self.radius_uu) + self.forward[0] * (ly * self.radius_uu) + self.up[0] * (lz * self.rise_height_uu);
        let wy = self.origin[1] + self.right[1] * (lx * self.radius_uu) + self.forward[1] * (ly * self.radius_uu) + self.up[1] * (lz * self.rise_height_uu);
        let wz = self.origin[2] + self.right[2] * (lx * self.radius_uu) + self.forward[2] * (ly * self.radius_uu) + self.up[2] * (lz * self.rise_height_uu);
        let vp = &self.vp;
        let cx = wx * vp[0][0] + wy * vp[1][0] + wz * vp[2][0] + vp[3][0];
        let cy = wx * vp[0][1] + wy * vp[1][1] + wz * vp[2][1] + vp[3][1];
        let cw = wx * vp[0][3] + wy * vp[1][3] + wz * vp[2][3] + vp[3][3];
        if !cw.is_finite() || cw <= NEAR_CLIP_W {
            return None;
        }
        let inv = 1.0 / cw;
        let sx = (cx * inv * 0.5 + 0.5) * self.clip_x;
        let sy = (0.5 - cy * inv * 0.5) * self.clip_y;
        if !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        // Perspective depth factor normalized near 1.0 at mid-range.
        let depth_scale = (600.0 / cw).clamp(0.35, 1.8);
        Some(([sx, sy], depth_scale))
    }

    fn is_3d(&self) -> bool {
        true
    }
}

/// One live rising glyph animation in the 3D world.
#[derive(Clone, Debug)]
pub struct ActiveCastFx {
    pub cast_id: u64,
    pub spec: DinoGlyphSpec,
    pub direction: GlyphDirection,
    pub origin: [f32; 3],
    pub normal: [f32; 3],
    pub yaw_deg: f32,
    pub radius_uu: f32,
    pub started_ms: u64,
    pub duration_ms: u32,
    pub surface: CastSurface,
}

impl ActiveCastFx {
    pub fn from_wire(fx: &WireCastFx, now_ms: u64) -> Self {
        let direction = match fx.direction {
            VisualDirection::RunicGrimoire => GlyphDirection::RunicGrimoire,
            VisualDirection::AstralStarMap => GlyphDirection::AstralStarMap,
            VisualDirection::PrimalTekRelic => GlyphDirection::PrimalTekRelic,
        };
        Self {
            cast_id: fx.cast_id,
            spec: glyph_spec_for(&fx.species_class, None),
            direction,
            origin: fx.pos,
            normal: fx.normal,
            yaw_deg: fx.yaw_deg,
            radius_uu: fx.radius_uu.clamp(90.0, 1_400.0),
            started_ms: now_ms,
            duration_ms: fx.duration_ms.clamp(600, 12_000),
            surface: CastSurface::Ground,
        }
    }

    pub fn progress(&self, now_ms: u64) -> f32 {
        now_ms.saturating_sub(self.started_ms) as f32 / self.duration_ms.max(1) as f32
    }

    /// Computes dynamic `UPointLightComponent` intensity envelope (0..peak) so the glyph lights
    /// dark caves, snow, water, and nearby players cleanly as it rises and fades.
    pub fn light_intensity(&self, now_ms: u64, peak: f32) -> f32 {
        let p = self.progress(now_ms).clamp(0.0, 1.0);
        let env = if p < 0.25 {
            p / 0.25
        } else if p > 0.78 {
            (1.0 - p) / 0.22
        } else {
            1.0
        };
        (peak * env.clamp(0.0, 1.0)).max(0.0)
    }
}

/// Draws all active 3D world rising glyphs into `list`, pruning expired ones.
pub fn draw_active_casts(
    list: &mut DrawList,
    casts: &mut Vec<ActiveCastFx>,
    vp: [[f32; 4]; 4],
    now_ms: u64,
    override_dir: Option<GlyphDirection>,
    scale_mult: f32,
) {
    casts.retain(|c| now_ms.saturating_sub(c.started_ms) < u64::from(c.duration_ms));
    let detail_high = casts.len() <= 8;
    let mult = scale_mult.clamp(0.4, 3.0);
    for cast in casts.iter() {
        let p = cast.progress(now_ms);
        let proj = WorldGlyphProjector::new(
            cast.origin,
            cast.normal,
            cast.yaw_deg,
            cast.radius_uu * mult,
            vp,
            list.clip_x,
            list.clip_y,
        );
        let px_r = proj.screen_radius_px();
        let anim = CastAnimation {
            progress: p,
            time_s: now_ms as f32 * 0.001,
            slope_pitch_deg: 0.0,
            slope_roll_deg: 0.0,
            surface: cast.surface,
        };
        draw_glyph_projected(list, &cast.spec, override_dir.unwrap_or(cast.direction), &proj, px_r, anim, detail_high);
    }
}

/// Plays a spatial 3D sound cue at `pos` via `UGameplayStatics::PlaySoundAtLocation` when enabled.
pub fn play_spatial_sound(world_ctx: *mut c_void, pos: [f32; 3], cue_path: &str, cfg: &SoundSettings) {
    if !cfg.enabled
        || cfg.volume <= 0.01
        || cue_path.trim().is_empty()
        || !DefaultUserAddr::is_valid(world_ctx as usize)
    {
        return;
    }
    type PlayAtLocFn = unsafe extern "system" fn(*mut c_void, *mut c_void, [f32; 3], f32, f32, f32, *mut c_void, bool);
    type FindObjFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, bool) -> *mut c_void;
    type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;

    let (Some(play_fn), Some(find_fn), Some(cls_fn)) = (
        sym(SYM_PLAY_SOUND_AT_LOC).and_then(GameFn::<PlayAtLocFn>::from_addr),
        sym(SYM_STATIC_FIND_OBJECT).and_then(GameFn::<FindObjFn>::from_addr),
        sym(SYM_SOUND_BASE_CLASS).and_then(GameFn::<StaticClassFn>::from_addr),
    ) else {
        return;
    };

    let sound_cls = unsafe { (cls_fn.as_fn())() };
    if !DefaultUserAddr::is_valid(sound_cls as usize) {
        return;
    }
    let wpath = wide(cue_path);
    let cue = unsafe { (find_fn.as_fn())(sound_cls, std::ptr::without_provenance_mut(ANY_PACKAGE), wpath.as_ptr(), false) };
    if !DefaultUserAddr::is_valid(cue as usize) {
        return;
    }
    unsafe { (play_fn.as_fn())(world_ctx, cue, pos, cfg.volume.clamp(0.0, 2.0), 1.0, 0.0, std::ptr::null_mut(), false) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Simple pinhole UE4-style ViewProjectionMatrix (+X forward, +Y right, +Z up) looking from
    /// `cam` straight along `+X`.
    fn test_vp(cam: [f32; 3]) -> [[f32; 4]; 4] {
        let f = 1.2f32;
        [
            [0.0, 0.0, 0.0, 1.0],
            [f, 0.0, 0.0, 0.0],
            [0.0, f * (16.0 / 9.0), 0.0, 0.0],
            [-f * cam[1], -f * (16.0 / 9.0) * cam[2], 0.0, -cam[0]],
        ]
    }

    #[test]
    fn slope_basis_is_orthonormal_on_steep_hills_and_projects_cleanly() {
        let normal = [0.42, -0.30, 0.856];
        let (r, f, u) = surface_basis(normal, 35.0);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        assert!(dot(r, f).abs() < 1e-4 && dot(r, u).abs() < 1e-4 && dot(f, u).abs() < 1e-4);
        assert!((dot(r, r) - 1.0).abs() < 1e-4 && (dot(f, f) - 1.0).abs() < 1e-4 && (dot(u, u) - 1.0).abs() < 1e-4);

        let proj = WorldGlyphProjector::new([1200.0, 0.0, 0.0], normal, 35.0, 400.0, test_vp([0.0, 0.0, 300.0]), 1920.0, 1080.0);
        let (center, _) = proj.project(0.0, 0.0, 0.0).unwrap();
        let (risen, _) = proj.project(0.0, 0.0, 1.0).unwrap();
        assert!(risen[1] < center[1], "rising glyph must move upward on screen");
    }

    #[test]
    fn eight_simultaneous_casts_render_well_within_frame_budget() {
        let species = [
            "Rex_Character_BP_C",
            "Dodo_Character_BP_C",
            "Argent_Character_BP_C",
            "Megalodon_Character_BP_C",
            "Gigant_Character_BP_C",
            "BionicRex_Character_BP_C",
            "RockDrake_Character_BP_C",
            "Ankylo_Character_BP_AB_C",
        ];
        let mut casts: Vec<ActiveCastFx> = species
            .iter()
            .enumerate()
            .map(|(i, s)| {
                ActiveCastFx::from_wire(
                    &WireCastFx {
                        cast_id: i as u64 + 1,
                        species_class: (*s).into(),
                        pos: [1400.0 + (i % 4) as f32 * 450.0, -600.0 + (i as f32) * 180.0, 0.0],
                        normal: [0.0, 0.0, 1.0],
                        yaw_deg: i as f32 * 45.0,
                        radius_uu: 380.0,
                        duration_ms: 2500,
                        direction: VisualDirection::RunicGrimoire,
                    },
                    0,
                )
            })
            .collect();

        let vp = test_vp([0.0, 0.0, 420.0]);
        let t0 = Instant::now();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_active_casts(&mut list, &mut casts, vp, 1200, None, 1.0);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(!list.cmds.is_empty());
        assert!(elapsed_ms < 25.0, "8 simultaneous rising glyphs took {elapsed_ms:.2} ms (must stay smooth!)");
    }
}
