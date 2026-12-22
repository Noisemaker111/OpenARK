//! Species-adaptive Discover Scene Director:
//! - Hand-tuned signature choreography for iconic species (Rex, Dodo, Argentavis, plus 13 others).
//! - Automatic trait-driven generator covering EVERY vanilla, DLC, variant, and unseen modded dino
//!   based on inferred size class, locomotion, temperament, variant, and live radius.
//! - Hard-bounded **safe-in-world camera offsets**: player keeps seeing threats in peripheral vision,
//!   never locked in place, and walking away / taking damage breaks out cleanly in <= 180 ms.

use crate::math::{Quat, Transform, Vec3, smootherstep, smoothstep};
use crate::skeleton::{RigKind, Skeleton, SurvivorRig, apply_body_attitude, solve_arm_ik};
use crate::hand_grammar::{ArmIkTargetHelper, finger_helper_pose};
use ark_contracts::dino_motion::{CastShowEvent, DinoVariant};

/// Safe-in-world camera limits (hard invariants checked in tests!).
pub const MAX_CAM_YAW_DEG: f32 = 14.0;
pub const MAX_CAM_PITCH_DEG: f32 = 8.0;
pub const MAX_CAM_FOV_DELTA_DEG: f32 = 6.0;
pub const MAX_CAM_OFFSET_UU: f32 = 110.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocomotionKind {
    Biped,
    Quadruped,
    Flyer,
    Swimmer,
    Climber,
    Serpent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Temperament {
    Apex,
    Predator,
    Herbivore,
    Whimsical,
    Majestic,
    Titan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeClass {
    Tiny,
    Small,
    Medium,
    Large,
    Colossal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneAct {
    Notice,
    Study,
    Resonance,
    Climax,
    Seal,
}

/// Complete mood, animation, and audio blueprint for discovering one species.
#[derive(Clone, Debug)]
pub struct SpeciesProfile {
    pub species_key: &'static str,
    pub display_name: String,
    pub is_handcrafted: bool,
    pub locomotion: LocomotionKind,
    pub temperament: Temperament,
    pub size: SizeClass,
    pub climax_title: &'static str,
    /// Accent color RGB `(0..1)` for arcane tether, motes, and shockwave (NO ground rune here!).
    pub accent_rgb: [f32; 3],
    /// Recommended real ARK `USoundCue` path for the signature climax vocalization (if known).
    pub climax_sound_cue: Option<&'static str>,
    /// Secondary sound cue (e.g. wing takeoff foley for flyers or foot stomp for titans).
    pub foley_sound_cue: Option<&'static str>,
    /// Relative climax intensity (`0.3..=1.6`) controlling tremor & tether burst scale.
    pub energy: f32,
    /// Musical root frequency (Hz) giving every species' discovery score its own voice!
    pub music_root_hz: f32,
}

impl SpeciesProfile {
    /// Resolves a rich `SpeciesProfile` for ANY vanilla, variant, or unseen modded dino class!
    pub fn infer(dino_class: &str, radius_uu: f32, variant: DinoVariant) -> Self {
        let low = dino_class.to_ascii_lowercase();
        let mut prof = if low.contains("rex_character") || low.contains("bionicrex") || low.contains("tekrex") || low.ends_with("rex") {
            Self {
                species_key: "rex",
                display_name: "Tyrannosaurus Rex".into(),
                is_handcrafted: true,
                locomotion: LocomotionKind::Biped,
                temperament: Temperament::Apex,
                size: SizeClass::Large,
                climax_title: "Earth-Shaking Roar",
                accent_rgb: [1.0, 0.44, 0.14],
                climax_sound_cue: Some("/Game/PrimalEarth/Dinos/Rex/Sounds/Rex_Roar_Cue.Rex_Roar_Cue"),
                foley_sound_cue: Some("/Game/PrimalEarth/Dinos/Rex/Sounds/Rex_Attack_Cue.Rex_Attack_Cue"),
                energy: 1.45,
                music_root_hz: 65.41, // C2 — primal chest-rattling brass!
            }
        } else if low.contains("dodo") {
            Self {
                species_key: "dodo",
                display_name: "Dodo".into(),
                is_handcrafted: true,
                locomotion: LocomotionKind::Biped,
                temperament: Temperament::Whimsical,
                size: SizeClass::Tiny,
                climax_title: "Startled Feather Hop",
                accent_rgb: [1.0, 0.86, 0.36],
                climax_sound_cue: Some("/Game/PrimalEarth/Sound/SFX/Dinos/Dodo/PW_dodo_voc_attack_Cue.PW_dodo_voc_attack_Cue"),
                foley_sound_cue: Some("/Game/PrimalEarth/Sound/SFX/Dinos/Dodo/Dodo_Idle_Temp_Cue.Dodo_Idle_Temp_Cue"),
                energy: 0.55,
                music_root_hz: 261.63, // C4 — bright playful pluck!
            }
        } else if low.contains("argent") {
            Self {
                species_key: "argentavis",
                display_name: "Argentavis".into(),
                is_handcrafted: true,
                locomotion: LocomotionKind::Flyer,
                temperament: Temperament::Majestic,
                size: SizeClass::Medium,
                climax_title: "Soaring Wingbeat & Screech",
                accent_rgb: [0.68, 0.88, 1.0],
                climax_sound_cue: Some("/Game/PrimalEarth/Dinos/Argentavis/Sounds/Argentavis_Takeoff_Cue.Argentavis_Takeoff_Cue"),
                foley_sound_cue: Some("/Game/PrimalEarth/Dinos/Argentavis/Sounds/Argentavis_Fly_Cue.Argentavis_Fly_Cue"),
                energy: 1.15,
                music_root_hz: 196.00, // G3 — soaring open sky fifths!
            }
        } else if low.contains("gigant") || low.contains("carchar") {
            Self {
                species_key: "titan_theropod",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Biped,
                temperament: Temperament::Titan,
                size: SizeClass::Colossal,
                climax_title: "Colossal Apex Bellow",
                accent_rgb: [0.98, 0.20, 0.20],
                climax_sound_cue: Some("/Game/PrimalEarth/Dinos/Giganotosaurus/Sounds/Gigant_Roar_Cue.Gigant_Roar_Cue"),
                foley_sound_cue: None,
                energy: 1.60,
                music_root_hz: 55.00,
            }
        } else if low.contains("wyvern") || low.contains("griffin") || low.contains("phoenix") || low.contains("desmodus") {
            Self {
                species_key: "mythic_flyer",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Flyer,
                temperament: Temperament::Apex,
                size: SizeClass::Large,
                climax_title: "Mythic Aerial Flare",
                accent_rgb: [0.95, 0.56, 0.22],
                climax_sound_cue: None,
                foley_sound_cue: None,
                energy: 1.35,
                music_root_hz: 146.83,
            }
        } else if low.contains("ptera") || low.contains("tapejara") || low.contains("quetz") || low.contains("snowowl") {
            Self {
                species_key: "agile_flyer",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Flyer,
                temperament: Temperament::Majestic,
                size: SizeClass::Small,
                climax_title: "Rising Updraft Swoop",
                accent_rgb: [0.55, 0.90, 0.98],
                climax_sound_cue: None,
                foley_sound_cue: None,
                energy: 0.95,
                music_root_hz: 220.00,
            }
        } else if low.contains("megalodon") || low.contains("mosasaur") || low.contains("tuso") || low.contains("plesio") || low.contains("basilo") {
            Self {
                species_key: "deep_swimmer",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Swimmer,
                temperament: Temperament::Apex,
                size: SizeClass::Large,
                climax_title: "Breaching Vortex Surge",
                accent_rgb: [0.18, 0.72, 1.0],
                climax_sound_cue: None,
                foley_sound_cue: None,
                energy: 1.22,
                music_root_hz: 82.41,
            }
        } else if low.contains("rockdrake") || low.contains("thyla") || low.contains("deinonych") || low.contains("raptor") {
            Self {
                species_key: "pack_hunter",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Climber,
                temperament: Temperament::Predator,
                size: SizeClass::Small,
                climax_title: "Predator Coil & Pounce-Call",
                accent_rgb: [0.85, 0.36, 0.95],
                climax_sound_cue: None,
                foley_sound_cue: None,
                energy: 1.05,
                music_root_hz: 164.81,
            }
        } else if low.contains("bronto") || low.contains("titano") || low.contains("diplod") || low.contains("amarga") {
            Self {
                species_key: "sauropod",
                display_name: clean_species_label(dino_class),
                is_handcrafted: true,
                locomotion: LocomotionKind::Quadruped,
                temperament: Temperament::Titan,
                size: SizeClass::Colossal,
                climax_title: "Monumental Horizon Call",
                accent_rgb: [0.56, 0.92, 0.45],
                climax_sound_cue: None,
                foley_sound_cue: None,
                energy: 1.40,
                music_root_hz: 73.42,
            }
        } else {
            // Automatic trait-driven generator for EVERY unseen vanilla or modded species!
            Self::generate_generic(dino_class, &low, radius_uu)
        };

        // Apply variant flavor tint & energy boost cleanly across vanilla & modded species!
        match variant {
            DinoVariant::Tek => {
                prof.accent_rgb = [0.22, 0.85, 1.0];
                prof.energy *= 1.08;
            }
            DinoVariant::Aberrant => {
                prof.accent_rgb = [0.68, 0.25, 1.0];
            }
            DinoVariant::Alpha => {
                prof.accent_rgb = [1.0, 0.16, 0.16];
                prof.energy = (prof.energy * 1.2).min(1.65);
            }
            DinoVariant::Corrupted => {
                prof.accent_rgb = [0.78, 0.18, 0.88];
                prof.energy *= 1.12;
            }
            DinoVariant::Skeletal => {
                prof.accent_rgb = [0.92, 0.90, 0.82];
            }
            DinoVariant::X | DinoVariant::R => {
                prof.accent_rgb = [
                    (prof.accent_rgb[0] * 0.7 + 0.30).min(1.0),
                    (prof.accent_rgb[1] * 0.75 + 0.15).min(1.0),
                    (prof.accent_rgb[2] * 0.85).min(1.0),
                ];
            }
            DinoVariant::Normal => {}
        }
        prof
    }

    fn generate_generic(raw_class: &str, low: &str, radius_uu: f32) -> Self {
        let locomotion = if ["wing", "bird", "bat", "moth", "hawk", "owl", "eagle", "drake", "dragon", "fly", "pelag", "dimorph", "vulture", "sinomacrops"]
            .iter().any(|k| low.contains(k))
        {
            LocomotionKind::Flyer
        } else if ["shark", "fish", "whale", "dolphin", "squid", "eel", "ray", "turtle", "crab", "angler", "coel", "sarco", "bary", "ichthy"]
            .iter().any(|k| low.contains(k))
        {
            LocomotionKind::Swimmer
        } else if ["boa", "snake", "basilisk", "worm", "leech"].iter().any(|k| low.contains(k)) {
            LocomotionKind::Serpent
        } else if ["spino", "carno", "allo", "yuty", "theri", "kanga", "jerboa", "compy", "penguin", "otter", "monkey", "gorilla", "bigfoot", "shadowmane"]
            .iter().any(|k| low.contains(k))
        {
            LocomotionKind::Biped
        } else {
            LocomotionKind::Quadruped
        };

        let size = if radius_uu > 0.0 {
            match radius_uu {
                r if r < 60.0 => SizeClass::Tiny,
                r if r < 120.0 => SizeClass::Small,
                r if r < 240.0 => SizeClass::Medium,
                r if r < 420.0 => SizeClass::Large,
                _ => SizeClass::Colossal,
            }
        } else if ["comp", "jerb", "otter", "micror", "glowtail", "bulb", "shine", "pegomast", "mesopith", "ant", "bee", "trilo"]
            .iter().any(|k| low.contains(k))
        {
            SizeClass::Tiny
        } else if ["trike", "stego", "ankyl", "carno", "mammoth", "paracer", "spino", "yuty", "theri", "reaper"]
            .iter().any(|k| low.contains(k))
        {
            SizeClass::Large
        } else if ["titan", "astros", "golem", "garg", "boss", "hydra", "leviathan"].iter().any(|k| low.contains(k)) {
            SizeClass::Colossal
        } else {
            SizeClass::Medium
        };

        let temperament = if ["reaper", "spino", "carno", "allo", "yuty", "sab", "wolf", "hyena", "kapro", "sarco", "pred", "blood", "fang"]
            .iter().any(|k| low.contains(k))
        {
            Temperament::Predator
        } else if size == SizeClass::Tiny {
            Temperament::Whimsical
        } else if size == SizeClass::Colossal {
            Temperament::Titan
        } else if locomotion == LocomotionKind::Flyer {
            Temperament::Majestic
        } else {
            Temperament::Herbivore
        };

        let (accent_rgb, climax_title, music_root_hz, energy) = match (locomotion, temperament) {
            (LocomotionKind::Flyer, _) => ([0.58, 0.85, 1.0], "Winged Resonance Call", 185.0, 1.08),
            (LocomotionKind::Swimmer, _) => ([0.20, 0.78, 0.96], "Tidal Surge Call", 98.0, 1.12),
            (_, Temperament::Apex | Temperament::Titan) => ([1.0, 0.42, 0.22], "Titan Awakening Roar", 69.3, 1.38),
            (_, Temperament::Predator) => ([0.95, 0.34, 0.42], "Fierce Challenge Cry", 110.0, 1.16),
            (_, Temperament::Whimsical) => ([0.98, 0.84, 0.40], "Curious Hop & Chirp", 246.9, 0.65),
            _ => ([0.62, 0.92, 0.54], "Steadfast Stomp & Call", 130.8, 0.92),
        };

        Self {
            species_key: "generic",
            display_name: clean_species_label(raw_class),
            is_handcrafted: false,
            locomotion,
            temperament,
            size,
            climax_title,
            accent_rgb,
            climax_sound_cue: None,
            foley_sound_cue: None,
            energy,
            music_root_hz,
        }
    }
}

fn clean_species_label(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw);
    let base = base.split('.').next().unwrap_or(base);
    let stripped = base
        .trim_end_matches("_C")
        .trim_end_matches("_Character_BP")
        .trim_end_matches("_Character_BP_AB")
        .trim_end_matches("_BP");
    let s = stripped.replace('_', " ");
    let s = s.trim();
    if s.is_empty() { "Unknown Creature".into() } else { s.into() }
}

/// Safe-in-world camera offset applied ONLY while discovering and NOT paused.
#[derive(Clone, Copy, Debug, Default)]
pub struct SafeCameraOffset {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub fov_delta_deg: f32,
    pub offset_local_uu: Vec3,
    /// Brief subtle impact shake amplitude (`0..=1.0`) during Rex roar / Titan stomp.
    pub shake_amp: f32,
}

impl SafeCameraOffset {
    pub fn clamp_safe(self) -> Self {
        let len = self.offset_local_uu.len();
        let off = if len > MAX_CAM_OFFSET_UU {
            self.offset_local_uu * (MAX_CAM_OFFSET_UU / len)
        } else {
            self.offset_local_uu
        };
        Self {
            yaw_deg: self.yaw_deg.clamp(-MAX_CAM_YAW_DEG, MAX_CAM_YAW_DEG),
            pitch_deg: self.pitch_deg.clamp(-MAX_CAM_PITCH_DEG, MAX_CAM_PITCH_DEG),
            fov_delta_deg: self.fov_delta_deg.clamp(-MAX_CAM_FOV_DELTA_DEG, MAX_CAM_FOV_DELTA_DEG),
            offset_local_uu: off,
            shake_amp: self.shake_amp.clamp(0.0, 1.0),
        }
    }
}

/// One sampled frame of a species Discover scene (`p in 0..=1`).
#[derive(Clone, Debug)]
pub struct DiscoverFrame {
    pub act: SceneAct,
    pub progress: f32,
    pub tether_strength: f32,
    pub resonance_glow: f32,
    pub climax_pulse: f32,
    pub seal_burst: f32,
    pub shockwave_t: f32,
    pub camera: SafeCameraOffset,
    pub dino_jaw_open: f32,
    pub dino_head_pitch: f32,
    pub dino_head_yaw: f32,
    pub dino_body_pitch: f32,
    pub dino_wing_spread: f32,
    pub dino_wing_flap: f32,
    pub dino_hop_cm: f32,
    pub dino_tail_wag: f32,
    pub feather_burst: f32,
}

pub fn scene_act(p: f32) -> SceneAct {
    if p < 0.15 {
        SceneAct::Notice
    } else if p < 0.42 {
        SceneAct::Study
    } else if p < 0.70 {
        SceneAct::Resonance
    } else if p < 0.88 {
        SceneAct::Climax
    } else {
        SceneAct::Seal
    }
}

/// Evaluates the 5-act emotional beat sheet for any species at normalized progress `p in 0..=1`.
pub fn sample_discover_frame(prof: &SpeciesProfile, ev: &CastShowEvent, p: f32) -> DiscoverFrame {
    let p = p.clamp(0.0, 1.0);
    let act = scene_act(p);
    let stage = ev.clamped_stage() as f32;
    let stage_scale = 0.82 + (stage - 1.0) * 0.085 + if ev.is_shiny { 0.12 } else { 0.0 };

    let tether_strength = smootherstep(p / 0.14) * smootherstep((1.0 - p) / 0.10);
    let resonance_glow = smootherstep((p - 0.18) / 0.48) * smootherstep((1.0 - p) / 0.14) * stage_scale;
    let climax_t = ((p - 0.70) / 0.18).clamp(0.0, 1.0);
    let climax_pulse = if p >= 0.70 && p <= 0.88 {
        (climax_t * core::f32::consts::PI).sin().powf(0.75)
    } else {
        0.0
    };
    let shockwave_t = if p >= 0.72 { ((p - 0.72) / 0.20).clamp(0.0, 1.0) } else { 0.0 };
    let seal_burst = if p >= 0.87 { (-(p - 0.91).powi(2) / 0.0018).exp() } else { 0.0 };

    // Species-specific dinosaur performance!
    let (mut jaw, mut hpitch, mut hyaw, mut bpitch, mut wspread, mut wflap, mut hop, mut tail, mut feather) =
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);

    match prof.species_key {
        "rex" | "titan_theropod" => {
            // Alive from second 0: heavy stalking breath, side-to-side sniff scan, jaw snap -> inhale crouch -> roar!
            let breath = (p * core::f32::consts::TAU * 3.0).sin();
            if p < 0.42 {
                let u = smoothstep(p / 0.42);
                bpitch = 0.08 * u + breath * 0.045;
                hyaw = (p * core::f32::consts::TAU * 1.4).sin() * 0.46;
                hpitch = 0.14 * u + breath * 0.05;
                jaw = 0.10 + 0.14 * (p * 18.0).sin().max(0.0);
                tail = (p * core::f32::consts::TAU * 2.0).sin() * 0.34;
            } else if p < 0.70 {
                let u = smoothstep((p - 0.42) / 0.28);
                bpitch = 0.08 + 0.16 * u + breath * 0.035; // deep coiled lunge/inhale crouch
                hpitch = 0.14 + 0.16 * u;
                hyaw = (p * 16.0).sin() * 0.22 * (1.0 - u * 0.5);
                jaw = 0.12 + 0.28 * u;
                tail = (p * 22.0).sin() * (0.30 + 0.22 * u);
            } else if p < 0.88 {
                let roar = climax_pulse;
                bpitch = 0.24 * (1.0 - roar) - 0.26 * roar; // explodes up out of crouch!
                hpitch = 0.30 * (1.0 - roar) - 0.48 * roar; // skyward roar!
                jaw = 0.90 * roar + 0.22 * (1.0 - roar);
                hyaw = ((p - 0.70) * 34.0).sin() * 0.16 * roar;
                tail = ((p - 0.70) * 26.0).sin() * 0.52 * roar;
            } else {
                let u = smoothstep((p - 0.88) / 0.12);
                bpitch = breath * 0.04;
                hpitch = 0.16 * (1.0 - u) * 0.6;
                jaw = 0.18 * (1.0 - u);
                tail = (p * 10.0).sin() * 0.16 * (1.0 - u);
            }
        }
        "dodo" => {
            // Comedic curious head-tilt -> nervous shuffle -> STARTLED HOP & FLUTTER -> proud puff!
            if p < 0.42 {
                hyaw = (p * 22.0).sin() * 0.46;
                hpitch = (p * 28.0).sin() * 0.22;
                bpitch = (p * 14.0).sin() * 0.08;
                wflap = (p * 12.0).sin().abs() * 0.18;
                tail = (p * 20.0).sin() * 0.28;
            } else if p < 0.70 {
                let u = (p - 0.42) / 0.28;
                hyaw = (p * 28.0).sin() * 0.45;
                bpitch = -0.12 * (u * 12.0).sin();
                wspread = 0.42 * u;
                wflap = (p * 32.0).sin() * 0.36 * u;
                hop = (u * core::f32::consts::PI * 2.0).sin().abs() * 8.0;
            } else if p < 0.88 {
                let b = climax_pulse;
                hop = (climax_t * core::f32::consts::PI * 3.0).sin().abs() * 34.0 * b;
                wspread = 0.90 * b;
                wflap = (climax_t * core::f32::consts::TAU * 6.0).sin() * 0.85 * b;
                jaw = 0.74 * (climax_t * core::f32::consts::TAU * 2.0).sin().abs() * b;
                hpitch = -0.32 * b;
                hyaw = (climax_t * 36.0).sin() * 0.36 * b;
                feather = b;
            } else {
                // Proud little puff-out settle!
                let u = 1.0 - smoothstep((p - 0.88) / 0.12);
                bpitch = -0.16 * u;
                hpitch = -0.18 * u;
                tail = (p * 24.0).sin() * 0.15 * u;
            }
        }
        "argentavis" | "mythic_flyer" | "agile_flyer" => {
            // Alive head scan + wing ruffles -> coiled squat -> SMOOTH launch arc & wide continuous flaps -> glide landing!
            let ruffle = (p * core::f32::consts::TAU * 3.5).sin();
            if p < 0.42 {
                hyaw = (p * 14.0).sin() * 0.44;
                hpitch = -0.06 * smoothstep(p / 0.4) + ruffle * 0.05;
                bpitch = ruffle * 0.03;
                wspread = 0.22 + 0.12 * ruffle.abs();
                wflap = -0.18 + ruffle * 0.14;
            } else if p < 0.68 {
                let u = smoothstep((p - 0.42) / 0.26);
                bpitch = 0.20 * u; // deep coiled crouch ready to launch
                hpitch = -0.12 * u;
                hyaw = (p * 15.0).sin() * 0.20;
                wspread = 0.28 + 0.72 * u;
                wflap = -0.35 * u + (p * 22.0).sin() * 0.22 * u;
                jaw = 0.14 * u;
            } else if p < 0.90 {
                // Smooth takeoff -> soaring apex -> glide descend (NO teleport pop or snap!)
                let fl = ((p - 0.68) / 0.22).clamp(0.0, 1.0);
                let lift_env = (fl * core::f32::consts::PI).sin().powf(0.65);
                hop = 128.0 * lift_env;
                wspread = 1.0;
                // Continuous wide sweeping wingbeats around negative-Y (spread-high!) center!
                wflap = -0.38 + (fl * core::f32::consts::TAU * 2.2).sin() * 0.62;
                bpitch = -0.24 * lift_env;
                hpitch = -0.34 * lift_env;
                jaw = 0.80 * climax_pulse;
                tail = -0.45 * lift_env;
                feather = 0.95 * lift_env;
            } else {
                let u = smoothstep((p - 0.90) / 0.10);
                hop = 0.0;
                bpitch = 0.06 * (1.0 - u);
                wspread = 1.0 - u * 0.85;
                wflap = -0.25 * (1.0 - u);
            }
        }
        _ => {
            // Generic adaptive creature beat sheet driven by locomotion & temperament!
            let e = prof.energy.clamp(0.4, 1.5);
            if p < 0.42 {
                hyaw = (p * 11.0).sin() * 0.24;
                tail = (p * 10.0).sin() * 0.18;
            } else if p < 0.70 {
                let u = smoothstep((p - 0.42) / 0.28);
                bpitch = 0.10 * u;
                wspread = if prof.locomotion == LocomotionKind::Flyer { 0.7 * u } else { 0.0 };
                tail = (p * 16.0).sin() * 0.28 * u;
            } else if p < 0.88 {
                let b = climax_pulse;
                jaw = 0.68 * b;
                hpitch = -0.32 * e.min(1.1) * b;
                bpitch = -0.15 * e.min(1.1) * b;
                if prof.locomotion == LocomotionKind::Flyer {
                    wspread = 0.95 * b;
                    wflap = (climax_t * core::f32::consts::TAU * 3.0).sin() * 0.8 * b;
                    hop = 42.0 * b;
                } else if prof.size == SizeClass::Tiny {
                    hop = (climax_t * core::f32::consts::PI * 2.0).sin().abs() * 18.0 * b;
                }
                tail = (climax_t * 24.0).sin() * 0.42 * b;
            }
        }
    }

    // Safe-in-world camera framing (strictly bounded! Keeps threats in peripheral view!).
    let cam_env = smootherstep(p / 0.18) * smootherstep((1.0 - p) / 0.16);
    let cam_size_pull = match prof.size {
        SizeClass::Tiny => 28.0,
        SizeClass::Small => 45.0,
        SizeClass::Medium => 68.0,
        SizeClass::Large => 90.0,
        SizeClass::Colossal => 108.0,
    };
    let cam = SafeCameraOffset {
        yaw_deg: (p * core::f32::consts::PI * 1.4).sin() * 7.5 * cam_env,
        pitch_deg: match prof.size {
            SizeClass::Tiny => -4.5 * cam_env,
            SizeClass::Large | SizeClass::Colossal => 5.5 * cam_env * (0.6 + 0.4 * climax_pulse),
            _ => 2.5 * cam_env,
        },
        fov_delta_deg: (3.2 * cam_env + 2.4 * climax_pulse).min(MAX_CAM_FOV_DELTA_DEG),
        offset_local_uu: Vec3::new(
            (p * core::f32::consts::TAU).sin() * 24.0 * cam_env,
            -cam_size_pull * (0.55 * cam_env + 0.45 * climax_pulse),
            (if prof.size == SizeClass::Tiny { -12.0 } else { 18.0 }) * cam_env,
        ),
        shake_amp: (climax_pulse * (prof.energy - 0.55).max(0.0) * 0.72).clamp(0.0, 1.0),
    }
    .clamp_safe();

    DiscoverFrame {
        act,
        progress: p,
        tether_strength,
        resonance_glow,
        climax_pulse,
        seal_burst,
        shockwave_t,
        camera: cam,
        dino_jaw_open: jaw,
        dino_head_pitch: hpitch,
        dino_head_yaw: hyaw,
        dino_body_pitch: bpitch,
        dino_wing_spread: wspread,
        dino_wing_flap: wflap,
        dino_hop_cm: hop,
        dino_tail_wag: tail,
        feather_burst: feather,
    }
}

/// Applies species-distinct survivor reaction poses during Discover:
/// - Rex / Titans: braces back crouching against the roar blast!
/// - Dodo / Tiny: kneels forward curiously at the bird's eye level!
/// - Argentavis / Flyers: leans back looking skyward shielding wing downwash!
pub fn apply_survivor_discover_pose(
    skel: &Skeleton,
    rig: &SurvivorRig,
    ref_cs: &[Transform],
    local_atoms: &mut [Transform],
    frame: &DiscoverFrame,
    prof: &SpeciesProfile,
    rig_kind: RigKind,
    time_s: f32,
) {
    let p = frame.progress;
    let w = (smootherstep(p / 0.12) * smootherstep((1.0 - p) / 0.10)).clamp(0.0, 1.0);
    let mut cs = Vec::with_capacity(skel.bones.len());
    skel.fill_space_bases(local_atoms, &mut cs);

    let sway = (time_s * 1.3).sin() * 0.06;
    let (drop, lean, twist, tilt, hpitch, mut l_pos, mut r_pos) = match prof.species_key {
        "rex" | "titan_theropod" => (
            // Brace-back recoil against roar shockwave!
            6.0 + 14.0 * frame.climax_pulse,
            0.06 - 0.34 * frame.climax_pulse,
            -0.22 * frame.climax_pulse + sway,
            -0.06 * frame.climax_pulse,
            -0.26 * (0.4 + 0.6 * frame.climax_pulse),
            Vec3::new(16.0, 26.0 - 8.0 * frame.climax_pulse, 124.0),
            Vec3::new(-18.0, 32.0 - 12.0 * frame.climax_pulse, 134.0 + 28.0 * frame.climax_pulse),
        ),
        "dodo" => (
            // Playful low crouch leaning down curiously toward the tiny Dodo!
            24.0 * (0.65 + 0.35 * (1.0 - frame.climax_pulse)),
            0.38 * (1.0 - 0.45 * frame.climax_pulse),
            0.12 + sway,
            0.08,
            0.32 * (1.0 - 0.6 * frame.climax_pulse),
            Vec3::new(20.0, 30.0, 114.0),
            Vec3::new(-24.0, 42.0, 96.0 + 18.0 * frame.climax_pulse),
        ),
        "argentavis" | "mythic_flyer" | "agile_flyer" => (
            // Wind-bracing heroic stance tracking the soaring bird skyward!
            8.0 * frame.climax_pulse,
            -0.18 * (0.4 + 0.6 * frame.climax_pulse),
            0.16 * (time_s * 0.8).sin(),
            0.08 * frame.climax_pulse,
            -0.46 * (0.35 + 0.65 * frame.climax_pulse),
            Vec3::new(18.0, 28.0, 132.0),
            Vec3::new(-28.0, 34.0, 152.0 + 34.0 * frame.climax_pulse),
        ),
        _ => (
            5.0 + 8.0 * frame.climax_pulse,
            0.12 - 0.20 * frame.climax_pulse,
            sway,
            0.03 * (time_s * 0.9).cos(),
            -0.18 * frame.climax_pulse,
            Vec3::new(19.0, 29.0, 129.0),
            Vec3::new(-24.0, 36.0 + frame.resonance_glow * 10.0, 138.0 + frame.climax_pulse * 18.0),
        ),
    };

    apply_body_attitude(skel, rig, local_atoms, &mut cs, drop, lean, twist, tilt, hpitch, 0.0, w);

    let mut l_pole = Vec3::new(46.0, -8.0, 114.0);
    let mut r_pole = Vec3::new(-46.0, -8.0, 118.0);
    if rig_kind == RigKind::FirstPerson {
        l_pos = Vec3::new(13.0, 30.0, -13.0 + frame.resonance_glow * 2.0);
        r_pos = Vec3::new(-12.0, 31.0, -10.0 + frame.climax_pulse * 4.0);
        l_pole = Vec3::new(28.0, 12.0, -24.0);
        r_pole = Vec3::new(-28.0, 12.0, -24.0);
    }

    let left_t = ArmIkTargetHelper::new(
        l_pos,
        l_pole,
        Vec3::new(-0.14, 0.94, 0.28),
        Vec3::new(-0.10, -0.18, 0.98),
        [0.42, 0.26, 0.28, 0.34, 0.42],
        0.08,
        w,
    );
    let r_curl = finger_helper_pose(frame.climax_pulse, frame.seal_burst);
    let right_t = ArmIkTargetHelper::new(
        r_pos,
        r_pole,
        Vec3::new(0.14, 0.90, 0.38),
        Vec3::new(0.28, 0.20, 0.94),
        r_curl,
        0.22,
        w,
    );
    solve_arm_ik(skel, &rig.left, local_atoms, &mut cs, &left_t, ref_cs);
    solve_arm_ik(skel, &rig.right, local_atoms, &mut cs, &right_t, ref_cs);
}

/// Applies procedural performance onto a real extracted dino skeleton (used by offline proof
/// renderer; in-game ARK plays the dino's own cooked animations alongside our scene cues!).
pub fn apply_discover_to_dino_skeleton(
    skel: &Skeleton,
    ref_cs: &[Transform],
    local_atoms: &mut [Transform],
    frame: &DiscoverFrame,
) {
    let mut cs = Vec::with_capacity(skel.bones.len());
    skel.fill_space_bases(local_atoms, &mut cs);
    let rot_bone = |name_part: &str, axis: Vec3, rad: f32, local: &mut [Transform], cs: &mut Vec<Transform>| {
        if rad.abs() < 1e-4 {
            return;
        }
        for (i, b) in skel.bones.iter().enumerate() {
            if b.name.to_ascii_lowercase().contains(name_part) {
                crate::skeleton::apply_cs_rotation(skel, local, cs, i, Quat::from_axis_angle(axis, rad), 1.0);
                break;
            }
        }
    };

    // Vertical hop/lift for Dodo jump & Argentavis hover!
    // Apply strictly in COMPONENT SPACE (`+Z` UP) using root bone's own rotation? No: bone 0
    // is already in component space! Wait: `local_atoms[0]` IS CS root transform, so adding
    // `(0, 0, hop)` shifts along world `+Z` UP (never forward along bone local Z!).
    // Wait: skinning transforms by `cs[i]`, so adding `(0, 0, hop)` to `cs[0]` in `fill_space_bases`
    // shifts ALL children straight up along world `+Z`!
    if frame.dino_hop_cm.abs() > 0.05 && skel.bones.len() > 1 {
        let root_i = 0;
        let t = local_atoms[root_i].translation();
        local_atoms[root_i].set_translation(Vec3::new(t.x, t.y, t.z + frame.dino_hop_cm));
        skel.fill_space_bases(local_atoms, &mut cs);
    }

    // Body pitch, neck/head, jaw, tail.
    let _ = ref_cs;
    rot_bone("cnt_spine_001", Vec3::X, -frame.dino_body_pitch, local_atoms, &mut cs);
    rot_bone("c_back1", Vec3::X, -frame.dino_body_pitch, local_atoms, &mut cs);
    rot_bone("c_spine_01", Vec3::X, -frame.dino_body_pitch, local_atoms, &mut cs);

    rot_bone("cnt_neck_002", Vec3::X, -frame.dino_head_pitch * 0.45, local_atoms, &mut cs);
    rot_bone("c_neck2", Vec3::X, -frame.dino_head_pitch * 0.45, local_atoms, &mut cs);

    rot_bone("cnt_head", Vec3::X, -frame.dino_head_pitch * 0.55, local_atoms, &mut cs);
    rot_bone("cnt_head", Vec3::Z, frame.dino_head_yaw, local_atoms, &mut cs);
    rot_bone("c_head", Vec3::X, -frame.dino_head_pitch * 0.55, local_atoms, &mut cs);
    rot_bone("c_head", Vec3::Z, frame.dino_head_yaw, local_atoms, &mut cs);

    // Open jaw cleanly downward (verified sign on Rex `cnt_jaw`: negative X drops jaw wide open!)
    rot_bone("cnt_jaw", Vec3::X, -frame.dino_jaw_open * 0.72, local_atoms, &mut cs);
    rot_bone("c_jaw", Vec3::X, -frame.dino_jaw_open * 0.65, local_atoms, &mut cs);

    // Organic S-curve tail whip (Rex!) & expressive tail pitch (Argentavis!)
    rot_bone("cnt_tail_000", Vec3::Z, frame.dino_tail_wag * 0.72, local_atoms, &mut cs);
    rot_bone("cnt_tail_002", Vec3::Z, -frame.dino_tail_wag * 0.85, local_atoms, &mut cs);
    rot_bone("cnt_tail_004", Vec3::Z, frame.dino_tail_wag * 0.95, local_atoms, &mut cs);
    rot_bone("c_tail1", Vec3::Z, frame.dino_tail_wag * 0.75, local_atoms, &mut cs);
    rot_bone("c_tail_01", Vec3::X, frame.dino_tail_wag * 0.45, local_atoms, &mut cs);

    // Subtle asymmetric leg tuck / dangling asymmetry on airborne Dodo hop!
    if frame.dino_hop_cm > 3.0 {
        rot_bone("l_leg", Vec3::X, 0.48 * frame.climax_pulse, local_atoms, &mut cs);
        rot_bone("r_leg", Vec3::X, -0.22 * frame.climax_pulse, local_atoms, &mut cs);
    }

    // Wing spread & flap for Argentavis (removed Dodo `backfeather1` Y-rot that drew a flat spike across chest!)
    if frame.dino_wing_spread > 0.01 || frame.dino_wing_flap.abs() > 0.01 {
        let up_l = (frame.dino_wing_spread * 0.28 + frame.dino_wing_flap * 0.65).clamp(-0.95, 0.75);
        let up_r = -up_l;
        rot_bone("l_wing_shoulder", Vec3::Y, up_l, local_atoms, &mut cs);
        rot_bone("r_wing_shoulder", Vec3::Y, up_r, local_atoms, &mut cs);
        rot_bone("l_wing_elbow1", Vec3::Z, -frame.dino_wing_spread * 0.48, local_atoms, &mut cs);
        rot_bone("r_wing_elbow1", Vec3::Z, frame.dino_wing_spread * 0.48, local_atoms, &mut cs);
        rot_bone("l_wing_elbow2", Vec3::Z, -frame.dino_wing_spread * 0.30, local_atoms, &mut cs);
        rot_bone("r_wing_elbow2", Vec3::Z, frame.dino_wing_spread * 0.30, local_atoms, &mut cs);
        rot_bone("l_headfeather1", Vec3::X, -frame.feather_burst * 0.35, local_atoms, &mut cs);
        rot_bone("r_headfeather1", Vec3::X, -frame.feather_burst * 0.35, local_atoms, &mut cs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::dino_motion::CastAction;

    #[test]
    fn rex_dodo_and_argentavis_have_distinct_moods_and_music() {
        let rex = SpeciesProfile::infer("Rex_Character_BP_C", 0.0, DinoVariant::Normal);
        let dodo = SpeciesProfile::infer("Dodo_Character_BP_C", 0.0, DinoVariant::Normal);
        let arg = SpeciesProfile::infer("Argent_Character_BP_C", 0.0, DinoVariant::Normal);
        assert_ne!(rex.temperament, dodo.temperament);
        assert_ne!(rex.locomotion, arg.locomotion);
        assert!(dodo.music_root_hz > rex.music_root_hz * 3.0);
        assert!(rex.climax_sound_cue.unwrap().contains("Rex_Roar"));
        assert!(dodo.climax_sound_cue.unwrap().contains("dodo"));
        assert!(arg.climax_sound_cue.unwrap().contains("Argentavis"));
    }

    #[test]
    fn unseen_modded_species_gets_rich_safe_scene() {
        let modded = SpeciesProfile::infer("/Game/Mods/SuperMod/CrystalSkyDrake_Character_BP_C", 290.0, DinoVariant::Tek);
        assert!(!modded.is_handcrafted);
        assert_eq!(modded.locomotion, LocomotionKind::Flyer);
        assert_eq!(modded.size, SizeClass::Large);
        let ev = CastShowEvent {
            show_id: 9,
            seed: 42,
            action: CastAction::DiscoverStart,
            caster_id: 1,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "/Game/Mods/SuperMod/CrystalSkyDrake_Character_BP_C".into(),
            dino_id: 12,
            dino_radius_uu: 290.0,
            variant: 1,
            level: 220,
            rune_stage: 4,
            is_shiny: true,
            book_tier: 3,
            target_pos: [600.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 320.0,
            duration_ms: 28_000,
            appear_ms: 0,
        };
        for i in 0..=20 {
            let f = sample_discover_frame(&modded, &ev, i as f32 / 20.0);
            assert!(f.camera.yaw_deg.abs() <= MAX_CAM_YAW_DEG + 1e-4);
            assert!(f.camera.pitch_deg.abs() <= MAX_CAM_PITCH_DEG + 1e-4);
            assert!(f.camera.fov_delta_deg.abs() <= MAX_CAM_FOV_DELTA_DEG + 1e-4);
            assert!(f.camera.offset_local_uu.len() <= MAX_CAM_OFFSET_UU + 1e-3);
        }
    }

    #[test]
    fn holdout_species_get_distinct_safe_scenes() {
        let trike = SpeciesProfile::infer("Trike_Character_BP_C", 0.0, DinoVariant::Normal);
        let ankylo = SpeciesProfile::infer("Ankylo_Character_BP_C", 0.0, DinoVariant::Normal);
        let spino = SpeciesProfile::infer("Spino_Character_BP_C", 0.0, DinoVariant::Normal);
        let modded = SpeciesProfile::infer("/Game/Mods/Abyss/VoidLeviathanShark_Character_BP_C", 520.0, DinoVariant::Aberrant);
        for p in [&trike, &ankylo, &spino, &modded] {
            assert!(!p.is_handcrafted, "{} should exercise generic generator", p.display_name);
        }
        assert_eq!(spino.locomotion, LocomotionKind::Biped);
        assert_eq!(spino.temperament, Temperament::Predator);
        assert_eq!(trike.locomotion, LocomotionKind::Quadruped);
        assert_eq!(ankylo.temperament, Temperament::Herbivore);
        assert_eq!(modded.locomotion, LocomotionKind::Swimmer);
        assert_eq!(modded.size, SizeClass::Colossal);
        assert_ne!(spino.music_root_hz, trike.music_root_hz);
        assert_ne!(modded.music_root_hz, spino.music_root_hz);
        for prof in [&trike, &ankylo, &spino, &modded] {
            let ev = CastShowEvent {
                show_id: 1,
                seed: 7,
                action: CastAction::DiscoverStart,
                caster_id: 1,
                caster_pos: [0.0; 3],
                caster_yaw_deg: 0.0,
                is_local_player: true,
                dino_class: prof.display_name.clone(),
                dino_id: 2,
                dino_radius_uu: 0.0,
                variant: 0,
                level: 100,
                rune_stage: 3,
                is_shiny: false,
                book_tier: 1,
                target_pos: [400.0, 0.0, 0.0],
                target_normal: [0.0, 0.0, 1.0],
                radius_uu: 220.0,
                duration_ms: 20_000,
                appear_ms: 0,
            };
            for i in 0..=20 {
                let f = sample_discover_frame(prof, &ev, i as f32 / 20.0);
                assert!(f.camera.yaw_deg.abs() <= MAX_CAM_YAW_DEG + 1e-4);
                assert!(f.camera.pitch_deg.abs() <= MAX_CAM_PITCH_DEG + 1e-4);
                assert!(f.camera.fov_delta_deg.abs() <= MAX_CAM_FOV_DELTA_DEG + 1e-4);
                assert!(f.camera.offset_local_uu.len() <= MAX_CAM_OFFSET_UU + 1e-3);
            }
        }
    }
}
