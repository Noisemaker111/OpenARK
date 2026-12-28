//! Dino Books motion engine (ask 114):
//! - Compositional procedural hand/body/finger casting (`hand_grammar`: 144+ curated non-copy casts
//!   over 54,000 combinations, smooth in 1st & 3rd person, deterministic by seed for all viewers).
//! - Analytical 2-bone arm IK + twist bones + anatomical finger rigging for real ARK survivor rigs.
//! - Species-adaptive 5-act Discover Scene Director (`discover`) with hard-bounded safe-in-world
//!   camera offsets and instant breakout/pause handling.
//! - Pure Rust 48 kHz stereo procedural magic synthesizer (`audio`) paired with real ARK species cues.

pub mod audio;
pub mod discover;
pub mod fx_timeline;
pub mod hand_grammar;
pub mod held_map;
pub mod math;
pub mod skeleton;
pub mod spell_book;

pub use ark_contracts::dino_motion::{
    CastAction, CastShowEvent, DEPLOY_APPEAR_MS, DISCOVER_MAX_MS, DISCOVER_MIN_MS, DinoMotionSettings,
    DinoVariant, RECLAIM_VANISH_MS,
};
pub use discover::{DiscoverFrame, SafeCameraOffset, SpeciesProfile, sample_discover_frame};
pub use fx_timeline::{
    ArkEmitterCue, ArkSoundCue, DinoAnimCue, GroundBreakState, RuneBuildState, SpeciesFxFrame,
    sample_species_fx,
};
pub use hand_grammar::{
    CastRecipe, CastSample, DISTINCT_CATALOG_COUNT, apply_cast_to_skeleton, cast_duration_ms,
    count_distinct_casts, sample_cast,
};
pub use skeleton::{RigKind, Skeleton, SurvivorRig};
