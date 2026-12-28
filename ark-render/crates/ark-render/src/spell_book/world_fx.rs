//! The ground seals under a cast or an aim (which decals `seals.rs` should show this frame) and the
//! `dino_motion::fx_timeline` emitter and sound cues that go with a cast.

use super::seals::{IMPACT, POOL, SIGILS, Seal};
use ::ark_ui::color::Color;
use ::ark_ui::spell_book::motes::{LANDING_S, MoteStage, Motes, Symbol};
use ::ark_ui::spell_book::{DinoGlyphSpec, glyph_spec_for};
use ark_contracts::dino_motion::{CastAction, CastShowEvent};
use ark_contracts::spell_book::{SoundSettings, WireAimRune, WireCastFx, stage_for_level, variant_code_for_class};
use crate::ue::{sym, wide};
use core::ffi::c_void;
use dino_motion::fx_timeline::{ArkSoundCue, sample_species_fx};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, Validity};
use std::collections::HashSet;

/// Maximum simultaneous ground runes / shows so mass tribe summons stay silky smooth.
pub const MAX_ACTIVE_CASTS: usize = 16;
const SHINY: [f32; 3] = [1.0, 0.72, 0.18];
/// Stock's large ground impact, for the real dust under a landing dino.
const FX_LANDING_DUST: &str = "/Game/PrimalEarth/Effects/Particles/dust/ps_groundimpactlarge.ps_groundimpactlarge";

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

/// One live ground rune + Ask 114 `fx_timeline` cue tracker in the 3D world.
#[derive(Clone, Debug)]
pub struct ActiveCastFx {
    pub show: CastShowEvent,
    pub spec: DinoGlyphSpec,
    pub started_ms: u64,
    pub discover_progress: Option<f32>,
    pub paused: bool,
    /// The dino being read, found in this world so the script follows it as it moves.
    pub follow: Option<[i32; 2]>,
    /// Its middle, capsule radius and half height this frame.
    pub body: Option<([f32; 3], f32, f32)>,
    landed: bool,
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
        // The server's cast ends as the dino appears; its landing and the dust settling outlast it.
        if ev.action != CastAction::DiscoverStart {
            let shown = match ev.action {
                CastAction::Deploy => 2_600,
                CastAction::Reclaim => 1_500,
                _ => 1_200,
            };
            ev.duration_ms = ev.duration_ms.clamp(shown, 12_000);
        }
        Self {
            spec: glyph_spec_for(&ev.dino_class, None),
            show: ev,
            started_ms: now_ms,
            discover_progress: None,
            paused: false,
            follow: None,
            body: None,
            landed: false,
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

    pub fn elapsed_s(&self, now_ms: u64) -> f32 {
        now_ms.saturating_sub(self.started_ms) as f32 * 0.001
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

fn collect_cues(cast: &mut ActiveCastFx, now_ms: u64, sounds: &[ArkSoundCue], out: &mut Vec<TriggeredCue>) {
    let ev = &cast.show;
    if ev.action == CastAction::Deploy && !cast.landed && cast.elapsed_s(now_ms) >= LANDING_S {
        cast.landed = true;
        out.push(TriggeredCue::Emitter {
            pos: ev.target_pos,
            rot: [0.0, ev.caster_yaw_deg, 0.0],
            path: FX_LANDING_DUST,
            scale: (ev.radius_uu / 260.0).clamp(0.6, 3.0),
        });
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

/// The light a reading is done by: lamp on old paper.
pub const READING: [f32; 3] = [1.0, 0.72, 0.36];

/// The species' seal light in sRGB, for the motes over it.
fn species_light(spec: &DinoGlyphSpec, shiny: bool) -> [f32; 3] {
    if shiny { SHINY } else { [spec.glow.r, spec.glow.g, spec.glow.b] }
}

/// The wisps, embers, sparks and dust of every live cast. A dino being taken back streams into the
/// holder's own book at `book`, or up and away when someone else holds it.
pub fn cast_motes(casts: &[ActiveCastFx], now_ms: u64, scale_mult: f32, book: Option<[f32; 3]>) -> Vec<Motes> {
    let mult = scale_mult.clamp(0.4, 3.0);
    casts
        .iter()
        .map(|cast| {
            let ev = &cast.show;
            let into = book.filter(|_| ev.is_local_player).unwrap_or([ev.caster_pos[0], ev.caster_pos[1], ev.caster_pos[2] + 60.0]);
            let reading = matches!(ev.action, CastAction::DiscoverStart | CastAction::DiscoverComplete | CastAction::Scan);
            // The dino as it stands now; out of this client's sight, where the server last had it.
            let (middle, body_radius, height_uu) = cast.body.unwrap_or((ev.target_pos, ev.dino_radius_uu, ev.dino_radius_uu));
            // Only a reading looks its picture up. Its class is loaded: the dino is there. Until ARK has
            // its picture nothing of it shows, so neither does a way of moving not yet known.
            let symbol = || Symbol {
                icon: crate::map::species_icon::texture(&ev.dino_class),
                species: cast.spec.rune_seed,
                life: crate::map::species_icon::life(&ev.dino_class).unwrap_or_default(),
                rank: ev.rune_stage,
            };
            let stage = match ev.action {
                CastAction::DiscoverStart => MoteStage::Learn { progress: cast.progress(now_ms), height_uu, symbol: symbol() },
                CastAction::DiscoverComplete => MoteStage::Learned { height_uu, symbol: symbol() },
                CastAction::Scan => MoteStage::Scan { progress: cast.progress(now_ms), height_uu, symbol: symbol() },
                CastAction::Deploy => MoteStage::Arrive,
                _ => MoteStage::Store { into },
            };
            let dim = if cast.paused { 0.3 } else { 1.0 };
            Motes {
                stage,
                pos: if reading { middle } else { ev.target_pos },
                radius_uu: if reading { (body_radius * 1.5).max(70.0) } else { ev.radius_uu * mult },
                color: if reading { READING.map(|v: f32| v * dim) } else { species_light(&cast.spec, ev.is_shiny) },
                seed: ev.show_id,
                time_s: cast.elapsed_s(now_ms),
            }
        })
        .collect()
}

fn linear(c: Color) -> [f32; 3] {
    [c.r, c.g, c.b].map(|v| v.clamp(0.0, 1.0).powf(2.2))
}

fn species_seal(spec: &DinoGlyphSpec, shiny: bool) -> (Option<u8>, [f32; 3]) {
    let sigil = (spec.rune_seed % u64::from(SIGILS)) as u8;
    (Some(sigil), if shiny { SHINY } else { linear(spec.glow) })
}

/// The seals of all live casts, pruning finished ones, and the `fx_timeline` emitter and sound cues
/// newly crossed this frame.
pub fn cast_seals(casts: &mut Vec<ActiveCastFx>, now_ms: u64, scale_mult: f32, seals: &mut Vec<Seal>) -> Vec<TriggeredCue> {
    casts.retain(|c| !c.expired(now_ms));
    let mult = scale_mult.clamp(0.4, 3.0);
    let mut cues = Vec::new();
    for cast in casts.iter_mut() {
        let p = cast.progress(now_ms);
        let fx = sample_species_fx(&cast.show, p);
        collect_cues(cast, now_ms, &fx.sounds, &mut cues);
        let ev = &cast.show;
        // Reading a dino is shown round its body, never on the ground.
        if matches!(ev.action, CastAction::DiscoverStart | CastAction::DiscoverComplete | CastAction::Scan) {
            continue;
        }
        // A cast burns in fast and dies down slowly.
        let env = (p / 0.14).clamp(0.0, 1.0).min(((1.0 - p) / 0.22).clamp(0.0, 1.0));
        let since = cast.elapsed_s(now_ms) - LANDING_S;
        let flare = if ev.action == CastAction::Deploy && since >= 0.0 { 2.0 * (-since * 5.0).exp() } else { 0.0 };
        let strength = env * (0.75 + 0.6 * fx.rune_build.pulse + flare);
        let (sigil, color) = species_seal(&cast.spec, ev.is_shiny);
        seals.push(Seal {
            key: (0, ev.show_id),
            ring: ev.clamped_stage(),
            sigil,
            pos: ev.target_pos,
            normal: ev.target_normal,
            yaw_deg: ev.caster_yaw_deg + fx.rune_build.spin_rad.to_degrees(),
            radius_uu: ev.radius_uu * mult,
            color,
            light: strength,
            cut: env,
        });
        // The cast lights the ground round it, hard at the instant of a landing.
        let since = cast.elapsed_s(now_ms) - LANDING_S;
        let flash = if ev.action == CastAction::Deploy && since >= 0.0 { 2.2 * (-since * 4.0).exp() } else { 0.0 };
        seals.push(Seal {
            key: (4, ev.show_id),
            ring: POOL,
            sigil: None,
            pos: ev.target_pos,
            normal: ev.target_normal,
            yaw_deg: 0.0,
            radius_uu: ev.radius_uu * mult * 2.6,
            color,
            light: env * (0.3 * strength.min(1.2) + flash),
            cut: env,
        });
        let since = cast.elapsed_s(now_ms) - LANDING_S;
        if ev.action == CastAction::Deploy && since >= 0.0 {
            // The weight breaks the ground: cracks burning out from under the feet, then settling shut.
            seals.push(Seal {
                key: (3, ev.show_id),
                ring: IMPACT,
                sigil: None,
                pos: ev.target_pos,
                normal: ev.target_normal,
                yaw_deg: ev.caster_yaw_deg,
                radius_uu: ev.radius_uu * mult * 1.7,
                color,
                light: 3.0 * (-since * 2.6).exp(),
                cut: ((1.7 - since) / 0.5).clamp(0.0, 1.0),
            });
        }
    }
    cues
}

/// The seal under a holder's aim (the local player or a relayed nearby one). A dino not yet
/// learned gets none.
pub fn aim_seal(key: (u8, u64), aim: &WireAimRune, time_s: f32, light: f32) -> Option<Seal> {
    if aim.unknown {
        return None;
    }
    let (sigil, color) = species_seal(&glyph_spec_for(&aim.species_class, None), aim.shiny);
    Some(Seal {
        key,
        ring: aim.stage.clamp(1, 5),
        sigil,
        pos: aim.pos,
        normal: aim.normal,
        yaw_deg: aim.yaw_deg + time_s * 6.0,
        radius_uu: aim.radius_uu.clamp(70.0, 900.0),
        color,
        // Breathing while it waits to be used.
        light: light * (0.85 + 0.15 * (time_s * 2.4).sin()),
        cut: 1.0,
    })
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

    #[test]
    fn slope_basis_is_orthonormal() {
        let (r, f, u) = surface_basis([0.42, -0.30, 0.856], 35.0);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        assert!(dot(r, f).abs() < 1e-4 && dot(r, u).abs() < 1e-4 && dot(f, u).abs() < 1e-4);
        assert!((dot(r, r) - 1.0).abs() < 1e-4 && (dot(f, f) - 1.0).abs() < 1e-4 && (dot(u, u) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn casts_put_a_seal_on_the_ground_and_fire_their_cues() {
        let mut casts: Vec<ActiveCastFx> = ["Rex_Character_BP_C", "Dodo_Character_BP_C"]
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let fx = WireCastFx {
                    cast_id: i as u64 + 1,
                    species_class: (*s).into(),
                    pos: [1400.0, i as f32 * 600.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    yaw_deg: 45.0,
                    radius_uu: 380.0,
                    duration_ms: 2500,
                    direction: VisualDirection::RunicGrimoire,
                };
                ActiveCastFx::from_wire(&fx, 0)
            })
            .collect();
        let mut seals = Vec::new();
        let cues = cast_seals(&mut casts, 1200, 1.0, &mut seals);
        assert!(cues.iter().any(|c| matches!(c, TriggeredCue::Emitter { path, .. } if *path == FX_LANDING_DUST)), "a landing raises dust");
        assert_eq!(cast_motes(&casts, 1200, 1.0, None).len(), 2);
        assert_eq!(seals.iter().filter(|s| s.ring == IMPACT).count(), 2, "a landing cracks the ground");
        assert_eq!(seals.iter().filter(|s| s.ring == POOL).count(), 2, "each cast lights its ground");
        seals.retain(|s| s.ring != IMPACT && s.ring != POOL);
        assert_eq!(seals.len(), 2);
        assert!(seals.iter().all(|s| s.ring >= 1 && s.sigil.is_some() && s.light > 0.5 && s.cut > 0.9));
        assert_ne!(seals[0].key, seals[1].key);
        seals.clear();
        cast_seals(&mut casts, 2600, 1.0, &mut seals);
        assert!(seals.is_empty(), "a finished cast leaves no seal");
    }
}
