//! Pure-data ground-up, rune-driven species effect timeline (`fx_timeline`).
//!
//! Plugs identically into BOTH:
//! - the shipping in-game client (`ark-render/crates/ark-render/src/dino_motion/` via
//!   `UGameplayStatics::SpawnEmitterAtLocation`, `SpawnDecalAtLocation`, dynamic point light,
//!   `PlaySoundAtLocation`, and ask 95's `ark-ui::spell_book::rune`), AND
//! - ask 121's real-ARK GPU mod studio (real skins, ground, lighting, and cooked `.uasset` FX).
//!
//! **Coordinate contract (agreed with ask 121 — zero sign ambiguity):**
//! - `ground_break`, `emitters`, and `sounds` `local_offset_uu` are in **UE4 world-local space
//!   relative to `target_pos`** (ground under the dino): `+X` = forward from survivor toward dino,
//!   `+Y` = right, `+Z` = up along `target_normal`, units = cm / UU.
//! - `survivor_pose` / `survivor_sample` remain in survivor mesh-local space (`+X` left, `+Y`
//!   forward, `+Z` up, matching `human_male_tpv.uasset`).
//!
//! Every `asset_path` below was verified directly under Jon's
//! `ShooterGame/Content/PrimalEarth/` install (no invented assets, no preview-only fakes).

use crate::discover::{
    DiscoverFrame, LocomotionKind, SafeCameraOffset, SceneAct, SizeClass, SpeciesProfile,
    Temperament, sample_discover_frame,
};
use crate::math::{smootherstep, smoothstep};
use ark_contracts::dino_motion::{CastShowEvent, DinoVariant};

// --- Verified cooked ARK `UParticleSystem` paths ---
const FX_SHAKEN_DIRT: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/purlovia/p_purlovia_shakendirt.p_purlovia_shakendirt";
const FX_GROUND_BURST: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/purlovia/p_purlovia_groundburst.p_purlovia_groundburst";
const FX_DIRT_MOUND_OUT: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/purlovia/p_purlovia_dirtmound_out.p_purlovia_dirtmound_out";
const FX_IMPACT_ROCK: &str =
    "/Game/PrimalEarth/Effects/Particles/structures/stone/p_impactrock_nogpu.p_impactrock_nogpu";
const FX_FOOT_SM_LIGHT: &str =
    "/Game/PrimalEarth/Effects/Particles/dust/ps_dfootimp_sm_light.ps_dfootimp_sm_light";
const FX_FOOT_MED: &str =
    "/Game/PrimalEarth/Effects/Particles/dust/ps_dfootimp_med.ps_dfootimp_med";
const FX_FOOT_HUGE: &str =
    "/Game/PrimalEarth/Effects/Particles/dust/ps_dfootimp_huge.ps_dfootimp_huge";
const FX_GROUND_IMPACT_LG: &str =
    "/Game/PrimalEarth/Effects/Particles/dust/ps_groundimpactlarge.ps_groundimpactlarge";
const FX_STARTLE_DUST: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/chalico/p_chalico_startledust.p_chalico_startledust";
const FX_THROWN_SEEDS: &str =
    "/Game/PrimalEarth/Effects/Particles/misc/p_thrownseeds.p_thrownseeds";
const FX_EGG_GLOW: &str =
    "/Game/PrimalEarth/Effects/Particles/gameplay/eggglow.eggglow";
const FX_EQUUS_TAME: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/equus/p_equus_tame.p_equus_tame";
const FX_FLYING_DUST: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/equus/p_equus_flyingdust.p_equus_flyingdust";
const FX_BOSS_TELEPORT_BUILDUP: &str =
    "/Game/PrimalEarth/Effects/Particles/obelisk/p_spiderbossteleport_buildup.p_spiderbossteleport_buildup";
const FX_FORGE_FIRE: &str =
    "/Game/PrimalEarth/Effects/Particles/fire/p_forgefire.p_forgefire";
const FX_GRIFFIN_SHOCKWAVE: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/griffin/p_griffin_land_shockwave.p_griffin_land_shockwave";
const FX_AIR_EXPLOSION: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/tropeognathus/p_trope_airexplosion.p_trope_airexplosion";
const FX_ARGENT_REGEN: &str =
    "/Game/PrimalEarth/Effects/Particles/creatures/argentavis/p_argentavis_regen.p_argentavis_regen";
const FX_TEK_BEAM: &str =
    "/Game/PrimalEarth/Effects/Particles/structures/tek/placement_spawnin/p_tek_placement_beam.p_tek_placement_beam";
const FX_TEK_DONE: &str =
    "/Game/PrimalEarth/Effects/Particles/structures/tek/fabricator/p_tekfabricator_done2.p_tekfabricator_done2";
const FX_SHINY_GLOW: &str =
    "/Game/PrimalEarth/Effects/Particles/gameplay/lootchest/lootchest_glow_white_small.lootchest_glow_white_small";
const FX_SHINY_BURST: &str =
    "/Game/PrimalEarth/Effects/Particles/gameplay/supplycrate/p_supplycrate_destruction_level60.p_supplycrate_destruction_level60";
const FX_CONFETTI: &str =
    "/Game/PrimalEarth/Effects/Particles/env/christmas/p_confetti.p_confetti";

// --- Verified cooked ARK `USoundCue` paths ---
const SFX_DODO_IDLE: &str =
    "/Game/PrimalEarth/Sound/SFX/Dinos/Dodo/dodo_idle_temp_cue.dodo_idle_temp_cue";
const SFX_DODO_STARTLE: &str =
    "/Game/PrimalEarth/Sound/SFX/Dinos/Dodo/pw_dodo_voc_startle_cue.pw_dodo_voc_startle_cue";
const SFX_DODO_ATTACK: &str =
    "/Game/PrimalEarth/Sound/SFX/Dinos/Dodo/pw_dodo_voc_attack_cue.pw_dodo_voc_attack_cue";
const SFX_REX_STARTLE: &str =
    "/Game/PrimalEarth/Dinos/Rex/Sounds/rex_startled_cue.rex_startled_cue";
const SFX_REX_ATTACK: &str =
    "/Game/PrimalEarth/Dinos/Rex/Sounds/rex_attack_cue.rex_attack_cue";
const SFX_REX_ROAR: &str =
    "/Game/PrimalEarth/Dinos/Rex/Sounds/rex_roar_cue.rex_roar_cue";
const SFX_ARGENT_IDLE: &str =
    "/Game/PrimalEarth/Dinos/Argentavis/Sounds/argentavis_idle_cue.argentavis_idle_cue";
const SFX_ARGENT_TAKEOFF: &str =
    "/Game/PrimalEarth/Dinos/Argentavis/Sounds/argentavis_takeoff_cue.argentavis_takeoff_cue";
const SFX_ARGENT_FLY: &str =
    "/Game/PrimalEarth/Dinos/Argentavis/Sounds/argentavis_fly_cue.argentavis_fly_cue";

// --- Verified cooked ARK reaction animations ---
const ANIM_DODO_STARTLED: &str = "/Game/PrimalEarth/Dinos/Dodo/Animations/dodo-startled.dodo-startled";
const ANIM_REX_ROAR: &str = "/Game/PrimalEarth/Dinos/Rex/Animations/rex-roar.rex-roar";
const ANIM_ARGENT_TAKEOFF: &str =
    "/Game/PrimalEarth/Dinos/Argentavis/Animations/argentavis-ground-attack.argentavis-ground-attack";

/// Progressive piece-by-piece reveal state for ask 95's carved glowing ground rune
/// (`ark-ui/src/spell_book/rune.rs`). All draw factors are in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuneBuildState {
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

/// Ground fracture / uplift / under-lighting state centered at `target_pos` (UE4 world-local).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundBreakState {
    pub crack_radius_uu: f32,
    pub crack_depth_01: f32,
    pub uplift_01: f32,
    pub ground_glow_rgb: [f32; 3],
    pub ground_light_intensity: f32,
    pub light_radius_uu: f32,
    pub light_height_uu: f32,
}

/// A real cooked ARK `UParticleSystem` cue placed in UE4 world-local space relative to `target_pos`
/// (`+X` forward toward dino, `+Y` right, `+Z` up along `target_normal`, cm/UU).
#[derive(Clone, Debug, PartialEq)]
pub struct ArkEmitterCue {
    pub asset_path: &'static str,
    pub local_offset_uu: [f32; 3],
    pub scale: f32,
    pub rotation_yaw_deg: f32,
    /// Non-zero unique id for one-shot bursts (spawn once when crossing threshold); `0` = continuous.
    pub spawn_once_id: u32,
    pub active_01: f32,
    pub duration_s: f32,
    pub tint_rgb: [f32; 3],
}

/// A real cooked ARK `USoundCue` trigger in UE4 world-local space relative to `target_pos`.
#[derive(Clone, Debug, PartialEq)]
pub struct ArkSoundCue {
    pub asset_path: &'static str,
    pub trigger_id: u32,
    pub local_offset_uu: [f32; 3],
    pub volume: f32,
    pub pitch: f32,
}

/// Creature reaction cues paired with the rune & ground break (in-game & ask 121 GPU studio).
#[derive(Clone, Debug, PartialEq)]
pub struct DinoAnimCue {
    pub phase: SceneAct,
    pub head_yaw: f32,
    pub head_pitch: f32,
    pub jaw_open: f32,
    pub hop_cm: f32,
    pub wing_spread: f32,
    pub wing_flap: f32,
    pub tail_wag: f32,
    /// Real cooked reaction animation asset if known (`None` for unseen modded species).
    pub reaction_anim_hint: Option<&'static str>,
}

/// Complete shippable effect state for one moment (`progress_01 in 0..=1`) of a Discover show.
#[derive(Clone, Debug)]
pub struct SpeciesFxFrame {
    pub species_key: &'static str,
    pub act: SceneAct,
    pub progress: f32,
    pub rune_stage: u8,
    pub is_shiny: bool,
    pub rune_radius_uu: f32,
    pub rune_build: RuneBuildState,
    pub ground_break: GroundBreakState,
    pub emitters: Vec<ArkEmitterCue>,
    pub sounds: Vec<ArkSoundCue>,
    pub dino_anim_cue: DinoAnimCue,
    pub camera: SafeCameraOffset,
    /// Full underlying discover choreography (feeds `apply_survivor_discover_pose` in mesh-local space).
    pub discover: DiscoverFrame,
}

fn rune_stage_multiplier(stage: u8) -> f32 {
    [0.78, 0.90, 1.00, 1.12, 1.26][usize::from(stage.clamp(1, 5) - 1)]
}

fn default_rune_radius_uu(prof: &SpeciesProfile, ev: &CastShowEvent) -> f32 {
    let base = if ev.radius_uu > 20.0 {
        ev.radius_uu
    } else if ev.dino_radius_uu > 10.0 {
        ev.dino_radius_uu * 1.35
    } else {
        match prof.size {
            SizeClass::Tiny => 82.0,
            SizeClass::Small => 135.0,
            SizeClass::Medium => 205.0,
            SizeClass::Large => 340.0,
            SizeClass::Colossal => 480.0,
        }
    };
    base * rune_stage_multiplier(ev.clamped_stage())
}

fn push_once(
    emitters: &mut Vec<ArkEmitterCue>,
    p: f32,
    at_p: f32,
    asset_path: &'static str,
    local_offset_uu: [f32; 3],
    scale: f32,
    rotation_yaw_deg: f32,
    id: u32,
    duration_s: f32,
    tint_rgb: [f32; 3],
) {
    if p >= at_p {
        let local_t = ((p - at_p) / 0.25).clamp(0.0, 1.0);
        emitters.push(ArkEmitterCue {
            asset_path,
            local_offset_uu,
            scale,
            rotation_yaw_deg,
            spawn_once_id: id,
            active_01: (1.0 - local_t * 0.65).clamp(0.0, 1.0),
            duration_s,
            tint_rgb,
        });
    }
}

fn push_sfx(
    sounds: &mut Vec<ArkSoundCue>,
    p: f32,
    at_p: f32,
    asset_path: &'static str,
    trigger_id: u32,
    local_offset_uu: [f32; 3],
    volume: f32,
    pitch: f32,
) {
    if p >= at_p {
        sounds.push(ArkSoundCue { asset_path, trigger_id, local_offset_uu, volume, pitch });
    }
}

/// Evaluates the full rune-driven, ground-up effect timeline for any vanilla, variant, or modded species.
pub fn sample_species_fx(ev: &CastShowEvent, progress_01: f32) -> SpeciesFxFrame {
    let p = progress_01.clamp(0.0, 1.0);
    let variant = ev.variant_enum();
    let prof = SpeciesProfile::infer(&ev.dino_class, ev.dino_radius_uu, variant);
    let df = sample_discover_frame(&prof, ev, p);
    let stage = ev.clamped_stage();
    let radius = default_rune_radius_uu(&prof, ev);
    let dur_s = (ev.duration_ms.max(4_000) as f32) * 0.001;
    let time_s = p * dur_s;

    // --- 1. Piece-by-piece carved ground rune reveal (ask 95's `ark-ui/src/spell_book/rune.rs`) ---
    let fade = (smootherstep(p / 0.06) * smootherstep((1.0 - p) / 0.09)).clamp(0.0, 1.0);
    let scorch_alpha = smootherstep(p / 0.22) * fade;
    let outer_ring_draw = smoothstep((p - 0.08) / 0.20);
    let glyph_ring_draw = if stage >= 2 { smoothstep((p - 0.22) / 0.20) } else { 0.0 };
    let emblem_reveal = smoothstep((p - 0.28) / 0.22);
    let star_sigils_draw = if stage >= 3 { smoothstep((p - 0.34) / 0.22) } else { 0.0 };
    let cracks_draw = if stage >= 5 || prof.species_key == "rex" || prof.species_key == "titan_theropod" {
        smoothstep((p - 0.42) / 0.24)
    } else {
        smoothstep((p - 0.48) / 0.22) * 0.65
    };
    let crown_blades_draw = if stage >= 4 { smoothstep((p - 0.46) / 0.24) } else { 0.0 };
    let pillar_base = match stage {
        1 => 0.14,
        2 => 0.26,
        3 => 0.42,
        4 => 0.68,
        _ => 1.00,
    };
    let pillar_alpha =
        (smootherstep((p - 0.56) / 0.14) * 0.45 + df.climax_pulse * 0.72) * pillar_base * fade;
    let shiny_shards_alpha = if ev.is_shiny {
        smootherstep((p - 0.24) / 0.28) * fade
    } else {
        0.0
    };
    let rune_build = RuneBuildState {
        fade,
        scorch_alpha,
        outer_ring_draw,
        glyph_ring_draw,
        star_sigils_draw,
        crown_blades_draw,
        pillar_alpha: pillar_alpha.clamp(0.0, 1.0),
        cracks_draw: cracks_draw.clamp(0.0, 1.0),
        shiny_shards_alpha,
        emblem_reveal,
        spin_rad: time_s * (0.20 + df.climax_pulse * 0.55) * if ev.seed & 1 == 0 { 1.0 } else { -1.0 },
        pulse: (0.5 + 0.5 * (time_s * 3.2).sin()) * (0.35 + 0.65 * df.climax_pulse),
    };

    // --- 2. Ground break, uplift, and dynamic point light under the rune ---
    let uplift_01 = ((smootherstep((p - 0.40) / 0.28) * 0.55 + df.climax_pulse * 0.65)
        * (0.75 + stage as f32 * 0.10))
        .clamp(0.0, 1.0);
    let glow_mult = match stage {
        1 => 0.65,
        2 => 0.85,
        3 => 1.05,
        4 => 1.35,
        _ => 1.70,
    } * if ev.is_shiny { 1.25 } else { 1.0 };
    let light_intensity =
        (scorch_alpha * 1.6 + outer_ring_draw * 1.8 + df.climax_pulse * 5.2 + df.seal_burst * 2.2)
            * glow_mult;
    let ground_break = GroundBreakState {
        crack_radius_uu: radius * (0.45 + 0.72 * cracks_draw),
        crack_depth_01: (cracks_draw * (0.55 + 0.45 * df.climax_pulse)).clamp(0.0, 1.0),
        uplift_01,
        ground_glow_rgb: prof.accent_rgb,
        ground_light_intensity: light_intensity,
        light_radius_uu: radius * (1.8 + 0.9 * df.climax_pulse),
        light_height_uu: 28.0 + uplift_01 * 55.0 + df.climax_pulse * 40.0,
    };

    // --- 3. Real cooked ARK particle emitters & sound cues (UE4 world-local relative to `target_pos`) ---
    let mut emitters = Vec::with_capacity(12);
    let mut sounds = Vec::with_capacity(4);
    let s_mul = (radius / 180.0).clamp(0.45, 3.6);
    let col = prof.accent_rgb;

    // Shared Act 1 ground-stirring tremor (real Purlovia shaking soil — every species rises from the earth!)
    if (0.04..0.72).contains(&p) {
        emitters.push(ArkEmitterCue {
            asset_path: FX_SHAKEN_DIRT,
            local_offset_uu: [0.0, 0.0, 2.0],
            scale: s_mul * (0.65 + 0.35 * outer_ring_draw),
            rotation_yaw_deg: 0.0,
            spawn_once_id: 0,
            active_01: smootherstep((p - 0.04) / 0.14) * smootherstep((0.72 - p) / 0.10),
            duration_s: dur_s * 0.68,
            tint_rgb: col,
        });
    }

    let reaction_anim_hint = match prof.species_key {
        "dodo" => {
            // Playful ground pop -> startle dust puff -> golden nest glow -> seeds & celebration burst!
            push_once(&mut emitters, p, 0.14, FX_FOOT_SM_LIGHT, [0.0, 0.0, 2.0], s_mul * 1.15, 0.0, 101, 1.4, col);
            push_once(&mut emitters, p, 0.42, FX_DIRT_MOUND_OUT, [0.0, 0.0, 0.0], s_mul * 0.85, 25.0, 102, 1.8, col);
            if (0.28..0.94).contains(&p) {
                emitters.push(ArkEmitterCue {
                    asset_path: FX_EGG_GLOW,
                    local_offset_uu: [0.0, 0.0, 16.0],
                    scale: 0.75 + stage as f32 * 0.18 + df.climax_pulse * 0.45,
                    rotation_yaw_deg: 0.0,
                    spawn_once_id: 0,
                    active_01: (0.45 + df.climax_pulse * 0.55) * fade,
                    duration_s: dur_s * 0.66,
                    tint_rgb: col,
                });
            }
            // Startled payoff: dirt burst + startled fluff cloud + flying golden seeds + happy tame burst!
            push_once(&mut emitters, p, 0.68, FX_GROUND_BURST, [0.0, 0.0, 0.0], s_mul * 0.90, 0.0, 103, 2.2, col);
            push_once(&mut emitters, p, 0.70, FX_STARTLE_DUST, [0.0, 0.0, 18.0], s_mul * 1.35, 0.0, 104, 2.4, col);
            push_once(&mut emitters, p, 0.71, FX_THROWN_SEEDS, [0.0, 0.0, 24.0], 1.25 + stage as f32 * 0.22, 0.0, 105, 2.8, [1.0, 0.88, 0.42]);
            push_once(&mut emitters, p, 0.72, FX_EQUUS_TAME, [0.0, 0.0, 10.0], 0.65 + stage as f32 * 0.14, 0.0, 106, 2.6, col);
            push_sfx(&mut sounds, p, 0.22, SFX_DODO_IDLE, 201, [0.0, 0.0, 35.0], 0.85, 1.0);
            push_sfx(&mut sounds, p, 0.68, SFX_DODO_STARTLE, 202, [0.0, 0.0, 42.0], 1.0, 1.0);
            push_sfx(&mut sounds, p, 0.74, SFX_DODO_ATTACK, 203, [0.0, 0.0, 48.0], 0.92, 1.04);
            Some(ANIM_DODO_STARTLED)
        }
        "rex" | "titan_theropod" => {
            // Seismic ground break -> obelisk rune buildup -> volcanic forge fire ring -> crater roar!
            push_once(&mut emitters, p, 0.16, FX_FOOT_HUGE, [0.0, 0.0, 0.0], s_mul * 0.85, 0.0, 111, 2.2, col);
            if (0.36..0.86).contains(&p) {
                emitters.push(ArkEmitterCue {
                    asset_path: FX_BOSS_TELEPORT_BUILDUP,
                    local_offset_uu: [0.0, 0.0, 6.0],
                    scale: 0.70 + stage as f32 * 0.14,
                    rotation_yaw_deg: 0.0,
                    spawn_once_id: 0,
                    active_01: smootherstep((p - 0.36) / 0.25) * smootherstep((0.86 - p) / 0.12),
                    duration_s: dur_s * 0.50,
                    tint_rgb: col,
                });
            }
            // Ring of 4 volcanic forge fire vents erupting along broken rune fissures!
            if p >= 0.52 && p < 0.92 {
                let f_act = smootherstep((p - 0.52) / 0.12) * smootherstep((0.92 - p) / 0.16);
                for qi in 0..4usize {
                    let ang = qi as f32 * core::f32::consts::FRAC_PI_2 + 0.4;
                    emitters.push(ArkEmitterCue {
                        asset_path: FX_FORGE_FIRE,
                        local_offset_uu: [ang.cos() * radius * 0.78, ang.sin() * radius * 0.78, 4.0],
                        scale: 1.05 + stage as f32 * 0.16,
                        rotation_yaw_deg: ang.to_degrees(),
                        spawn_once_id: 0,
                        active_01: f_act,
                        duration_s: dur_s * 0.40,
                        tint_rgb: [1.0, 0.46, 0.14],
                    });
                }
            }
            push_once(&mut emitters, p, 0.69, FX_GROUND_IMPACT_LG, [0.0, 0.0, 2.0], s_mul * 1.15, 0.0, 112, 3.0, col);
            push_once(&mut emitters, p, 0.70, FX_IMPACT_ROCK, [0.0, 0.0, 10.0], s_mul * 1.20, 0.0, 113, 2.6, col);
            push_once(&mut emitters, p, 0.70, FX_GROUND_BURST, [0.0, 0.0, 0.0], s_mul * 1.30, 0.0, 114, 2.8, col);
            push_sfx(&mut sounds, p, 0.28, SFX_REX_STARTLE, 211, [0.0, 0.0, 160.0], 0.85, 0.96);
            push_sfx(&mut sounds, p, 0.64, SFX_REX_ATTACK, 212, [0.0, 0.0, 180.0], 0.95, 1.0);
            push_sfx(&mut sounds, p, 0.69, SFX_REX_ROAR, 213, [0.0, 0.0, 220.0], 1.15, 1.0);
            Some(ANIM_REX_ROAR)
        }
        "argentavis" | "mythic_flyer" | "agile_flyer" => {
            // Swirling updraft dust -> compressed air boom -> griffin wing-downwash shockwave + regen aura!
            if (0.24..0.88).contains(&p) {
                emitters.push(ArkEmitterCue {
                    asset_path: FX_FLYING_DUST,
                    local_offset_uu: [0.0, 0.0, 8.0],
                    scale: s_mul * (0.9 + 0.4 * df.climax_pulse),
                    rotation_yaw_deg: 0.0,
                    spawn_once_id: 0,
                    active_01: smootherstep((p - 0.24) / 0.20) * smootherstep((0.88 - p) / 0.14),
                    duration_s: dur_s * 0.64,
                    tint_rgb: col,
                });
            }
            push_once(&mut emitters, p, 0.67, FX_GRIFFIN_SHOCKWAVE, [0.0, 0.0, 6.0], s_mul * 1.10, 0.0, 121, 2.4, col);
            push_once(&mut emitters, p, 0.70, FX_AIR_EXPLOSION, [0.0, 0.0, 48.0], s_mul * 0.95, 0.0, 122, 2.2, col);
            push_once(&mut emitters, p, 0.72, FX_ARGENT_REGEN, [0.0, 0.0, 90.0], 1.10 + stage as f32 * 0.16, 0.0, 123, 3.0, col);
            push_sfx(&mut sounds, p, 0.25, SFX_ARGENT_IDLE, 221, [0.0, 0.0, 110.0], 0.85, 1.0);
            push_sfx(&mut sounds, p, 0.67, SFX_ARGENT_TAKEOFF, 222, [0.0, 0.0, 120.0], 1.05, 1.0);
            push_sfx(&mut sounds, p, 0.78, SFX_ARGENT_FLY, 223, [0.0, 0.0, 150.0], 0.90, 1.0);
            Some(ANIM_ARGENT_TAKEOFF)
        }
        _ => {
            // Adaptive ground-up FX for ANY vanilla or unseen modded creature!
            let impact_fx = match prof.size {
                SizeClass::Tiny | SizeClass::Small => FX_FOOT_SM_LIGHT,
                SizeClass::Medium => FX_FOOT_MED,
                SizeClass::Large | SizeClass::Colossal => FX_FOOT_HUGE,
            };
            push_once(&mut emitters, p, 0.18, impact_fx, [0.0, 0.0, 2.0], s_mul, 0.0, 131, 1.8, col);
            if prof.locomotion == LocomotionKind::Flyer {
                push_once(&mut emitters, p, 0.68, FX_GRIFFIN_SHOCKWAVE, [0.0, 0.0, 6.0], s_mul, 0.0, 132, 2.4, col);
                push_once(&mut emitters, p, 0.71, FX_AIR_EXPLOSION, [0.0, 0.0, 40.0], s_mul * 0.85, 0.0, 133, 2.2, col);
            } else if matches!(prof.temperament, Temperament::Apex | Temperament::Titan | Temperament::Predator) {
                push_once(&mut emitters, p, 0.69, FX_GROUND_IMPACT_LG, [0.0, 0.0, 2.0], s_mul, 0.0, 132, 2.8, col);
                push_once(&mut emitters, p, 0.70, FX_IMPACT_ROCK, [0.0, 0.0, 10.0], s_mul, 0.0, 133, 2.4, col);
            } else {
                push_once(&mut emitters, p, 0.69, FX_GROUND_BURST, [0.0, 0.0, 0.0], s_mul, 0.0, 132, 2.2, col);
                push_once(&mut emitters, p, 0.71, FX_EQUUS_TAME, [0.0, 0.0, 12.0], s_mul * 0.80, 0.0, 133, 2.4, col);
            }
            None
        }
    };

    // --- 4. Stage 4..=5 monolith burst, Tek variant beam, and Shiny prismatic overlay ---
    if stage >= 5 {
        push_once(&mut emitters, p, 0.52, FX_IMPACT_ROCK, [radius * 0.88, 0.0, 6.0], s_mul * 0.75, 0.0, 141, 2.2, col);
        push_once(&mut emitters, p, 0.54, FX_IMPACT_ROCK, [-radius * 0.88, 0.0, 6.0], s_mul * 0.75, 180.0, 142, 2.2, col);
        push_once(&mut emitters, p, 0.68, FX_BOSS_TELEPORT_BUILDUP, [0.0, 0.0, 4.0], s_mul * 0.85, 0.0, 143, 3.0, col);
    }
    if variant == DinoVariant::Tek {
        push_once(&mut emitters, p, 0.44, FX_TEK_BEAM, [0.0, 0.0, 0.0], s_mul * 0.72, 0.0, 151, 3.2, [0.22, 0.85, 1.0]);
        push_once(&mut emitters, p, 0.72, FX_TEK_DONE, [0.0, 0.0, 28.0], s_mul * 0.90, 0.0, 152, 2.6, [0.22, 0.85, 1.0]);
    }
    if ev.is_shiny {
        if (0.24..0.95).contains(&p) {
            emitters.push(ArkEmitterCue {
                asset_path: FX_SHINY_GLOW,
                local_offset_uu: [0.0, 0.0, 24.0],
                scale: 1.0 + stage as f32 * 0.22,
                rotation_yaw_deg: 0.0,
                spawn_once_id: 0,
                active_01: shiny_shards_alpha,
                duration_s: dur_s * 0.70,
                tint_rgb: [1.0, 0.96, 0.78],
            });
        }
        push_once(&mut emitters, p, 0.70, FX_SHINY_BURST, [0.0, 0.0, 8.0], s_mul * 0.90, 0.0, 161, 2.8, [1.0, 0.92, 0.55]);
        push_once(&mut emitters, p, 0.71, FX_CONFETTI, [0.0, 0.0, 52.0], 0.95 + stage as f32 * 0.14, 0.0, 162, 3.0, [1.0, 0.96, 0.86]);
    }

    SpeciesFxFrame {
        species_key: prof.species_key,
        act: df.act,
        progress: p,
        rune_stage: stage,
        is_shiny: ev.is_shiny,
        rune_radius_uu: radius,
        rune_build,
        ground_break,
        emitters,
        sounds,
        dino_anim_cue: DinoAnimCue {
            phase: df.act,
            head_yaw: df.dino_head_yaw,
            head_pitch: df.dino_head_pitch,
            jaw_open: df.dino_jaw_open,
            hop_cm: df.dino_hop_cm,
            wing_spread: df.dino_wing_spread,
            wing_flap: df.dino_wing_flap,
            tail_wag: df.dino_tail_wag,
            reaction_anim_hint,
        },
        camera: df.camera,
        discover: df,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::dino_motion::CastAction;

    fn mk_ev(dino_class: &str, stage: u8, shiny: bool, variant: u8) -> CastShowEvent {
        CastShowEvent {
            show_id: 7,
            seed: 42,
            action: CastAction::DiscoverStart,
            caster_id: 1,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: dino_class.into(),
            dino_id: 99,
            dino_radius_uu: 0.0,
            variant,
            level: (stage as u16) * 65,
            rune_stage: stage,
            is_shiny: shiny,
            book_tier: 2,
            target_pos: [320.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 0.0,
            duration_ms: 12_000,
            appear_ms: 0,
        }
    }

    #[test]
    fn dodo_rune_builds_piece_by_piece_and_fires_verified_ark_assets() {
        let ev = mk_ev("Dodo_Character_BP_C", 3, false, 0);
        let f1 = sample_species_fx(&ev, 0.12);
        let f2 = sample_species_fx(&ev, 0.45);
        let f3 = sample_species_fx(&ev, 0.76);
        assert!(f1.rune_build.scorch_alpha > 0.2);
        assert!(f2.rune_build.outer_ring_draw > 0.99);
        assert!(f2.rune_build.glyph_ring_draw > 0.95);
        assert!(f3.rune_build.star_sigils_draw > 0.99);
        assert!(f3.ground_break.ground_light_intensity > f1.ground_break.ground_light_intensity * 2.0);
        assert!(f3.ground_break.light_radius_uu > 0.0 && f3.ground_break.light_height_uu > 0.0);
        assert_eq!(f3.dino_anim_cue.reaction_anim_hint, Some(ANIM_DODO_STARTLED));
        assert!(f3.emitters.iter().any(|e| e.asset_path == FX_STARTLE_DUST));
        assert!(f3.emitters.iter().any(|e| e.asset_path == FX_THROWN_SEEDS));
        assert!(f3.sounds.iter().any(|s| s.asset_path == SFX_DODO_STARTLE));
        for e in &f3.emitters {
            assert!(e.asset_path.starts_with("/Game/PrimalEarth/"));
            assert!(e.duration_s > 0.0);
        }
    }

    #[test]
    fn stage_five_and_shiny_unlock_cracks_blades_and_prismatic_layers() {
        let s1 = sample_species_fx(&mk_ev("Rex_Character_BP_C", 1, false, 0), 0.76);
        let s5 = sample_species_fx(&mk_ev("Rex_Character_BP_C", 5, false, 0), 0.76);
        let sh = sample_species_fx(&mk_ev("Dodo_Character_BP_C", 3, true, 0), 0.76);
        assert!(s5.rune_radius_uu > s1.rune_radius_uu * 1.4);
        assert!(s5.rune_build.crown_blades_draw > 0.95 && s1.rune_build.crown_blades_draw == 0.0);
        assert!(s5.rune_build.pillar_alpha > s1.rune_build.pillar_alpha * 3.0);
        assert!(sh.rune_build.shiny_shards_alpha > 0.9);
        assert!(sh.emitters.iter().any(|e| e.asset_path == FX_SHINY_BURST));
        assert!(sh.emitters.iter().any(|e| e.asset_path == FX_CONFETTI));
    }

    #[test]
    fn rex_argent_and_unseen_modded_species_stay_distinct() {
        let rex = sample_species_fx(&mk_ev("Rex_Character_BP_C", 4, false, 0), 0.78);
        let arg = sample_species_fx(&mk_ev("Argent_Character_BP_C", 4, false, 0), 0.78);
        let modd = sample_species_fx(&mk_ev("/Game/Mods/X/SkyDrake_Character_BP_C", 2, false, 1), 0.78);
        assert!(rex.emitters.iter().any(|e| e.asset_path == FX_FORGE_FIRE));
        assert!(arg.emitters.iter().any(|e| e.asset_path == FX_GRIFFIN_SHOCKWAVE));
        assert!(modd.emitters.iter().any(|e| e.asset_path == FX_TEK_BEAM));
        assert!(modd.emitters.iter().any(|e| e.asset_path == FX_AIR_EXPLOSION));
    }
}
