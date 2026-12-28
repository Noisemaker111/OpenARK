//! Shared interface between Dino Books (ask 95: book rules, server, runes) and
//! Dino Books motion (ask 114: hands, body, discover scenes, camera, sound).
//!
//! Effects default on (`DinoMotionSettings::default().enabled == true`, Jon Ask 124).
//! Zero cost when no show is active (single atomic check on client).

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Milliseconds from `CastAction::Deploy` show start when the server should spawn the live dino.
/// Timed right at the expansive energy release snap so the creature bursts out in sync with the hand!
pub const DEPLOY_APPEAR_MS: u32 = 820;

/// Milliseconds from `CastAction::Reclaim` show start when the server should remove the live dino.
/// Timed right as the hand curls closed around the tether and pulls it back into the book!
pub const RECLAIM_VANISH_MS: u32 = 760;

/// Minimum and maximum duration for a first-time species discovery scene (2 s .. 12 s).
pub const DISCOVER_MIN_MS: u32 = 2_000;
pub const DISCOVER_MAX_MS: u32 = 12_000;

/// What kind of show the motion engine should play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CastAction {
    /// A ping with a book in hand learning a dino: brief, on the dino alone.
    Scan,
    /// Outward summon from book onto target rune (`appear_ms` = `DEPLOY_APPEAR_MS`).
    #[default]
    Deploy,
    /// Inward pull from live dino back into book (`appear_ms` = `RECLAIM_VANISH_MS`).
    Reclaim,
    /// First-time species discovery sequence (`2_000..=12_000 ms`, pausable/cancellable).
    DiscoverStart,
    /// Discovery finished cleanly — play final seal burst and return camera smoothly.
    DiscoverComplete,
    /// Immediate clean cancellation reusing `show_id` (player broke out, walked off, or hit).
    Cancel,
}

/// Creature variant codes agreed with ask 95 (`0..=7`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(u8)]
pub enum DinoVariant {
    #[default]
    Normal = 0,
    Tek = 1,
    Aberrant = 2,
    X = 3,
    R = 4,
    Alpha = 5,
    Corrupted = 6,
    Skeletal = 7,
}

impl DinoVariant {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Tek,
            2 => Self::Aberrant,
            3 => Self::X,
            4 => Self::R,
            5 => Self::Alpha,
            6 => Self::Corrupted,
            7 => Self::Skeletal,
            _ => Self::Normal,
        }
    }

    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Tek => "Tek",
            Self::Aberrant => "Aberrant",
            Self::X => "X",
            Self::R => "R",
            Self::Alpha => "Alpha",
            Self::Corrupted => "Corrupted",
            Self::Skeletal => "Skeletal",
        }
    }
}

/// Single event packet sent from ask 95 (server -> nearby clients) to trigger a motion show.
/// Deterministic on `seed` so every player watching sees the exact same hand choreography.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CastShowEvent {
    pub show_id: u64,
    /// Deterministic seed so every nearby client plays the exact same procedural hand cast.
    pub seed: u64,
    pub action: CastAction,
    /// Player/actor id (`0` = local player fallback).
    pub caster_id: u64,
    pub caster_pos: [f32; 3],
    pub caster_yaw_deg: f32,
    pub is_local_player: bool,
    /// Blueprint class name or full path (e.g. `"Rex_Character_BP_C"` or any modded BP class).
    pub dino_class: String,
    /// Optional live world actor id for reclaim/discover.
    pub dino_id: u64,
    /// Optional creature capsule/bounding radius in UU (`0.0` = derive from species).
    pub dino_radius_uu: f32,
    /// `0=normal 1=tek 2=aberrant 3=x 4=r 5=alpha 6=corrupted 7=skeletal`.
    pub variant: u8,
    pub level: u16,
    /// Ground rune stage (`1..=5`), drives animation grandness and audio richness.
    pub rune_stage: u8,
    /// Whether the dino is shiny (adds celestial flourish, shimmer chord, and gaze lift).
    pub is_shiny: bool,
    /// `1=metal 2=fabricator/electronic 3=tek`.
    pub book_tier: u8,
    pub target_pos: [f32; 3],
    pub target_normal: [f32; 3],
    pub radius_uu: f32,
    /// Show duration in milliseconds (`2_000..=12_000` for discover, `~1200..2600` deploy/reclaim).
    pub duration_ms: u32,
    /// Offset from show start when the server spawns (`Deploy`) or removes (`Reclaim`) the dino.
    pub appear_ms: u32,
}

impl CastShowEvent {
    pub fn variant_enum(&self) -> DinoVariant {
        DinoVariant::from_u8(self.variant)
    }

    pub fn clamped_stage(&self) -> u8 {
        self.rune_stage.clamp(1, 5)
    }

    pub fn clamped_tier(&self) -> u8 {
        self.book_tier.clamp(1, 3)
    }

    pub fn effective_appear_ms(&self) -> u32 {
        if self.appear_ms > 0 {
            return self.appear_ms;
        }
        match self.action {
            CastAction::Deploy => DEPLOY_APPEAR_MS,
            CastAction::Reclaim => RECLAIM_VANISH_MS,
            _ => 0,
        }
    }
}

/// Live settings for Dino Books motion (`dino-motion.json` / client config).
/// Effects default on (`enabled: true`, Jon Ask 124); runtime still stays idle until Dino Books activates a show.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct DinoMotionSettings {
    pub enabled: bool,
    pub audio_enabled: bool,
    pub audio_volume: f32,
    pub camera_motion_enabled: bool,
    /// Scales safe discover camera drift (`0.0..=1.0`, hard-capped to preserve situational awareness).
    pub camera_intensity: f32,
    pub max_concurrent_shows: usize,
    /// Use real ARK species sound cues via `PlaySoundAtLocation` alongside procedural magic audio.
    pub play_species_cues: bool,
}

impl Default for DinoMotionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            audio_enabled: true,
            audio_volume: 0.85,
            camera_motion_enabled: true,
            camera_intensity: 0.85,
            max_concurrent_shows: 8,
            play_species_cues: true,
        }
    }
}

/// Converts a dino level into its default rune stage (`1..=5`) when only level is known.
pub fn rune_stage_for_level(level: u16) -> u8 {
    match level {
        0..=49 => 1,
        50..=119 => 2,
        120..=189 => 3,
        190..=279 => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_enable_effects_and_preserve_constants() {
        let cfg = DinoMotionSettings::default();
        assert!(cfg.enabled, "dino motion effects default on per Ask 124");
        assert!(DEPLOY_APPEAR_MS >= 400 && DEPLOY_APPEAR_MS <= 2000);
        assert!(RECLAIM_VANISH_MS >= 400 && RECLAIM_VANISH_MS <= 2000);
        assert_eq!(DinoVariant::from_u8(6), DinoVariant::Corrupted);
        assert_eq!(DinoVariant::from_u8(7), DinoVariant::Skeletal);
    }

    #[test]
    fn round_trips_event_clamping() {
        let ev = CastShowEvent {
            show_id: 42,
            seed: 99,
            action: CastAction::Deploy,
            caster_id: 1,
            caster_pos: [0.0, 0.0, 0.0],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "Rex_Character_BP_C".into(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: 1,
            level: 250,
            rune_stage: 9,
            is_shiny: true,
            book_tier: 3,
            target_pos: [400.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 300.0,
            duration_ms: 1900,
            appear_ms: 0,
        };
        assert_eq!(ev.variant_enum(), DinoVariant::Tek);
        assert_eq!(ev.clamped_stage(), 5);
        assert_eq!(ev.clamped_tier(), 3);
        assert_eq!(ev.effective_appear_ms(), DEPLOY_APPEAR_MS);
    }
}
