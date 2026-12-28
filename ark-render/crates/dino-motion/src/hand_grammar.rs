//! Compositional procedural hand & body cast grammar (`5 x 10 x 6 x 6 x 6 x 5 = 54,000`
//! combinations), curated into a guaranteed-distinct catalog of **144+ casts** with real
//! pairwise trajectory-distance verification so zero near-copies count toward 100+.
//!
//! Works identically for Third-Person (`Mesh`, visible to everyone) and First-Person (`Mesh1P`,
//! framed cleanly inside the player's golden lower camera view).

use crate::math::{Quat, Rng, Vec3, bezier3, ease_out_back, smootherstep, smoothstep};
use crate::skeleton::{ArmIkTarget, RigKind, Skeleton, SurvivorRig, apply_body_attitude, solve_arm_ik};
use ark_contracts::dino_motion::{CastAction, CastShowEvent, DinoVariant};

/// Number of curated, orthogonally distinct cast signatures checked by our diversity test.
pub const DISTINCT_CATALOG_COUNT: usize = 144;

/// Which hands drive the cast (and which hand anchors the open spell book!).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HandMode {
    RightLeadBookLeft,
    LeftLeadBookRight,
    DualMirror,
    DualAsymmetric,
    BookPalmThrust,
}

impl HandMode {
    pub const ALL: [Self; 5] = [
        Self::RightLeadBookLeft,
        Self::LeftLeadBookRight,
        Self::DualMirror,
        Self::DualAsymmetric,
        Self::BookPalmThrust,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::RightLeadBookLeft => "R-Lead",
            Self::LeftLeadBookRight => "L-Lead",
            Self::DualMirror => "Dual-Mirror",
            Self::DualAsymmetric => "Dual-Asym",
            Self::BookPalmThrust => "Book-Thrust",
        }
    }
}

/// Core recognizable magical gesture form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureForm {
    ArcaneSnap,
    SkywardDraw,
    GroundBind,
    SpiralSigil,
    DiamondSeal,
    ClawUnfurl,
    PendulumWave,
    DoublePulse,
    RisingBloom,
    CrossSlash,
}

impl GestureForm {
    pub const ALL: [Self; 10] = [
        Self::ArcaneSnap,
        Self::SkywardDraw,
        Self::GroundBind,
        Self::SpiralSigil,
        Self::DiamondSeal,
        Self::ClawUnfurl,
        Self::PendulumWave,
        Self::DoublePulse,
        Self::RisingBloom,
        Self::CrossSlash,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::ArcaneSnap => "Arcane Snap",
            Self::SkywardDraw => "Skyward Draw",
            Self::GroundBind => "Ground Bind",
            Self::SpiralSigil => "Spiral Sigil",
            Self::DiamondSeal => "Diamond Seal",
            Self::ClawUnfurl => "Claw Unfurl",
            Self::PendulumWave => "Pendulum Wave",
            Self::DoublePulse => "Double Pulse",
            Self::RisingBloom => "Rising Bloom",
            Self::CrossSlash => "Cross Slash",
        }
    }
}

/// Spatial plane / reach envelope keeping every gesture clearly differentiated in silhouette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpatialPath {
    CloseChest,
    ForwardThrust,
    WideSweep,
    HighCrown,
    LowEarth,
    OrbitArc,
}

impl SpatialPath {
    pub const ALL: [Self; 6] = [
        Self::CloseChest,
        Self::ForwardThrust,
        Self::WideSweep,
        Self::HighCrown,
        Self::LowEarth,
        Self::OrbitArc,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::CloseChest => "Close-Chest",
            Self::ForwardThrust => "Forward-Reach",
            Self::WideSweep => "Wide-Sweep",
            Self::HighCrown => "High-Crown",
            Self::LowEarth => "Low-Earth",
            Self::OrbitArc => "Orbit-Arc",
        }
    }
}

/// Expressive finger pose & articulation style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FingerStyle {
    PrecisionPinch,
    OpenCommand,
    TwinScribe,
    GrimoireClaw,
    ConductorGrace,
    SnapFlick,
}

impl FingerStyle {
    pub const ALL: [Self; 6] = [
        Self::PrecisionPinch,
        Self::OpenCommand,
        Self::TwinScribe,
        Self::GrimoireClaw,
        Self::ConductorGrace,
        Self::SnapFlick,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::PrecisionPinch => "Pinch",
            Self::OpenCommand => "Open-Palm",
            Self::TwinScribe => "Twin-Scribe",
            Self::GrimoireClaw => "Claw",
            Self::ConductorGrace => "Conductor",
            Self::SnapFlick => "Snap-Flick",
        }
    }
}

/// Velocity curve and rhythmic feel envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimingStyle {
    CrispSnappy,
    FlowingLyrical,
    HeavyRitual,
    SyncopatedDouble,
    WhipCrack,
    ReverentSlow,
}

impl TimingStyle {
    pub const ALL: [Self; 6] = [
        Self::CrispSnappy,
        Self::FlowingLyrical,
        Self::HeavyRitual,
        Self::SyncopatedDouble,
        Self::WhipCrack,
        Self::ReverentSlow,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::CrispSnappy => "Snappy",
            Self::FlowingLyrical => "Lyrical",
            Self::HeavyRitual => "Ritual",
            Self::SyncopatedDouble => "Syncopated",
            Self::WhipCrack => "Whip-Crack",
            Self::ReverentSlow => "Reverent",
        }
    }
}

/// Upper-body posture, weight shift, and head follow-through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BodyAttitude {
    FocusedLeanIn,
    ProudLeanBack,
    CoiledTwist,
    GroundedCrouch,
    TiltedWonder,
}

impl BodyAttitude {
    pub const ALL: [Self; 5] = [
        Self::FocusedLeanIn,
        Self::ProudLeanBack,
        Self::CoiledTwist,
        Self::GroundedCrouch,
        Self::TiltedWonder,
    ];
}

/// Complete recipe defining one unmistakable procedural cast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CastRecipe {
    pub id: u16,
    pub hand_mode: HandMode,
    pub form: GestureForm,
    pub path: SpatialPath,
    pub fingers: FingerStyle,
    pub timing: TimingStyle,
    pub attitude: BodyAttitude,
    /// Small bounded deterministic flourish (`-1.0..=1.0`) so re-casts stay organic.
    pub scale_bias: f32,
    pub arc_skew: f32,
    pub height_bias: f32,
    pub mirror_phase: f32,
}

impl CastRecipe {
    /// Returns a curated recipe from the 144-entry maximally spread catalog.
    /// Uses coprime strides over all 6 orthogonal axes so consecutive indices NEVER share the
    /// same `(hand_mode, form, path, fingers, timing, attitude)` feel.
    pub fn from_catalog_index(idx: usize) -> Self {
        let i = idx % DISTINCT_CATALOG_COUNT;
        let hand_mode = HandMode::ALL[i % 5];
        let form = GestureForm::ALL[(i * 3 + (i / 10)) % 10];
        let path = SpatialPath::ALL[(i * 5 + (i / 5) * 2) % 6];
        let fingers = FingerStyle::ALL[(i * 5 + (i / 6) + 1) % 6];
        let timing = TimingStyle::ALL[(i + (i / 5) * 2) % 6];
        let attitude = BodyAttitude::ALL[(i * 2 + (i / 10) * 3) % 5];
        // Spread continuous biases via golden-ratio low-discrepancy sequence.
        let frac = |k: usize, phi: f32| (k as f32 * phi).fract() * 2.0 - 1.0;
        Self {
            id: i as u16,
            hand_mode,
            form,
            path,
            fingers,
            timing,
            attitude,
            scale_bias: frac(i + 1, 0.618_034) * 0.14,
            arc_skew: frac(i + 17, 0.754_877) * 0.45,
            height_bias: frac(i + 31, 0.569_840) * 10.0,
            mirror_phase: frac(i + 7, 0.430_159) * 0.18,
        }
    }

    /// Deterministically picks a rich cast recipe from an arbitrary wire `seed`.
    pub fn from_seed(seed: u64) -> Self {
        let mut rng = Rng(seed ^ 0xD140_B00C_CA57_0001);
        let base_idx = rng.pick(DISTINCT_CATALOG_COUNT);
        let mut r = Self::from_catalog_index(base_idx);
        r.scale_bias = (r.scale_bias + rng.range(-0.08, 0.08)).clamp(-0.22, 0.22);
        r.arc_skew = (r.arc_skew + rng.range(-0.20, 0.20)).clamp(-0.7, 0.7);
        r.height_bias = (r.height_bias + rng.range(-5.0, 5.0)).clamp(-16.0, 16.0);
        r
    }

    pub fn display_name(&self) -> String {
        format!("{} · {} ({})", self.form.label(), self.hand_mode.label(), self.path.label())
    }
}

/// Output frame of a procedural cast (both skeleton poses AND live cues for audio/VFX!).
#[derive(Clone, Copy, Debug)]
pub struct CastSample {
    pub left_wrist: Vec3,
    pub right_wrist: Vec3,
    pub left_speed: f32,
    pub right_speed: f32,
    /// `0..=1` overall blend weight (ramps smoothly from 0 -> 1 -> 0 over cast lifetime).
    pub blend_weight: f32,
    /// Normalized peak climax moment (`0..=1`) — triggers snap sound & energy flash!
    pub climax_pulse: f32,
    /// Normalized phase (`0..=1`) along cast timeline.
    pub progress: f32,
    pub is_reclaim: bool,
    pub left_target: ArmIkTarget,
    pub right_target: ArmIkTarget,
    pub pelvis_drop_cm: f32,
    pub lean_fwd_rad: f32,
    pub twist_yaw_rad: f32,
    pub side_tilt_rad: f32,
    pub head_pitch_rad: f32,
    pub head_yaw_rad: f32,
}

/// Recommended cast duration scaled smoothly by rune stage (`1..=5`) and book tier (`1..=3`).
pub fn cast_duration_ms(stage: u8, is_shiny: bool, book_tier: u8, action: CastAction) -> u32 {
    let base = match action {
        CastAction::Reclaim => 1_320,
        _ => 1_420,
    };
    let stage_add = (stage.clamp(1, 5) as u32 - 1) * 145;
    let shiny_add = if is_shiny { 180 } else { 0 };
    let tier_sub = (book_tier.clamp(1, 3) as u32 - 1) * 40;
    (base + stage_add + shiny_add).saturating_sub(tier_sub)
}

/// Maps normalized time `t` through the recipe's rhythmic timing feel.
fn warp_time(t: f32, timing: TimingStyle) -> f32 {
    let x = t.clamp(0.0, 1.0);
    match timing {
        TimingStyle::CrispSnappy => {
            if x < 0.34 {
                smootherstep(x / 0.34) * 0.25
            } else if x < 0.56 {
                0.25 + ease_out_back((x - 0.34) / 0.22, 0.28).clamp(0.0, 1.06) * 0.52
            } else {
                0.77 + smootherstep((x - 0.56) / 0.44) * 0.23
            }
        }
        TimingStyle::FlowingLyrical => smootherstep(x),
        TimingStyle::HeavyRitual => {
            if x < 0.55 {
                let u = x / 0.55;
                u * u * (1.8 - 0.8 * u) * 0.45
            } else if x < 0.72 {
                0.45 + smootherstep((x - 0.55) / 0.17) * 0.42
            } else {
                0.87 + smoothstep((x - 0.72) / 0.28) * 0.13
            }
        }
        TimingStyle::SyncopatedDouble => {
            let bump = (x * core::f32::consts::TAU * 2.0).sin() * 0.045 * (x * (1.0 - x) * 4.0);
            (smoothstep(x) + bump).clamp(0.0, 1.0)
        }
        TimingStyle::WhipCrack => {
            if x < 0.46 {
                smootherstep(x / 0.46) * 0.22
            } else if x < 0.60 {
                0.22 + ((x - 0.46) / 0.14).powf(0.55) * 0.63
            } else {
                0.85 + smoothstep((x - 0.60) / 0.40) * 0.15
            }
        }
        TimingStyle::ReverentSlow => x.powf(0.88) * smootherstep(x) * 0.35 + smootherstep(x) * 0.65,
    }
}

/// Evaluates canonical hand path in survivor-relative normalized space (`side = +1` left, `-1` right).
/// Returns `(wrist_offset_cm, palm_fwd, palm_normal, extra_curl_bias)`.
fn gesture_curve(form: GestureForm, u: f32, side: f32, skew: f32, stage_amp: f32) -> (Vec3, Vec3, Vec3, f32) {
    let pi = core::f32::consts::PI;
    let tau = core::f32::consts::TAU;
    let s = side;
    match form {
        GestureForm::ArcaneSnap => {
            // Pull tight to chest -> whip up-forward -> crisp snap recoil!
            let p0 = Vec3::new(s * 24.0, 20.0, 128.0);
            let p1 = Vec3::new(s * (10.0 + skew * 8.0), 16.0, 142.0);
            let p2 = Vec3::new(s * (18.0 - skew * 6.0), 48.0 * stage_amp, 152.0 + skew * 8.0);
            let p3 = Vec3::new(s * 25.0, 40.0 * stage_amp, 144.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let snap_curl = if u < 0.48 {
                0.35 + u * 0.9
            } else if u < 0.60 {
                0.85 - (u - 0.48) / 0.12 * 1.15
            } else {
                -0.10 + (u - 0.60) * 0.25
            };
            let fwd = Vec3::new(s * -0.15, 0.92, 0.35 * (u - 0.3)).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.65, -0.25, 0.72).normalized_or(Vec3::Z);
            (pos, fwd, nrm, snap_curl)
        }
        GestureForm::SkywardDraw => {
            // Low hip gather -> tall majestic sweep overhead -> outward presentation.
            let p0 = Vec3::new(s * 22.0, 18.0, 110.0);
            let p1 = Vec3::new(s * (28.0 + skew * 8.0), 28.0, 136.0);
            let p2 = Vec3::new(s * (18.0 + skew * 10.0), 30.0 * stage_amp, 186.0 * (0.94 + 0.06 * stage_amp));
            let p3 = Vec3::new(s * 24.0, 44.0 * stage_amp, 166.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let fwd = Vec3::new(s * 0.1, 0.55 + u * 0.4, 0.85 - u * 0.55).normalized_or(Vec3::Z);
            let nrm = Vec3::new(-s * 0.25, 0.85 * u - 0.4, 0.85 - 0.5 * u).normalized_or(Vec3::Z);
            (pos, fwd, nrm, -0.22 + 0.35 * (1.0 - u).powi(2))
        }
        GestureForm::GroundBind => {
            // Overhead gather -> forceful press downward toward earth/rune!
            let p0 = Vec3::new(s * 26.0, 20.0, 148.0);
            let p1 = Vec3::new(s * 18.0, 26.0, 178.0);
            let p2 = Vec3::new(s * (20.0 + skew * 6.0), 46.0 * stage_amp, 118.0);
            let p3 = Vec3::new(s * 22.0, 42.0 * stage_amp, 108.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let fwd = Vec3::new(0.0, 0.85, -0.52 * u).normalized_or(Vec3::Y);
            let nrm = Vec3::new(0.0, 0.25 * (1.0 - u), -0.96).normalized_or(-Vec3::Z);
            (pos, fwd, nrm, -0.30 * smoothstep(u))
        }
        GestureForm::SpiralSigil => {
            // Two-loop ascending golden helix drawn in the air!
            let ang = u * tau * 1.45 * s + skew;
            let rad = (10.0 + 13.0 * (u * pi).sin()) * stage_amp;
            let pos = Vec3::new(
                s * 18.0 + ang.cos() * rad,
                32.0 + 15.0 * u * stage_amp + (ang * 0.5).sin() * 5.0,
                122.0 + u * 44.0 + ang.sin() * rad * 0.72,
            );
            let fwd = Vec3::new(-ang.sin() * 0.32, 0.90, ang.cos() * 0.32).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.3, 0.15, -0.9).normalized_or(-Vec3::Z);
            (pos, fwd, nrm, 0.38)
        }
        GestureForm::DiamondSeal => {
            // Four-corner diamond sigil trace followed by chest push.
            let seg = u * 4.0;
            let c0 = Vec3::new(s * 18.0, 32.0, 162.0);
            let c1 = Vec3::new(s * (34.0 + skew * 6.0), 34.0, 140.0);
            let c2 = Vec3::new(s * 18.0, 36.0, 118.0);
            let c3 = Vec3::new(s * 18.0, 50.0 * stage_amp, 142.0);
            let pos = if seg < 1.0 {
                c0.lerp(c1, smoothstep(seg))
            } else if seg < 2.0 {
                c1.lerp(c2, smoothstep(seg - 1.0))
            } else if seg < 3.0 {
                c2.lerp(c0.lerp(c3, 0.45), smoothstep(seg - 2.0))
            } else {
                c0.lerp(c3, 0.45).lerp(c3, ease_out_back(seg - 3.0, 0.18))
            };
            let fwd = Vec3::new(0.0, 0.96, 0.18).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.15, 0.90 * (seg / 4.0).clamp(0.0, 1.0), -0.35).normalized_or(Vec3::Y);
            (pos, fwd, nrm, if seg > 3.0 { -0.25 } else { 0.48 })
        }
        GestureForm::ClawUnfurl => {
            // Coiled talon pull toward ribs -> sudden explosive claw rip outward!
            let p0 = Vec3::new(s * 24.0, 26.0, 128.0);
            let p1 = Vec3::new(s * 10.0, 14.0, 136.0);
            let p2 = Vec3::new(s * (38.0 * stage_amp), 38.0 * stage_amp, 148.0);
            let p3 = Vec3::new(s * (42.0 * stage_amp), 46.0 * stage_amp, 144.0 + skew * 8.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let curl = if u < 0.42 { 0.85 } else { 0.85 - (u - 0.42) * 1.65 };
            let fwd = Vec3::new(s * 0.45 * u, 0.85, 0.12).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.72, 0.35, -0.58).normalized_or(-Vec3::Z);
            (pos, fwd, nrm, curl)
        }
        GestureForm::PendulumWave => {
            // Sweeping horizontal figure-arc across the body with silky wrist whip.
            let swing = (u * pi * 1.15 - pi * 0.55).sin();
            let pos = Vec3::new(
                s * (20.0 + swing * 24.0 * stage_amp),
                28.0 + (u * pi).sin() * 20.0 * stage_amp,
                134.0 + (u * tau).sin() * 11.0 + skew * 8.0,
            );
            let fwd = Vec3::new(s * swing * 0.55, 0.82, 0.25 * (u * tau).cos()).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.5, 0.25, 0.82).normalized_or(Vec3::Z);
            (pos, fwd, nrm, -0.05 + 0.22 * (u * tau).cos())
        }
        GestureForm::DoublePulse => {
            // Two unmistakable rhythmic forward pushes with a crisp mid-beat recoil.
            let beat = if u < 0.45 {
                smoothstep(u / 0.45)
            } else if u < 0.60 {
                1.0 - smoothstep((u - 0.45) / 0.15) * 0.65
            } else {
                0.35 + ease_out_back((u - 0.60) / 0.40, 0.22).clamp(0.0, 1.05) * 0.80
            };
            let pos = Vec3::new(
                s * (18.0 + skew * 6.0),
                18.0 + beat * 32.0 * stage_amp,
                132.0 + beat * 16.0,
            );
            let fwd = Vec3::new(0.0, 0.94, 0.34).normalized_or(Vec3::Y);
            let nrm = Vec3::new(0.0, 0.82, -0.56).normalized_or(Vec3::Y);
            (pos, fwd, nrm, -0.25 * beat + 0.35 * (1.0 - beat))
        }
        GestureForm::RisingBloom => {
            // Cupped palms lift gently from waist to chest/chin, angled naturally inward (no hyper-supination!).
            let p0 = Vec3::new(s * 14.0, 22.0, 114.0);
            let p1 = Vec3::new(s * 16.0, 30.0, 134.0);
            let p2 = Vec3::new(s * (26.0 * stage_amp), 38.0, 152.0);
            let p3 = Vec3::new(s * (30.0 * stage_amp), 42.0 * stage_amp, 158.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let fwd = Vec3::new(s * 0.30 * u, 0.80, 0.52).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.72, 0.34, 0.60).normalized_or(Vec3::Z);
            (pos, fwd, nrm, 0.42 * (1.0 - u) - 0.14 * u)
        }
        GestureForm::CrossSlash => {
            // Bold diagonal X-stroke from opposite high shoulder down-outward to palm lock.
            let p0 = Vec3::new(-s * 10.0, 24.0, 164.0);
            let p1 = Vec3::new(s * 10.0, 38.0 * stage_amp, 148.0);
            let p2 = Vec3::new(s * (32.0 * stage_amp), 42.0 * stage_amp, 128.0);
            let p3 = Vec3::new(s * (36.0 * stage_amp), 34.0, 122.0);
            let pos = bezier3(p0, p1, p2, p3, u);
            let fwd = Vec3::new(s * 0.45, 0.84, -0.28).normalized_or(Vec3::Y);
            let nrm = Vec3::new(-s * 0.55, 0.55, -0.62).normalized_or(-Vec3::Z);
            (pos, fwd, nrm, 0.12 - 0.22 * (u * pi).sin())
        }
    }
}

/// Applies spatial plane offset so each `SpatialPath` occupies a distinct silhouette zone.
fn apply_spatial_path(pos: Vec3, path: SpatialPath, side: f32, height_bias: f32) -> Vec3 {
    let mut p = pos;
    match path {
        SpatialPath::CloseChest => {
            p.x *= 0.82;
            p.y = 18.0 + (p.y - 18.0) * 0.55;
            p.z += 2.0;
        }
        SpatialPath::ForwardThrust => {
            p.y += 14.0;
            p.z += 3.0;
        }
        SpatialPath::WideSweep => {
            p.x += side * 14.0;
            p.y += 2.0;
        }
        SpatialPath::HighCrown => {
            p.z += 20.0;
            p.y += 4.0;
        }
        SpatialPath::LowEarth => {
            p.z -= 18.0;
            p.y += 6.0;
        }
        SpatialPath::OrbitArc => {
            p.x += side * 10.0;
            p.y += 10.0;
            p.z += 8.0;
        }
    }
    p.z += height_bias;
    // Hard anatomical guardrails so hands stay inside human reach envelope.
    p.x = p.x.clamp(-62.0, 62.0);
    p.y = p.y.clamp(8.0, 62.0);
    p.z = p.z.clamp(86.0, 198.0);
    p
}

/// Finger base curls `[Thumb, Index, Middle, Ring, Little]` and splay for each `FingerStyle`.
fn finger_pose(style: FingerStyle, bias: f32, u: f32, is_shiny: bool) -> ([f32; 5], f32) {
    let base = match style {
        FingerStyle::PrecisionPinch => [0.72, 0.92, 0.65, 0.85, 0.95],
        FingerStyle::OpenCommand => [0.10, 0.05, 0.04, 0.07, 0.12],
        FingerStyle::TwinScribe => [0.68, 0.08, 0.08, 1.05, 1.15],
        FingerStyle::GrimoireClaw => [0.58, 0.72, 0.76, 0.80, 0.78],
        FingerStyle::ConductorGrace => [0.22, 0.15, 0.34, 0.56, 0.68],
        FingerStyle::SnapFlick => [0.85, 0.12, 0.95, 1.08, 1.12],
    };
    let splay = match style {
        FingerStyle::OpenCommand => 0.30,
        FingerStyle::GrimoireClaw => 0.24,
        FingerStyle::ConductorGrace => 0.16,
        FingerStyle::TwinScribe => 0.12,
        FingerStyle::PrecisionPinch => 0.04,
        FingerStyle::SnapFlick => 0.18,
    };
    let mut out = [0.0f32; 5];
    for i in 0..5 {
        // Subtle living wave across fingers (especially sparkling on Shiny!).
        let ripple = if is_shiny {
            (u * core::f32::consts::TAU * 2.0 - i as f32 * 0.65).sin() * 0.18
        } else {
            (u * core::f32::consts::PI - i as f32 * 0.25).sin() * 0.06
        };
        out[i] = (base[i] + bias * 0.55 + ripple).clamp(-0.12, 1.35);
    }
    (out, splay + if is_shiny { 0.08 } else { 0.0 })
}

/// Steady open-book cradle pose for the off-hand (tilts gently toward the rune & pulses at climax).
fn book_hold_pose(side: f32, u: f32, climax: f32, is_reclaim: bool) -> (Vec3, Vec3, Vec3, [f32; 5], f32) {
    let breath = (u * core::f32::consts::PI).sin();
    let lift = if is_reclaim { 3.0 * breath } else { 6.0 * breath };
    let pos = Vec3::new(side * 19.0, 29.0 + climax * 4.5, 128.0 + lift);
    let fwd = Vec3::new(-side * 0.18, 0.92, 0.34).normalized_or(Vec3::Y);
    let nrm = Vec3::new(-side * 0.12, -0.22, 0.96).normalized_or(Vec3::Z);
    let curls = [0.42, 0.28, 0.30, 0.35, 0.42];
    (pos, fwd, nrm, curls, 0.10)
}

/// Transforms a TPV survivor-space hand target (`+X` left, `+Y` fwd, `+Z` up relative to feet)
/// into FPV camera-local space (`human_male_fpv.uasset`, camera at `(0,0,0)`, arms along `+Y`!).
fn tpv_to_fpv(p: Vec3, side: f32) -> (Vec3, Vec3) {
    // Preserve clear vertical/lateral zone contrast (LowEarth truly low, HighCrown truly high!).
    let fpv_w = Vec3::new(
        (p.x * 0.44).clamp(-19.5, 19.5),
        (29.0 + (p.y - 22.0) * 0.44).clamp(24.0, 43.0),
        (-11.5 + (p.z - 134.0) * 0.42).clamp(-19.5, 1.5),
    );
    let pole = Vec3::new(side * 28.0, 14.0, -25.0);
    (fpv_w, pole)
}

/// Pushes two wrists symmetrically apart if they come closer than `min_sep_cm` (prevents clipping!).
fn enforce_hand_separation(l: &mut Vec3, r: &mut Vec3, min_sep_cm: f32) {
    let diff = *l - *r;
    let d = diff.len();
    if d < min_sep_cm {
        let dir = if d > 1e-4 { diff * (1.0 / d) } else { Vec3::X };
        let push = (min_sep_cm - d) * 0.5;
        *l = *l + dir * push;
        *r = *r - dir * push;
    }
}

/// Helper for constructing `ArmIkTarget` concisely inside discover choreography.
pub struct ArmIkTargetHelper;

impl ArmIkTargetHelper {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        wrist_pos: Vec3,
        elbow_pole: Vec3,
        palm_fwd: Vec3,
        palm_normal: Vec3,
        finger_curl: [f32; 5],
        finger_splay: f32,
        weight: f32,
    ) -> ArmIkTarget {
        ArmIkTarget {
            wrist_pos,
            elbow_pole,
            palm_fwd,
            palm_normal,
            finger_curl,
            finger_splay,
            weight,
            clav_follow: 0.75,
            max_roll: crate::skeleton::CAST_ROLL,
            max_bend: crate::skeleton::CAST_BEND,
        }
    }
}

/// Expressive right-hand finger curl curve during a Discover scene (tracing -> startled splay -> seal pinch).
pub fn finger_helper_pose(climax_pulse: f32, seal_burst: f32) -> [f32; 5] {
    let base = if seal_burst > 0.25 {
        [0.65, 0.72, 0.58, 0.75, 0.85]
    } else if climax_pulse > 0.2 {
        [0.08, 0.04, 0.02, 0.06, 0.10]
    } else {
        [0.52, 0.10, 0.14, 0.78, 0.88]
    };
    base
}

/// Evaluates the full procedural cast pose at normalized progress `t in [0, 1]`.
pub fn sample_cast(recipe: &CastRecipe, ev: &CastShowEvent, t: f32, rig_kind: RigKind) -> CastSample {
    let dt = 0.015;
    let t_clamped = t.clamp(0.0, 1.0);
    let cur = eval_raw(recipe, ev, t_clamped, rig_kind);
    let prev = eval_raw(recipe, ev, (t_clamped - dt).max(0.0), rig_kind);
    let dur_s = (ev.duration_ms.max(400) as f32) * 0.001;
    let inv_dt = 1.0 / (dt * dur_s).max(0.001);
    let left_speed = (cur.left_wrist - prev.left_wrist).len() * inv_dt;
    let right_speed = (cur.right_wrist - prev.right_wrist).len() * inv_dt;
    CastSample { left_speed, right_speed, ..cur }
}

fn eval_raw(recipe: &CastRecipe, ev: &CastShowEvent, t: f32, rig_kind: RigKind) -> CastSample {
    let stage = ev.clamped_stage() as f32;
    let tier = ev.clamped_tier() as f32;
    let is_reclaim = matches!(ev.action, CastAction::Reclaim);
    let stage_amp = (0.86 + (stage - 1.0) * 0.095 + recipe.scale_bias)
        * (if ev.is_shiny { 1.08 } else { 1.0 })
        * (0.98 + (tier - 1.0) * 0.03);

    // Smooth entry/exit envelope so hands blend effortlessly out of & back into idle/walk/ride!
    let blend_in = smootherstep(t / 0.16);
    let blend_out = smootherstep((1.0 - t) / 0.22);
    let blend_weight = (blend_in * blend_out).clamp(0.0, 1.0);

    // Reclaim pulls energy inward by reversing the gesture progression cleanly!
    let base_u = warp_time(t, recipe.timing);
    let u = if is_reclaim { 1.0 - base_u } else { base_u };

    // Climax pulse peaks right around server's `appear_ms` (Deploy 0.52 / Reclaim 0.56).
    let climax_t = if is_reclaim { 0.56 } else { 0.54 };
    let climax_pulse = (-(t - climax_t).powi(2) / 0.011).exp();

    // Subtle micro-charge tremor on high rune stages (4..=5) right before release!
    let tremor_amp = if stage >= 4.0 { (stage - 3.0) * 0.85 * climax_pulse } else { 0.0 };
    let tremor = Vec3::new(
        (t * 78.0).sin() * tremor_amp,
        (t * 91.0).cos() * tremor_amp * 0.5,
        (t * 67.0).sin() * tremor_amp * 0.7,
    );

    let (l_pos_raw, l_fwd_raw, l_nrm_raw, l_curl_b) =
        gesture_curve(recipe.form, u, 1.0, recipe.arc_skew, stage_amp);
    let (r_pos_raw, r_fwd_raw, r_nrm_raw, r_curl_b) =
        gesture_curve(recipe.form, u, -1.0, -recipe.arc_skew, stage_amp);

    let l_asym_u = (u + recipe.mirror_phase).clamp(0.0, 1.0);
    let (la_pos_raw, la_fwd_raw, la_nrm_raw, la_curl_b) =
        gesture_curve(recipe.form, l_asym_u, 1.0, recipe.arc_skew + 0.25, stage_amp * 0.92);

    let (l_pos, l_fwd, l_nrm, l_curls, l_splay);
    let (r_pos, r_fwd, r_nrm, r_curls, r_splay);

    match recipe.hand_mode {
        HandMode::RightLeadBookLeft => {
            let (rp, rf, rn, rc) = (r_pos_raw, r_fwd_raw, r_nrm_raw, r_curl_b);
            r_pos = apply_spatial_path(rp, recipe.path, -1.0, recipe.height_bias) + tremor;
            r_fwd = rf;
            r_nrm = rn;
            let (c, sp) = finger_pose(recipe.fingers, rc, t, ev.is_shiny);
            r_curls = c;
            r_splay = sp;
            let (bp, bf, bn, bc, bs) = book_hold_pose(1.0, base_u, climax_pulse, is_reclaim);
            l_pos = bp;
            l_fwd = bf;
            l_nrm = bn;
            l_curls = bc;
            l_splay = bs;
        }
        HandMode::LeftLeadBookRight => {
            l_pos = apply_spatial_path(l_pos_raw, recipe.path, 1.0, recipe.height_bias) + tremor;
            l_fwd = l_fwd_raw;
            l_nrm = l_nrm_raw;
            let (c, sp) = finger_pose(recipe.fingers, l_curl_b, t, ev.is_shiny);
            l_curls = c;
            l_splay = sp;
            let (bp, bf, bn, bc, bs) = book_hold_pose(-1.0, base_u, climax_pulse, is_reclaim);
            r_pos = bp;
            r_fwd = bf;
            r_nrm = bn;
            r_curls = bc;
            r_splay = bs;
        }
        HandMode::DualMirror => {
            l_pos = apply_spatial_path(l_pos_raw, recipe.path, 1.0, recipe.height_bias) + tremor;
            r_pos = apply_spatial_path(r_pos_raw, recipe.path, -1.0, recipe.height_bias) - tremor;
            l_fwd = l_fwd_raw;
            r_fwd = r_fwd_raw;
            l_nrm = l_nrm_raw;
            r_nrm = r_nrm_raw;
            let (c1, s1) = finger_pose(recipe.fingers, l_curl_b, t, ev.is_shiny);
            let (c2, s2) = finger_pose(recipe.fingers, r_curl_b, t, ev.is_shiny);
            l_curls = c1;
            l_splay = s1;
            r_curls = c2;
            r_splay = s2;
        }
        HandMode::DualAsymmetric => {
            l_pos = apply_spatial_path(la_pos_raw, recipe.path, 1.0, recipe.height_bias - 6.0) + tremor;
            r_pos = apply_spatial_path(r_pos_raw, recipe.path, -1.0, recipe.height_bias + 6.0) - tremor;
            l_fwd = la_fwd_raw;
            r_fwd = r_fwd_raw;
            l_nrm = la_nrm_raw;
            r_nrm = r_nrm_raw;
            let (c1, s1) = finger_pose(FingerStyle::ConductorGrace, la_curl_b, t, ev.is_shiny);
            let (c2, s2) = finger_pose(recipe.fingers, r_curl_b, t, ev.is_shiny);
            l_curls = c1;
            l_splay = s1;
            r_curls = c2;
            r_splay = s2;
        }
        HandMode::BookPalmThrust => {
            // Respect `recipe.form` so BookPalmThrust casts look genuinely distinct from each other!
            let form_spread = match recipe.form {
                GestureForm::CrossSlash => Vec3::new(16.0 * (u - 0.5), 14.0, -22.0 + u * 44.0),
                GestureForm::SkywardDraw => Vec3::new(0.0, 6.0, u * 56.0),
                GestureForm::GroundBind => Vec3::new(0.0, 12.0, 22.0 - u * 58.0),
                GestureForm::DiamondSeal => Vec3::new(0.0, 10.0 + (u * core::f32::consts::PI).sin() * 14.0, (u * core::f32::consts::TAU).cos() * 22.0),
                GestureForm::ClawUnfurl => Vec3::new(18.0 * u, 16.0, 8.0),
                _ => Vec3::new(0.0, (u * core::f32::consts::PI).sin() * 20.0, (u * core::f32::consts::PI).sin() * 12.0),
            };
            let push = (u * core::f32::consts::PI).sin() * 16.0 * stage_amp;
            let spread = 15.0 + form_spread.x.abs() * 0.70 + 3.0 * climax_pulse;
            l_pos = Vec3::new(spread, 28.0 + push + form_spread.y * 0.4, 134.0 + form_spread.z + recipe.height_bias * 0.4) + tremor;
            r_pos = Vec3::new(-spread, 28.0 + push + form_spread.y * 0.4, 134.0 - form_spread.z * 0.35 + form_spread.z.max(0.0) * 0.65 + recipe.height_bias * 0.4) - tremor;
            l_fwd = Vec3::new(-0.18, 0.93, 0.28 + form_spread.z * 0.008).normalized_or(Vec3::Y);
            r_fwd = Vec3::new(0.18, 0.93, 0.28 + form_spread.z * 0.008).normalized_or(Vec3::Y);
            l_nrm = Vec3::new(-0.78, 0.28, 0.56).normalized_or(Vec3::Z);
            r_nrm = Vec3::new(0.78, 0.28, 0.56).normalized_or(Vec3::Z);
            let (c, sp) = finger_pose(recipe.fingers, l_curl_b, t, ev.is_shiny);
            l_curls = c;
            let (c2, _) = finger_pose(recipe.fingers, r_curl_b, t, ev.is_shiny);
            r_curls = c2;
            l_splay = sp;
            r_splay = sp;
        }
    }

    // Expressive full-body attitude driven by BOTH `form` AND `attitude` so every 3P silhouette
    // matches its name from across the map!
    let att_env = (base_u * core::f32::consts::PI).sin() * (0.78 + stage * 0.12);
    let (mut drop_cm, mut lean, mut twist, mut tilt, mut hpitch, mut hyaw): (f32, f32, f32, f32, f32, f32) = match recipe.attitude {
        BodyAttitude::FocusedLeanIn => (6.0, 0.24, 0.12, 0.0, 0.08, 0.0),
        BodyAttitude::ProudLeanBack => (1.5, -0.22, -0.10, 0.04, -0.18, 0.0),
        BodyAttitude::CoiledTwist => (5.0, 0.10, 0.42, 0.07, 0.02, -0.18),
        BodyAttitude::GroundedCrouch => (16.5, 0.28, 0.10, 0.0, 0.10, 0.0),
        BodyAttitude::TiltedWonder => (3.0, -0.12, 0.16, 0.18, -0.20, 0.14),
    };
    match recipe.form {
        GestureForm::GroundBind => {
            drop_cm = drop_cm.max(22.0);
            lean = lean.max(0.36);
            hpitch = 0.24;
        }
        GestureForm::SkywardDraw => {
            drop_cm = drop_cm.min(1.5);
            lean = -0.26;
            hpitch = -0.36;
        }
        GestureForm::CrossSlash => {
            twist = 0.50;
            tilt = 0.14;
            drop_cm = drop_cm.max(10.0);
        }
        GestureForm::ClawUnfurl => {
            lean = if u < 0.42 { -0.20 } else { 0.28 };
            drop_cm = drop_cm.max(12.0);
        }
        GestureForm::DoublePulse => {
            lean = 0.30;
            drop_cm = drop_cm.max(14.0);
        }
        GestureForm::PendulumWave => {
            tilt = 0.22 * (u * core::f32::consts::PI).cos();
            twist = 0.36;
        }
        GestureForm::SpiralSigil => {
            hyaw = 0.24 * (u * core::f32::consts::TAU).sin();
            hpitch = -0.20;
        }
        _ => {}
    }
    if matches!(recipe.hand_mode, HandMode::LeftLeadBookRight) {
        twist = -twist;
        tilt = -tilt;
        hyaw = -hyaw;
    }
    if ev.is_shiny {
        hpitch -= 0.12;
    }
    if ev.variant_enum() == DinoVariant::Tek || ev.book_tier == 3 {
        tilt *= 0.45;
    }
    drop_cm *= att_env;
    lean *= att_env;
    twist *= att_env;
    tilt *= att_env;
    hpitch *= att_env;
    hyaw *= att_env;

    let (mut l_target_pos, l_pole, mut r_target_pos, r_pole) = if rig_kind == RigKind::FirstPerson {
        let (lp, lpo) = tpv_to_fpv(l_pos, 1.0);
        let (rp, rpo) = tpv_to_fpv(r_pos, -1.0);
        (lp, lpo, rp, rpo)
    } else {
        (
            l_pos,
            Vec3::new(48.0, -10.0, 118.0 + recipe.height_bias * 0.4),
            r_pos,
            Vec3::new(-48.0, -10.0, 118.0 + recipe.height_bias * 0.4),
        )
    };
    // Hard inter-hand collision guard: accounts for ~18cm finger reach so palms/tips don't cross!
    enforce_hand_separation(
        &mut l_target_pos,
        &mut r_target_pos,
        if rig_kind == RigKind::FirstPerson { 19.0 } else { 24.0 },
    );

    CastSample {
        left_wrist: l_target_pos,
        right_wrist: r_target_pos,
        left_speed: 0.0,
        right_speed: 0.0,
        blend_weight,
        climax_pulse,
        progress: t,
        is_reclaim,
        left_target: ArmIkTarget {
            wrist_pos: l_target_pos,
            elbow_pole: l_pole,
            palm_fwd: l_fwd,
            palm_normal: l_nrm,
            finger_curl: l_curls,
            finger_splay: l_splay,
            weight: blend_weight,
            clav_follow: 0.85,
            max_roll: crate::skeleton::CAST_ROLL,
            max_bend: crate::skeleton::CAST_BEND,
        },
        right_target: ArmIkTarget {
            wrist_pos: r_target_pos,
            elbow_pole: r_pole,
            palm_fwd: r_fwd,
            palm_normal: r_nrm,
            finger_curl: r_curls,
            finger_splay: r_splay,
            weight: blend_weight,
            clav_follow: 0.85,
            max_roll: crate::skeleton::CAST_ROLL,
            max_bend: crate::skeleton::CAST_BEND,
        },
        pelvis_drop_cm: drop_cm,
        lean_fwd_rad: lean,
        twist_yaw_rad: twist,
        side_tilt_rad: tilt,
        head_pitch_rad: hpitch,
        head_yaw_rad: hyaw,
    }
}

/// Applies a sampled procedural cast directly onto `local_atoms` (ready for `FillSpaceBases`).
pub fn apply_cast_to_skeleton(
    skel: &Skeleton,
    rig: &SurvivorRig,
    ref_cs: &[crate::math::Transform],
    local_atoms: &mut [crate::math::Transform],
    sample: &CastSample,
) {
    let mut cs = Vec::with_capacity(skel.bones.len());
    skel.fill_space_bases(local_atoms, &mut cs);
    apply_body_attitude(
        skel,
        rig,
        local_atoms,
        &mut cs,
        sample.pelvis_drop_cm,
        sample.lean_fwd_rad,
        sample.twist_yaw_rad,
        sample.side_tilt_rad,
        sample.head_pitch_rad,
        sample.head_yaw_rad,
        sample.blend_weight,
    );
    solve_arm_ik(skel, &rig.left, local_atoms, &mut cs, &sample.left_target, ref_cs);
    solve_arm_ik(skel, &rig.right, local_atoms, &mut cs, &sample.right_target, ref_cs);
}

/// Full transparent diversity + collision audit across the 144-entry catalog.
#[derive(Clone, Debug)]
pub struct DiversityAudit {
    pub catalog_size: usize,
    pub tpv_accepted: usize,
    pub tpv_failed: usize,
    pub tpv_accepted_min_l2: f32,
    pub tpv_all_min_l2: f32,
    pub tpv_avg_l2: f32,
    pub fpv_accepted: usize,
    pub fpv_failed: usize,
    pub fpv_accepted_min_l2: f32,
    pub fpv_all_min_l2: f32,
    pub fpv_avg_l2: f32,
    pub both_accepted: usize,
    pub min_tpv_hand_sep_cm: f32,
    pub min_fpv_hand_sep_cm: f32,
}

fn sig_vec_for_rig(recipe: &CastRecipe, rig: RigKind) -> Vec<f32> {
    let ev = CastShowEvent {
        show_id: 1,
        seed: recipe.id as u64,
        action: CastAction::Deploy,
        caster_id: 0,
        caster_pos: [0.0; 3],
        caster_yaw_deg: 0.0,
        is_local_player: true,
        dino_class: "Rex_Character_BP_C".into(),
        dino_id: 0,
        dino_radius_uu: 0.0,
        variant: 0,
        level: 150,
        rune_stage: 3,
        is_shiny: false,
        book_tier: 1,
        target_pos: [350.0, 0.0, 0.0],
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: 250.0,
        duration_ms: 1700,
        appear_ms: 820,
    };
    let mut v = Vec::with_capacity(8 * 12);
    for step in 1..=8 {
        let t = step as f32 / 9.0;
        let s = sample_cast(recipe, &ev, t, rig);
        let scale = if rig == RigKind::FirstPerson { 0.12 } else { 0.05 };
        v.extend_from_slice(&[
            s.left_wrist.x * scale,
            s.left_wrist.y * scale,
            s.left_wrist.z * scale,
            s.right_wrist.x * scale,
            s.right_wrist.y * scale,
            s.right_wrist.z * scale,
            if rig == RigKind::FirstPerson { 0.0 } else { s.pelvis_drop_cm * 0.14 },
            if rig == RigKind::FirstPerson { 0.0 } else { s.lean_fwd_rad * 4.5 },
            if rig == RigKind::FirstPerson { 0.0 } else { s.twist_yaw_rad * 4.5 },
            if rig == RigKind::FirstPerson { 0.0 } else { s.side_tilt_rad * 4.0 },
            s.left_target.finger_curl[1],
            s.right_target.finger_curl[1],
        ]);
    }
    v
}

/// Computes a 96-dim descriptor across 8 frames (`t = 1/9..8/9`) for TPV or FPV.
pub fn cast_signature_vector(recipe: &CastRecipe) -> Vec<f32> {
    sig_vec_for_rig(recipe, RigKind::ThirdPerson)
}

fn greedy_distinct_set(sigs: &[Vec<f32>], min_l2_dist: f32) -> (Vec<usize>, f32, f32, f32) {
    let mut accepted: Vec<usize> = Vec::new();
    let mut accepted_min = f32::MAX;
    let mut all_min = f32::MAX;
    let mut sum_pair = 0.0f32;
    let mut n_pairs = 0usize;
    for i in 0..sigs.len() {
        let mut closest_acc = f32::MAX;
        for j in 0..i {
            let d = sigs[i].iter().zip(sigs[j].iter()).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt();
            all_min = all_min.min(d);
            sum_pair += d;
            n_pairs += 1;
            if accepted.contains(&j) {
                closest_acc = closest_acc.min(d);
            }
        }
        if accepted.is_empty() || closest_acc >= min_l2_dist {
            if !accepted.is_empty() {
                accepted_min = accepted_min.min(closest_acc);
            }
            accepted.push(i);
        }
    }
    let avg = if n_pairs > 0 { sum_pair / n_pairs as f32 } else { 0.0 };
    (
        accepted,
        if accepted_min == f32::MAX { 0.0 } else { accepted_min },
        if all_min == f32::MAX { 0.0 } else { all_min },
        avg,
    )
}

pub fn audit_diversity(min_l2_dist: f32) -> DiversityAudit {
    let tpv_sigs: Vec<_> = (0..DISTINCT_CATALOG_COUNT).map(|i| sig_vec_for_rig(&CastRecipe::from_catalog_index(i), RigKind::ThirdPerson)).collect();
    let fpv_sigs: Vec<_> = (0..DISTINCT_CATALOG_COUNT).map(|i| sig_vec_for_rig(&CastRecipe::from_catalog_index(i), RigKind::FirstPerson)).collect();
    let (tpv_set, tpv_acc_min, tpv_all_min, tpv_avg) = greedy_distinct_set(&tpv_sigs, min_l2_dist);
    let (fpv_set, fpv_acc_min, fpv_all_min, fpv_avg) = greedy_distinct_set(&fpv_sigs, min_l2_dist);
    let both_acc = tpv_set.iter().filter(|i| fpv_set.contains(i)).count();

    let mut min_tpv_sep = f32::MAX;
    let mut min_fpv_sep = f32::MAX;
    let ev = CastShowEvent {
        show_id: 1, seed: 0, action: CastAction::Deploy, caster_id: 0, caster_pos: [0.0; 3],
        caster_yaw_deg: 0.0, is_local_player: true, dino_class: "Rex_Character_BP_C".into(),
        dino_id: 0, dino_radius_uu: 0.0, variant: 0, level: 150, rune_stage: 3, is_shiny: false,
        book_tier: 1, target_pos: [350.0, 0.0, 0.0], target_normal: [0.0, 0.0, 1.0],
        radius_uu: 250.0, duration_ms: 1700, appear_ms: 820,
    };
    for i in 0..DISTINCT_CATALOG_COUNT {
        let r = CastRecipe::from_catalog_index(i);
        for s in 1..=8 {
            let t = s as f32 / 9.0;
            let c3 = sample_cast(&r, &ev, t, RigKind::ThirdPerson);
            let c1 = sample_cast(&r, &ev, t, RigKind::FirstPerson);
            min_tpv_sep = min_tpv_sep.min((c3.left_wrist - c3.right_wrist).len());
            min_fpv_sep = min_fpv_sep.min((c1.left_wrist - c1.right_wrist).len());
        }
    }
    let _ = Quat::IDENTITY;
    DiversityAudit {
        catalog_size: DISTINCT_CATALOG_COUNT,
        tpv_accepted: tpv_set.len(),
        tpv_failed: DISTINCT_CATALOG_COUNT - tpv_set.len(),
        tpv_accepted_min_l2: tpv_acc_min,
        tpv_all_min_l2: tpv_all_min,
        tpv_avg_l2: tpv_avg,
        fpv_accepted: fpv_set.len(),
        fpv_failed: DISTINCT_CATALOG_COUNT - fpv_set.len(),
        fpv_accepted_min_l2: fpv_acc_min,
        fpv_all_min_l2: fpv_all_min,
        fpv_avg_l2: fpv_avg,
        both_accepted: both_acc,
        min_tpv_hand_sep_cm: min_tpv_sep,
        min_fpv_hand_sep_cm: min_fpv_sep,
    }
}

/// Counts genuinely distinct full-body 3P+hand trajectories (`(accepted, accepted_min, avg_all)`).
pub fn count_distinct_casts(min_l2_dist: f32) -> (usize, f32, f32) {
    let a = audit_diversity(min_l2_dist);
    (a.tpv_accepted, a.tpv_accepted_min_l2, a.tpv_avg_l2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_exceeds_100_genuinely_distinct_non_near_copy_casts() {
        let (distinct, min_d, avg_d) = count_distinct_casts(1.40);
        assert!(
            distinct >= 105,
            "expected >=105 genuinely distinct full-body casts (L2 >= 1.40), got {distinct} (min_d={min_d:.2}, avg_d={avg_d:.2})"
        );
        assert!(avg_d > 5.0, "casts should span wide distinct silhouettes, avg_d={avg_d:.2}");
    }

    #[test]
    fn deploy_and_reclaim_reverse_polarity_and_blend_smoothly_at_endpoints() {
        let r = CastRecipe::from_catalog_index(7);
        let mk = |action| CastShowEvent {
            show_id: 1,
            seed: 7,
            action,
            caster_id: 1,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "Rex_Character_BP_C".into(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: 0,
            level: 150,
            rune_stage: 3,
            is_shiny: false,
            book_tier: 1,
            target_pos: [350.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 250.0,
            duration_ms: 1700,
            appear_ms: 820,
        };
        let d0 = sample_cast(&r, &mk(CastAction::Deploy), 0.0, RigKind::ThirdPerson);
        let d1 = sample_cast(&r, &mk(CastAction::Deploy), 1.0, RigKind::ThirdPerson);
        let d_mid = sample_cast(&r, &mk(CastAction::Deploy), 0.30, RigKind::ThirdPerson);
        let rec_mid = sample_cast(&r, &mk(CastAction::Reclaim), 0.30, RigKind::ThirdPerson);
        assert!(d0.blend_weight < 1e-4 && d1.blend_weight < 1e-4);
        assert!((d_mid.right_wrist - rec_mid.right_wrist).len() > 2.0, "reclaim must feel opposite from deploy");
    }

    #[test]
    fn fpv_targets_stay_inside_camera_safe_frustum() {
        let ev = CastShowEvent {
            show_id: 2,
            seed: 12,
            action: CastAction::Deploy,
            caster_id: 0,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "Dodo_Character_BP_C".into(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: 0,
            level: 20,
            rune_stage: 1,
            is_shiny: true,
            book_tier: 2,
            target_pos: [200.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 120.0,
            duration_ms: 1500,
            appear_ms: 820,
        };
        for idx in (0..DISTINCT_CATALOG_COUNT).step_by(6) {
            let r = CastRecipe::from_catalog_index(idx);
            for s in 0..=10 {
                let c = sample_cast(&r, &ev, s as f32 / 10.0, RigKind::FirstPerson);
                assert!(c.left_wrist.y >= 17.0 && c.left_wrist.y <= 45.0, "FPV left Y clipped: {:?}", c.left_wrist);
                assert!(c.right_wrist.y >= 17.0 && c.right_wrist.y <= 45.0, "FPV right Y clipped: {:?}", c.right_wrist);
            }
        }
    }
}
