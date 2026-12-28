//! Ground rune rendering (`ark_ui::spell_book::rune`), Ask 114 `fx_timeline` emitter & sound
//! dispatch, terrain slope tangent projection, and live aim rune rendering on the client (`ark-render`).
//!
//! Uses the exact same `draw_rune_built` geometry and `dino_motion::fx_timeline` cues that render
//! offline previews and Ask 121's mod studio — flat on the ground under the dino, never the old
//! floating circle.

use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::glyph_draw::GlyphProjector;
use ::ark_ui::spell_book::rune::{Rune, RuneBuild, draw_rune, draw_rune_built};
use ::ark_ui::spell_book::{DinoGlyphSpec, glyph_spec_for};
use ark_contracts::dino_motion::{CastAction, CastShowEvent};
use ark_contracts::spell_book::{SoundSettings, WireAimRune, WireCastFx, stage_for_level, variant_code_for_class};
use crate::ue::{sym, wide};
use core::ffi::c_void;
use dino_motion::fx_timeline::{ArkEmitterCue, ArkSoundCue, sample_species_fx};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, Validity};
use std::collections::HashSet;

/// Maximum simultaneous ground runes / shows so mass tribe summons stay silky smooth.
pub const MAX_ACTIVE_CASTS: usize = 16;
const NEAR_CLIP_W: f32 = 20.0;

// On Win64 MSVC ABI, 12-byte FVector / FRotator are passed by pointer (`*const [f32; 3]`).
const SYM_PLAY_SOUND_AT_LOC: &str =
    "?PlaySoundAtLocation@UGameplayStatics@@SAXPEAVUObject@@PEAVUSoundBase@@VFVector@@MMMPEAVUSoundAttenuation@@_N@Z";
const SYM_SPAWN_EMITTER_AT_LOC: &str =
    "?SpawnEmitterAtLocation@UGameplayStatics@@SAPEAVUParticleSystemComponent@@PEAVUObject@@PEAVUParticleSystem@@VFVector@@VFRotator@@_N4M4M@Z";
const SYM_SET_WORLD_SCALE_3D: &str =
    "?SetWorldScale3D@USceneComponent@@QEAAXVFVector@@@Z";
const SYM_STATIC_FIND_OBJECT: &str =
    "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_STATIC_LOAD_OBJECT: &str =
    "?StaticLoadObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W2IPEAVUPackageMap@@_N@Z";
const SYM_SOUND_BASE_CLASS: &str = "?StaticClass@USoundBase@@SAPEAVUClass@@XZ";
const ANY_PACKAGE: usize = usize::MAX;

/// Builds an orthonormal tangent frame `(right, forward, up)` aligned to `surface_normal` and
/// rotated by `yaw_deg` around `up`, so the rune hugs hills, ramps, stairs, or flat earth cleanly.
pub fn surface_basis(surface_normal: [f32; 3], yaw_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let nlen = (surface_normal[0].powi(2) + surface_normal[1].powi(2) + surface_normal[2].powi(2)).sqrt();
    let up = if nlen.is_finite() && nlen > 1e-4 {
        [surface_normal[0] / nlen, surface_normal[1] / nlen, surface_normal[2] / nlen]
    } else {
        [0.0, 0.0, 1.0]
    };
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    let desired_fwd = [cy, sy, 0.0];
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
    let right = [
        up[1] * fwd[2] - up[2] * fwd[1],
        up[2] * fwd[0] - up[0] * fwd[2],
        up[0] * fwd[1] - up[1] * fwd[0],
    ];
    (right, fwd, up)
}

/// Maps `fx_timeline` local offset (`+X` forward toward dino, `+Y` right, `+Z` up) to world space.
pub fn local_to_world(origin: [f32; 3], normal: [f32; 3], yaw_deg: f32, local: [f32; 3]) -> [f32; 3] {
    let (right, fwd, up) = surface_basis(normal, yaw_deg);
    [
        origin[0] + fwd[0] * local[0] + right[0] * local[1] + up[0] * local[2],
        origin[1] + fwd[1] * local[0] + right[1] * local[1] + up[1] * local[2],
        origin[2] + fwd[2] * local[0] + right[2] * local[1] + up[2] * local[2],
    ]
}

/// Projects local rune space `(lx, ly, lz)` onto real UE4 3D world space via `ViewProjectionMatrix`.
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
            rise_height_uu: (radius_uu * 0.95).max(80.0),
            vp,
            clip_x,
            clip_y,
        }
    }

    pub fn screen_radius_px(&self) -> f32 {
        let (Some((c, _)), Some((e, _))) = (self.project(0.0, 0.0, 0.0), self.project(1.0, 0.0, 0.0)) else {
            return 64.0;
        };
        ((e[0] - c[0]).powi(2) + (e[1] - c[1]).powi(2)).sqrt().clamp(14.0, 420.0)
    }
}

impl GlyphProjector for WorldGlyphProjector {
    fn project(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)> {
        // `rune.rs` / `FlatProjector` use screen-style local Y (`-ly` = top/far, `+ly` = bottom/near),
        // so map `+ly` to `-forward` (toward viewer) while `+lx` stays `+right` (viewer's right).
        let wx = self.origin[0] + self.right[0] * (lx * self.radius_uu) - self.forward[0] * (ly * self.radius_uu) + self.up[0] * (lz * self.rise_height_uu);
        let wy = self.origin[1] + self.right[1] * (lx * self.radius_uu) - self.forward[1] * (ly * self.radius_uu) + self.up[1] * (lz * self.rise_height_uu);
        let wz = self.origin[2] + self.right[2] * (lx * self.radius_uu) - self.forward[2] * (ly * self.radius_uu) + self.up[2] * (lz * self.rise_height_uu);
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
        let depth_scale = (600.0 / cw).clamp(0.35, 1.8);
        Some(([sx, sy], depth_scale))
    }

    fn is_3d(&self) -> bool {
        true
    }
}

/// One live ground rune + Ask 114 `fx_timeline` cue tracker in the 3D world.
#[derive(Clone, Debug)]
pub struct ActiveCastFx {
    pub show: CastShowEvent,
    pub spec: DinoGlyphSpec,
    pub started_ms: u64,
    pub discover_progress: Option<f32>,
    pub paused: bool,
    spawned_emitters: HashSet<u32>,
    played_sounds: HashSet<u32>,
}

/// World-space emitter / sound cue newly triggered this frame.
pub enum TriggeredCue {
    Emitter { pos: [f32; 3], rot: [f32; 3], path: &'static str, scale: f32 },
    Sound { pos: [f32; 3], path: &'static str, volume: f32, pitch: f32 },
}

impl ActiveCastFx {
    pub fn from_show(show: &CastShowEvent, now_ms: u64) -> Self {
        let mut ev = show.clone();
        if ev.radius_uu <= 20.0 {
            ev.radius_uu = 340.0;
        }
        ev.radius_uu = ev.radius_uu.clamp(80.0, 1_400.0);
        if ev.action != CastAction::DiscoverStart {
            ev.duration_ms = ev.duration_ms.clamp(600, 12_000);
        }
        Self {
            spec: glyph_spec_for(&ev.dino_class, None),
            show: ev,
            started_ms: now_ms,
            discover_progress: None,
            paused: false,
            spawned_emitters: HashSet::new(),
            played_sounds: HashSet::new(),
        }
    }

    pub fn from_wire(fx: &WireCastFx, now_ms: u64) -> Self {
        let ev = CastShowEvent {
            show_id: fx.cast_id,
            seed: fx.cast_id,
            action: CastAction::Deploy,
            caster_id: 0,
            caster_pos: fx.pos,
            caster_yaw_deg: fx.yaw_deg,
            is_local_player: false,
            dino_class: fx.species_class.clone(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: variant_code_for_class(&fx.species_class),
            level: 150,
            rune_stage: stage_for_level(150),
            is_shiny: false,
            book_tier: 1,
            target_pos: fx.pos,
            target_normal: fx.normal,
            radius_uu: fx.radius_uu,
            duration_ms: fx.duration_ms,
            appear_ms: 0,
        };
        Self::from_show(&ev, now_ms)
    }

    pub fn progress(&self, now_ms: u64) -> f32 {
        if let Some(p) = self.discover_progress {
            return p.clamp(0.0, 1.0);
        }
        let dur = self.show.duration_ms.max(1) as f32;
        (now_ms.saturating_sub(self.started_ms) as f32 / dur).clamp(0.0, 1.0)
    }

    fn expired(&self, now_ms: u64) -> bool {
        match self.show.action {
            CastAction::DiscoverStart => now_ms.saturating_sub(self.started_ms) > 90_000,
            CastAction::Cancel => true,
            _ => now_ms.saturating_sub(self.started_ms) >= u64::from(self.show.duration_ms.max(600)),
        }
    }
}

fn to_rune_build(rb: &dino_motion::RuneBuildState, action: CastAction, p: f32) -> RuneBuild {
    let env = match action {
        CastAction::DiscoverStart => 1.0,
        _ => {
            let fade_in = (p / 0.14).clamp(0.0, 1.0);
            let fade_out = ((1.0 - p) / 0.22).clamp(0.0, 1.0);
            fade_in.min(fade_out)
        }
    };
    RuneBuild {
        fade: (rb.fade * env).clamp(0.0, 1.0),
        scorch_alpha: rb.scorch_alpha,
        outer_ring_draw: rb.outer_ring_draw,
        glyph_ring_draw: rb.glyph_ring_draw,
        star_sigils_draw: rb.star_sigils_draw,
        crown_blades_draw: rb.crown_blades_draw,
        pillar_alpha: rb.pillar_alpha,
        cracks_draw: rb.cracks_draw,
        shiny_shards_alpha: rb.shiny_shards_alpha,
        emblem_reveal: rb.emblem_reveal,
        spin_rad: rb.spin_rad,
        // Match `ark-studio`: lift 0..1 pulse from `fx_timeline` into `rune.rs`'s 0.7..1.45 range.
        pulse: 0.85 + 0.65 * rb.pulse,
    }
}

fn collect_cues(cast: &mut ActiveCastFx, emitters: &[ArkEmitterCue], sounds: &[ArkSoundCue], out: &mut Vec<TriggeredCue>) {
    let ev = &cast.show;
    for em in emitters {
        if em.spawn_once_id != 0 && cast.spawned_emitters.insert(em.spawn_once_id) {
            let pos = local_to_world(ev.target_pos, ev.target_normal, ev.caster_yaw_deg, em.local_offset_uu);
            out.push(TriggeredCue::Emitter {
                pos,
                rot: [0.0, ev.caster_yaw_deg + em.rotation_yaw_deg, 0.0],
                path: em.asset_path,
                scale: em.scale.clamp(0.15, 5.0),
            });
        }
    }
    for sfx in sounds {
        if sfx.trigger_id != 0 && cast.played_sounds.insert(sfx.trigger_id) {
            let pos = local_to_world(ev.target_pos, ev.target_normal, ev.caster_yaw_deg, sfx.local_offset_uu);
            out.push(TriggeredCue::Sound {
                pos,
                path: sfx.asset_path,
                volume: sfx.volume.clamp(0.05, 1.5),
                pitch: sfx.pitch.clamp(0.5, 2.0),
            });
        }
    }
}

/// Draws all active ground runes (`draw_rune_built`), prunes finished ones, and returns newly
/// crossed Ask 114 `fx_timeline` emitter & sound cues to fire on the game thread.
pub fn draw_active_casts(
    list: &mut DrawList,
    casts: &mut Vec<ActiveCastFx>,
    vp: [[f32; 4]; 4],
    now_ms: u64,
    scale_mult: f32,
) -> Vec<TriggeredCue> {
    casts.retain(|c| !c.expired(now_ms));
    let mult = scale_mult.clamp(0.4, 3.0);
    let time_s = now_ms as f32 * 0.001;
    let mut cues = Vec::new();
    for cast in casts.iter_mut() {
        let p = cast.progress(now_ms);
        let proj = WorldGlyphProjector::new(
            cast.show.target_pos,
            cast.show.target_normal,
            cast.show.caster_yaw_deg,
            cast.show.radius_uu * mult,
            vp,
            list.clip_x,
            list.clip_y,
        );
        let px_r = proj.screen_radius_px();
        let fx = sample_species_fx(&cast.show, p);
        collect_cues(cast, &fx.emitters, &fx.sounds, &mut cues);
        let build = to_rune_build(&fx.rune_build, cast.show.action, p);
        let rune = match cast.show.action {
            CastAction::DiscoverStart => Rune::Unknown { progress: p },
            _ => Rune::Dino {
                spec: &cast.spec,
                stage: cast.show.clamped_stage(),
                shiny: cast.show.is_shiny,
            },
        };
        if cast.show.action == CastAction::DiscoverStart {
            draw_rune(list, rune, &proj, px_r, time_s, if cast.paused { 0.52 } else { 0.96 });
        } else {
            draw_rune_built(list, rune, &proj, px_r, time_s, build);
        }
    }
    cues
}

/// Draws a holder's live aim rune flat on the ground (local player or relayed nearby holder).
pub fn draw_aim_rune(list: &mut DrawList, aim: &WireAimRune, vp: [[f32; 4]; 4], time_s: f32, alpha: f32) {
    let radius = aim.radius_uu.clamp(70.0, 900.0);
    let proj = WorldGlyphProjector::new(aim.pos, aim.normal, aim.yaw_deg, radius, vp, list.clip_x, list.clip_y);
    let px_r = proj.screen_radius_px();
    if aim.unknown {
        draw_rune(list, Rune::Unknown { progress: aim.progress }, &proj, px_r, time_s, alpha);
    } else {
        let spec = glyph_spec_for(&aim.species_class, None);
        draw_rune(list, Rune::Dino { spec: &spec, stage: aim.stage.clamp(1, 5), shiny: aim.shiny }, &proj, px_r, time_s, alpha);
    }
}

pub(super) fn find_or_load_object(cls: *mut c_void, path: &str) -> *mut c_void {
    type FindObjFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, bool) -> *mut c_void;
    type LoadObjFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const u16,
        *const u16,
        u32,
        *mut c_void,
        bool,
    ) -> *mut c_void;
    let wp = wide(path);
    if let Some(find_fn) = sym(SYM_STATIC_FIND_OBJECT).and_then(GameFn::<FindObjFn>::from_addr) {
        let obj = unsafe { (find_fn.as_fn())(cls, core::ptr::without_provenance_mut(ANY_PACKAGE), wp.as_ptr(), false) };
        if DefaultUserAddr::is_valid(obj as usize) {
            return obj;
        }
    }
    if let Some(load_fn) = sym(SYM_STATIC_LOAD_OBJECT).and_then(GameFn::<LoadObjFn>::from_addr) {
        let obj = unsafe { (load_fn.as_fn())(cls, core::ptr::null_mut(), wp.as_ptr(), core::ptr::null(), 0, core::ptr::null_mut(), true) };
        if DefaultUserAddr::is_valid(obj as usize) {
            return obj;
        }
    }
    core::ptr::null_mut()
}

/// Spawns a real cooked ARK `UParticleSystem` at `pos` (Win64 MSVC ABI: `FVector`/`FRotator` by pointer!).
pub fn spawn_emitter_at_location(world_ctx: *mut c_void, path: &str, pos: [f32; 3], rot: [f32; 3], scale: f32) {
    if path.trim().is_empty() || !DefaultUserAddr::is_valid(world_ctx as usize) {
        return;
    }
    type SpawnEmitterFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const [f32; 3],
        *const [f32; 3],
        bool,
        bool,
        f32,
        bool,
        f32,
    ) -> *mut c_void;
    type SetScaleFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);
    let Some(spawn_fn) = sym(SYM_SPAWN_EMITTER_AT_LOC).and_then(GameFn::<SpawnEmitterFn>::from_addr) else {
        return;
    };
    let ps = find_or_load_object(core::ptr::null_mut(), path);
    if !DefaultUserAddr::is_valid(ps as usize) {
        return;
    }
    let psc = unsafe { (spawn_fn.as_fn())(world_ctx, ps, &pos, &rot, true, false, 0.0, true, 1.0) };
    if DefaultUserAddr::is_valid(psc as usize) && (scale - 1.0).abs() > 0.05 {
        if let Some(scale_fn) = sym(SYM_SET_WORLD_SCALE_3D).and_then(GameFn::<SetScaleFn>::from_addr) {
            let s = [scale.clamp(0.15, 5.0); 3];
            unsafe { (scale_fn.as_fn())(psc, &s) };
        }
    }
}

/// Plays a spatial 3D sound cue at `pos` via `UGameplayStatics::PlaySoundAtLocation` when enabled.
/// On Win64 MSVC ABI, `FVector` (12 bytes) is passed by pointer (`*const [f32; 3]`).
pub fn play_spatial_sound(world_ctx: *mut c_void, pos: [f32; 3], cue_path: &str, cfg: &SoundSettings, vol_mult: f32, pitch: f32) {
    let vol = (cfg.volume * vol_mult).clamp(0.0, 2.0);
    if !cfg.enabled || vol <= 0.01 || cue_path.trim().is_empty() || !DefaultUserAddr::is_valid(world_ctx as usize) {
        return;
    }
    type PlayAtLocFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const [f32; 3], f32, f32, f32, *mut c_void, bool);
    type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
    let (Some(play_fn), Some(cls_fn)) = (
        sym(SYM_PLAY_SOUND_AT_LOC).and_then(GameFn::<PlayAtLocFn>::from_addr),
        sym(SYM_SOUND_BASE_CLASS).and_then(GameFn::<StaticClassFn>::from_addr),
    ) else {
        return;
    };
    let sound_cls = unsafe { (cls_fn.as_fn())() };
    if !DefaultUserAddr::is_valid(sound_cls as usize) {
        return;
    }
    let cue = find_or_load_object(sound_cls, cue_path);
    if !DefaultUserAddr::is_valid(cue as usize) {
        return;
    }
    unsafe { (play_fn.as_fn())(world_ctx, cue, &pos, vol, pitch.clamp(0.5, 2.0), 0.0, core::ptr::null_mut(), false) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::spell_book::VisualDirection;
    use std::time::Instant;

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
    fn slope_basis_is_orthonormal_and_projects_ground_runes() {
        let normal = [0.42, -0.30, 0.856];
        let (r, f, u) = surface_basis(normal, 35.0);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        assert!(dot(r, f).abs() < 1e-4 && dot(r, u).abs() < 1e-4 && dot(f, u).abs() < 1e-4);
        assert!((dot(r, r) - 1.0).abs() < 1e-4 && (dot(f, f) - 1.0).abs() < 1e-4 && (dot(u, u) - 1.0).abs() < 1e-4);

        let proj = WorldGlyphProjector::new([1200.0, 0.0, 0.0], normal, 35.0, 400.0, test_vp([0.0, 0.0, 300.0]), 1920.0, 1080.0);
        let (center, _) = proj.project(0.0, 0.0, 0.0).unwrap();
        let (risen, _) = proj.project(0.0, 0.0, 1.0).unwrap();
        assert!(risen[1] < center[1]);
        // Upright orientation: top of rune (`ly = -1`, far) must project higher on screen than bottom (`ly = +1`, near).
        let flat = WorldGlyphProjector::new([1200.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0, 300.0, test_vp([0.0, 0.0, 300.0]), 1920.0, 1080.0);
        let (top, _) = flat.project(0.0, -1.0, 0.0).unwrap();
        let (bot, _) = flat.project(0.0, 1.0, 0.0).unwrap();
        let (right, _) = flat.project(1.0, 0.0, 0.0).unwrap();
        let (mid, _) = flat.project(0.0, 0.0, 0.0).unwrap();
        assert!(top[1] < bot[1], "top of rune must project above bottom (got top={top:?} bot={bot:?})");
        assert!(right[0] > mid[0], "right side of rune must project right of center (got right={right:?} mid={mid:?})");
    }

    #[test]
    fn eight_ground_runes_emit_fx_timeline_cues_within_frame_budget() {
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
        let cues = draw_active_casts(&mut list, &mut casts, vp, 1200, 1.0);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(!list.cmds.is_empty());
        assert!(!cues.is_empty(), "fx_timeline cues must fire during cast");
        assert!(elapsed_ms < 45.0, "8 simultaneous ground runes took {elapsed_ms:.2} ms");
    }
}
