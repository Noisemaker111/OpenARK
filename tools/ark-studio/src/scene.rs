//! Pure scene model wired directly to Ask 114's landed `dino-motion::fx_timeline`.
//!
//! Coordinate convention:
//! - Ground/emitter/light/sound offsets are UE4 world-local relative to `target_pos`:
//!   `+X` = forward (survivor toward dino), `+Y` = right, `+Z` = up along `target_normal`, cm / UU.
//! - Survivor skeletal bone overrides live in survivor mesh-local space (`+X` left, `+Y` forward, `+Z` up).

use ark_contracts::dino_motion::{CastAction, CastShowEvent};
use ark_ui::spell_book::rune::RuneBuild;
use dino_motion::discover::SceneAct;
use dino_motion::fx_timeline::sample_species_fx;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpotPreset {
    Beach,
    Jungle,
    Redwood,
    Cave,
}

impl SpotPreset {
    #[allow(dead_code)]
    pub const ALL: [Self; 4] = [Self::Beach, Self::Jungle, Self::Redwood, Self::Cave];

    pub fn from_name(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "jungle" | "forest" => Self::Jungle,
            "redwood" | "redwoods" => Self::Redwood,
            "cave" => Self::Cave,
            _ => Self::Beach,
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Beach => "The Southern Islet (Beach)",
            Self::Jungle => "Jungle Clearing",
            Self::Redwood => "Redwood Floor",
            Self::Cave => "Dark Cave",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurvivorGear {
    Hide,
    Cloth,
    Flak,
    Bare,
}

impl SurvivorGear {
    pub const ALL: [Self; 4] = [Self::Hide, Self::Cloth, Self::Flak, Self::Bare];

    pub fn from_name(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "cloth" | "burlap" => Self::Cloth,
            "flak" | "metal" => Self::Flak,
            "bare" | "none" => Self::Bare,
            _ => Self::Hide,
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Hide => "Hide Armor",
            Self::Cloth => "Cloth Armor",
            Self::Flak => "Flak Armor",
            Self::Bare => "Survivor Base",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroundBreak {
    pub crack_radius_uu: f32,
    pub crack_depth_01: f32,
    pub uplift_01: f32,
    pub ground_glow_rgb: [f32; 3],
    pub ground_light_intensity: f32,
    pub light_radius_uu: f32,
    pub light_height_uu: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArkEmitterCue {
    pub asset_path: String,
    pub local_offset_uu: [f32; 3],
    pub scale: f32,
    pub rotation_yaw_deg: f32,
    pub spawn_once_id: u32,
    pub active_01: f32,
    pub tint_rgb: [f32; 3],
    pub duration_s: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArkSoundCue {
    pub asset_path: String,
    pub trigger_id: u32,
    pub local_offset_uu: [f32; 3],
    pub volume: f32,
    pub pitch: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DinoAnimCue {
    pub phase: String,
    pub head_yaw: f32,
    pub head_pitch: f32,
    pub jaw_open: f32,
    pub hop_cm: f32,
    pub wing_spread: f32,
    pub wing_flap: f32,
    pub tail_wag: f32,
    pub reaction_anim_hint: String,
}

/// Pure data frame consumed identically by `ark-studio` and the live in-game client.
#[derive(Clone, Debug)]
pub struct SpeciesFxFrame {
    pub progress_01: f32,
    pub time_s: f32,
    pub rune_build: RuneBuild,
    pub ground_break: GroundBreak,
    #[allow(dead_code)]
    pub emitters: Vec<ArkEmitterCue>,
    #[allow(dead_code)]
    pub sounds: Vec<ArkSoundCue>,
    pub dino_anim_cue: DinoAnimCue,
    pub reaction_blend_01: f32,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct StudioConfig {
    pub species_bp: String,
    pub species_class: String,
    pub dino_colors: [u8; 6],
    pub stage: u8,
    pub shiny: bool,
    pub level: u16,
    pub spot: SpotPreset,
    pub gear: SurvivorGear,
    pub duration_s: f32,
    pub show_hud: bool,
    pub show_cost_overlay: bool,
}

impl Default for StudioConfig {
    fn default() -> Self {
        Self {
            species_bp: "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C".into(),
            species_class: "Dodo_Character_BP_C".into(),
            // Classic natural coastal island dodo colors (warm cream, dark slate-brown, amber beak)
            dino_colors: [0, 0, 0, 0, 0, 0],
            stage: 5,
            shiny: false,
            level: 312,
            spot: SpotPreset::Beach,
            gear: SurvivorGear::Hide,
            duration_s: 6.0,
            show_hud: true,
            show_cost_overlay: true,
        }
    }
}

/// Measured per-frame cost readout shown live in the studio and JSON export.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct FrameStats {
    pub cpu_ms: f32,
    pub gpu_ms: f32,
    pub draw_calls: u32,
    pub triangles: u32,
    pub rune_triangles: u32,
    pub particles: u32,
    pub bones: u32,
    pub textures_mb: f32,
    pub fps_est: f32,
}

/// Scale UE4 point-light intensity from `dino-motion::fx_timeline` into `ark-studio`'s noon shader exposure.
const STUDIO_LIGHT_SCALE: f32 = 1.0 / 6.0;

/// Ground-up discovery sequence driven directly by Ask 114's landed `dino_motion::fx_timeline::sample_species_fx`.
pub fn eval_dodo_discover(cfg: &StudioConfig, progress_01: f32, time_s: f32) -> SpeciesFxFrame {
    let p = progress_01.clamp(0.0, 1.0);
    let ev = CastShowEvent {
        show_id: 1,
        seed: 42,
        action: CastAction::DiscoverStart,
        caster_id: 1,
        caster_pos: [-192.0, -18.0, 0.0],
        caster_yaw_deg: 7.0,
        is_local_player: true,
        dino_class: cfg.species_class.clone(),
        dino_id: 1,
        dino_radius_uu: 0.0,
        variant: 0,
        level: cfg.level,
        rune_stage: cfg.stage,
        is_shiny: cfg.shiny,
        book_tier: 2,
        target_pos: [14.0, 0.0, 0.0],
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: 0.0,
        duration_ms: (cfg.duration_s.max(4.0) * 1000.0).round() as u32,
        appear_ms: 0,
    };
    let fx = sample_species_fx(&ev, p);
    let rb = fx.rune_build;
    let gb = fx.ground_break;
    let phase = match fx.dino_anim_cue.phase {
        SceneAct::Notice => "ACT 1: GROUND CRACKS".to_string(),
        SceneAct::Study => "ACT 2: RUNE CARVED".to_string(),
        SceneAct::Resonance => "ACT 3: CROWN IGNITES".to_string(),
        SceneAct::Climax if fx.species_key == "dodo" => "ACT 4: DODO STARTLED".to_string(),
        SceneAct::Climax => format!("ACT 4: {} CLIMAX", fx.species_key.to_ascii_uppercase()),
        SceneAct::Seal => "ACT 5: ENTRY RECORDED".to_string(),
    };

    SpeciesFxFrame {
        progress_01: p,
        time_s,
        rune_build: RuneBuild {
            fade: rb.fade,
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
            // Lift 0..1 pulse from fx_timeline into studio shader's 0.85..1.50 range so idle rune lines stay visible.
            pulse: 0.85 + 0.65 * rb.pulse,
        },
        ground_break: GroundBreak {
            crack_radius_uu: gb.crack_radius_uu,
            crack_depth_01: gb.crack_depth_01,
            uplift_01: gb.uplift_01,
            ground_glow_rgb: gb.ground_glow_rgb,
            ground_light_intensity: (gb.ground_light_intensity * STUDIO_LIGHT_SCALE).clamp(0.0, 2.8),
            light_radius_uu: gb.light_radius_uu,
            light_height_uu: gb.light_height_uu,
        },
        emitters: fx
            .emitters
            .into_iter()
            .map(|e| ArkEmitterCue {
                asset_path: e.asset_path.into(),
                local_offset_uu: e.local_offset_uu,
                scale: e.scale,
                rotation_yaw_deg: e.rotation_yaw_deg,
                spawn_once_id: e.spawn_once_id,
                active_01: e.active_01,
                tint_rgb: e.tint_rgb,
                duration_s: e.duration_s,
            })
            .collect(),
        sounds: fx
            .sounds
            .into_iter()
            .map(|s| ArkSoundCue {
                asset_path: s.asset_path.into(),
                trigger_id: s.trigger_id,
                local_offset_uu: s.local_offset_uu,
                volume: s.volume,
                pitch: s.pitch,
            })
            .collect(),
        dino_anim_cue: DinoAnimCue {
            phase,
            head_yaw: fx.dino_anim_cue.head_yaw,
            head_pitch: fx.dino_anim_cue.head_pitch,
            jaw_open: fx.dino_anim_cue.jaw_open,
            hop_cm: fx.dino_anim_cue.hop_cm,
            wing_spread: fx.dino_anim_cue.wing_spread,
            wing_flap: fx.dino_anim_cue.wing_flap,
            tail_wag: fx.dino_anim_cue.tail_wag,
            reaction_anim_hint: fx.dino_anim_cue.reaction_anim_hint.unwrap_or("").into(),
        },
        reaction_blend_01: fx.discover.climax_pulse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dodo_discover_reveals_carved_rune_progressively_and_triggers_startle() {
        let cfg = StudioConfig::default();
        let early = eval_dodo_discover(&cfg, 0.08, 0.48);
        let mid = eval_dodo_discover(&cfg, 0.35, 2.1);
        let peak = eval_dodo_discover(&cfg, 0.79, 4.74);
        let end = eval_dodo_discover(&cfg, 0.98, 5.88);
        assert!(early.rune_build.scorch_alpha > 0.0);
        assert!(mid.rune_build.outer_ring_draw > early.rune_build.outer_ring_draw);
        assert!(peak.rune_build.crown_blades_draw > mid.rune_build.crown_blades_draw);
        assert!(peak.reaction_blend_01 > 0.5);
        assert!(peak.dino_anim_cue.hop_cm > 5.0);
        assert!(peak.dino_anim_cue.reaction_anim_hint.contains("dodo-startled"));
        assert!(peak.emitters.iter().all(|e| e.asset_path.starts_with("/Game/PrimalEarth/")));
        assert!(peak.sounds.iter().any(|s| s.asset_path.contains("startle")));
        assert!(end.rune_build.emblem_reveal > 0.99);
    }

    #[test]
    fn shiny_activates_crystal_shards() {
        let mut cfg = StudioConfig::default();
        assert_eq!(eval_dodo_discover(&cfg, 0.6, 3.6).rune_build.shiny_shards_alpha, 0.0);
        cfg.shiny = true;
        assert!(eval_dodo_discover(&cfg, 0.6, 3.6).rune_build.shiny_shards_alpha > 0.9);
    }
}
