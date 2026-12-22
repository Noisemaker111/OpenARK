//! Pure Rust 48 kHz stereo procedural magic synthesizer for Dino Books motion!
//! Zero external files required — runs identically offline (for MP4 proof clips) and live in-game
//! (layered right alongside ARK's own real cooked dino roar/squawk/wingbeat cues).

use crate::discover::{SpeciesProfile, Temperament, sample_discover_frame};
use crate::hand_grammar::{CastRecipe, sample_cast};
use crate::math::{Rng, Vec3};
use crate::skeleton::RigKind;
use ark_contracts::dino_motion::{CastAction, CastShowEvent, DinoVariant};

pub const SAMPLE_RATE: u32 = 48_000;

/// Soft-clips mixed stereo samples gently so loud stage-5 / shiny / roar stacks never distort.
#[inline]
fn soft_limit(x: f32) -> f32 {
    (x * 0.92).tanh()
}

/// Simple 1-pole state-variable bandpass filter for silky velocity-tracked hand whooshes!
struct BandPass {
    lp: f32,
    bp: f32,
}

impl BandPass {
    fn new() -> Self {
        Self { lp: 0.0, bp: 0.0 }
    }
    #[inline]
    fn process(&mut self, x: f32, freq_hz: f32, q: f32) -> f32 {
        let f = (2.0 * (core::f32::consts::PI * freq_hz.clamp(80.0, 12_000.0) / SAMPLE_RATE as f32).sin()).clamp(0.01, 0.95);
        let damp = (1.0 / q.max(0.5)).clamp(0.05, 1.5);
        self.lp += f * self.bp;
        let hp = x - self.lp - damp * self.bp;
        self.bp += f * hp;
        self.bp
    }
}

/// Synthesizes stereo interleaved `f32` PCM (`[L, R, L, R, ...]`) for a Deploy or Reclaim cast.
/// Directly driven by the live 3D hand velocities and climax pulse from `hand_grammar`!
pub fn synth_cast_stereo(recipe: &CastRecipe, ev: &CastShowEvent, volume: f32) -> Vec<f32> {
    let dur_s = (ev.duration_ms.max(400) as f32) * 0.001;
    let total_frames = (dur_s * SAMPLE_RATE as f32) as usize;
    let mut out = vec![0.0f32; total_frames * 2];
    let mut rng = Rng(ev.seed ^ 0xA0D1_0000_CA57_7777);
    let mut bp_l = BandPass::new();
    let mut bp_r = BandPass::new();
    let mut bp_page = BandPass::new();

    let stage = ev.clamped_stage() as f32;
    let tier = ev.clamped_tier();
    let is_reclaim = matches!(ev.action, CastAction::Reclaim);
    let var = ev.variant_enum();

    // Base pitch & chord flavor by tier + variant (Metal=warm open fifth, Fab=crisp, Tek=glassy!)
    let root_hz = match (tier, var) {
        (_, DinoVariant::Tek) => 220.0,
        (_, DinoVariant::Aberrant) => 155.56,
        (_, DinoVariant::Alpha | DinoVariant::Corrupted) => 130.81,
        (3, _) => 196.0,
        (2, _) => 174.61,
        _ => 146.83,
    };
    let intervals: &[f32] = match ev.clamped_stage() {
        1 => &[1.0, 1.5],
        2 => &[1.0, 1.5, 2.0],
        3 => &[1.0, 1.25, 1.5, 2.0],
        4 => &[1.0, 1.25, 1.5, 1.875, 2.0],
        _ => &[0.5, 1.0, 1.25, 1.5, 1.875, 2.0, 2.5],
    };

    let appear_s = ev.effective_appear_ms() as f32 * 0.001;
    let vol = volume.clamp(0.0, 1.5);
    let mut phases = vec![0.0f64; intervals.len()];
    let mut shiny_phases = [0.0f64; 6];
    let shiny_notes = [523.25f32, 659.25, 783.99, 987.77, 1174.66, 1567.98];

    // Pre-sample hand speed curve at 60 Hz for super cheap synthesis.
    let ctrl_n = ((dur_s * 60.0) as usize).max(2);
    let mut l_spd = vec![0.0f32; ctrl_n];
    let mut r_spd = vec![0.0f32; ctrl_n];
    let mut climax_c = vec![0.0f32; ctrl_n];
    let mut l_pan = vec![0.0f32; ctrl_n];
    let mut r_pan = vec![0.0f32; ctrl_n];
    for i in 0..ctrl_n {
        let t = i as f32 / (ctrl_n - 1) as f32;
        let s = sample_cast(recipe, ev, t, RigKind::ThirdPerson);
        l_spd[i] = (s.left_speed / 120.0).clamp(0.0, 1.6);
        r_spd[i] = (s.right_speed / 120.0).clamp(0.0, 1.6);
        climax_c[i] = s.climax_pulse;
        l_pan[i] = (-s.left_wrist.x / 55.0).clamp(-0.7, 0.7);
        r_pan[i] = (-s.right_wrist.x / 55.0).clamp(-0.7, 0.7);
    }

    let tau = core::f64::consts::TAU;
    for i in 0..total_frames {
        let ts = i as f32 / SAMPLE_RATE as f32;
        let p = (ts / dur_s).clamp(0.0, 1.0);
        let ci = ((p * (ctrl_n - 1) as f32) as usize).min(ctrl_n - 1);

        let noise = rng.f32() * 2.0 - 1.0;

        // 1. Tier-distinct spellbook foley right at cast start (leather snap / servo click / tek chime!)
        let page_env = if ts < 0.20 { (ts / 0.015).min(1.0) * (1.0 - ts / 0.20).powi(2) } else { 0.0 };
        let page = bp_page.process(noise, 1500.0 + ts * 6800.0, 2.4) * page_env * 0.30;
        let book_foley = match tier {
            3 => ((ts * 1760.0 * core::f32::consts::TAU).sin() * 0.5 + (ts * 2637.0 * core::f32::consts::TAU).sin() * 0.3) * (-ts * 26.0).exp() * 0.22,
            2 => ((ts * 920.0 * core::f32::consts::TAU).sin() * (-ts * 65.0).exp() + ((ts - 0.09).max(0.0) * 1480.0 * core::f32::consts::TAU).sin() * (if ts > 0.09 { (-(ts - 0.09) * 55.0).exp() } else { 0.0 })) * 0.22,
            _ => (ts * 135.0 * core::f32::consts::TAU).sin() * (-ts * 32.0).exp() * 0.28, // leather book thump!
        };

        // 2. Stereo velocity-tracked hand whooshes!
        let ls = l_spd[ci];
        let rs = r_spd[ci];
        let wl = bp_l.process(noise, 320.0 + ls * 1350.0, 1.6) * ls * 0.18;
        let wr = bp_r.process(noise, 320.0 + rs * 1350.0, 1.6) * rs * 0.18;
        let mut ml = page * 0.85 + book_foley * 0.9 + wl * (0.65 - l_pan[ci] * 0.35) + wr * (0.35 - r_pan[ci] * 0.35);
        let mut mr = page * 0.95 + book_foley * 0.9 + wl * (0.35 + l_pan[ci] * 0.35) + wr * (0.65 + r_pan[ci] * 0.35);

        // 3. Stage-scaled harmonic pad & polarity pitch sweep (Deploy rises, Reclaim pulls down!)
        let env = (p / 0.16).min(1.0) * ((1.0 - p) / 0.28).clamp(0.0, 1.0).powf(1.3);
        let sweep = if is_reclaim { 1.18 - 0.34 * p } else { 0.88 + 0.14 * p + climax_c[ci] * 0.05 };
        let mut chord = 0.0f32;
        let norm_v = 1.0 / (intervals.len() as f32).sqrt();
        for (vi, &ratio) in intervals.iter().enumerate() {
            let f = (root_hz * ratio * sweep) as f64;
            phases[vi] = (phases[vi] + f / SAMPLE_RATE as f64) % 1.0;
            let ph = phases[vi] * tau;
            let tone = match tier {
                3 => (ph.sin() * 0.7 + (ph * 2.0 + (ph * 3.0).sin() * 0.8).sin() * 0.3) as f32,
                2 => (ph.sin() * 0.8 + (ph * 3.0).sin() * 0.2) as f32,
                _ => (ph.sin() * 0.75 + (ph * 2.0).sin() * 0.25) as f32,
            };
            chord += tone * norm_v;
        }
        let pad_gain = (0.11 + stage * 0.025) * env;
        ml += chord * pad_gain;
        mr += chord * pad_gain * (0.98 + 0.04 * (ts * 3.1).sin());

        // 4. Exact climax snap / spawn burst / reclaim lock-click timed right at `appear_ms`!
        let dt_a = ts - appear_s;
        if dt_a >= 0.0 && dt_a < 0.65 {
            let sub_f = if is_reclaim { 110.0 - 55.0 * (dt_a / 0.35).min(1.0) } else { 95.0 - 52.0 * (dt_a / 0.45).min(1.0) };
            let sub_env = (-dt_a * (9.5 - stage * 0.8)).exp();
            let sub = (dt_a * sub_f * core::f32::consts::TAU).sin() * sub_env * (0.18 + stage * 0.055);
            // Crisp transient pop / snap!
            let snap_env = (-dt_a * 48.0).exp();
            let snap = ((dt_a * 1650.0 * core::f32::consts::TAU).sin() * 0.55 + noise * 0.45) * snap_env * 0.30;
            ml += sub + snap * 0.9;
            mr += sub + snap;
        }

        // 5. Glittering crystalline arpeggio flourish on Shiny casts!
        if ev.is_shiny {
            for (ni, &nf) in shiny_notes.iter().enumerate() {
                let start = (appear_s - 0.16).max(0.05) + ni as f32 * 0.065;
                let dt_n = ts - start;
                if dt_n >= 0.0 && dt_n < 0.75 {
                    let n_env = (dt_n / 0.008).min(1.0) * (-dt_n * 5.2).exp();
                    shiny_phases[ni] = (shiny_phases[ni] + nf as f64 / SAMPLE_RATE as f64) % 1.0;
                    let bell = (shiny_phases[ni] * tau).sin() as f32 * 0.7
                        + (shiny_phases[ni] * tau * 2.756).sin() as f32 * 0.3;
                    let pan = ni as f32 / 5.0;
                    ml += bell * n_env * 0.12 * (1.0 - pan * 0.4);
                    mr += bell * n_env * 0.12 * (0.6 + pan * 0.4);
                }
            }
        }

        out[i * 2] = soft_limit(ml * vol);
        out[i * 2 + 1] = soft_limit(mr * vol);
    }
    out
}

/// Synthesizes the 5-act stereo magical underscore for a Discover scene (ducks smoothly around
/// the climax window so the real ARK dino roar / squawk / screech cuts through clearly!).
pub fn synth_discover_underscore(prof: &SpeciesProfile, ev: &CastShowEvent, duration_s: f32, volume: f32) -> Vec<f32> {
    let total_frames = (duration_s.max(2.0) * SAMPLE_RATE as f32) as usize;
    let mut out = vec![0.0f32; total_frames * 2];
    let mut rng = Rng(ev.seed ^ 0xD15C_0000_BEAF_1111);
    let mut bp = BandPass::new();
    let root = prof.music_root_hz;
    let vol = volume.clamp(0.0, 1.5);
    let tau = core::f64::consts::TAU;

    let freqs: [f32; 4] = match prof.temperament {
        Temperament::Whimsical => [root, root * 1.25, root * 1.5, root * 2.0],
        Temperament::Apex | Temperament::Titan => [root, root * 1.5, root * 2.0, root * 2.378], // dramatic minor/fifth!
        Temperament::Majestic => [root, root * 1.5, root * 2.0, root * 2.5],
        _ => [root, root * 1.333, root * 1.5, root * 2.0],
    };
    let mut ph = [0.0f64; 4];

    for i in 0..total_frames {
        let ts = i as f32 / SAMPLE_RATE as f32;
        let p = (ts / duration_s).clamp(0.0, 1.0);
        let f = sample_discover_frame(prof, ev, p);
        let noise = rng.f32() * 2.0 - 1.0;

        // Soft ambient tension bed rising through Resonance, ducked slightly at climax roar!
        let duck = 1.0 - f.climax_pulse * 0.42;
        let env = (p / 0.12).min(1.0) * ((1.0 - p) / 0.14).clamp(0.0, 1.0) * duck;
        let swell = 0.08 + 0.16 * f.resonance_glow;
        let mut pad = 0.0f32;
        for (k, &fr) in freqs.iter().enumerate() {
            let detune = if k == 2 { 1.0 + (ts * 0.7).sin() * 0.004 } else { 1.0 };
            ph[k] = (ph[k] + (fr * detune) as f64 / SAMPLE_RATE as f64) % 1.0;
            pad += (ph[k] * tau).sin() as f32 * (if k == 0 { 0.42 } else { 0.22 });
        }

        // Ethereal wind/spark shimmer rising with resonance.
        let air = bp.process(noise, 400.0 + f.resonance_glow * 2400.0, 2.5) * f.resonance_glow * 0.10;

        // Whimsical pluck motif for Dodo / Tiny creatures; deep heartbeat pulse for Rex / Titans!
        let mut motif = 0.0f32;
        if prof.temperament == Temperament::Whimsical {
            let beat = ts * 3.0;
            let step = (beat as usize) % 4;
            let frac = beat.fract();
            let pf = freqs[step] * 2.0;
            motif = (frac * pf * core::f32::consts::TAU).sin() * (-frac * 11.0).exp() * 0.10 * (1.0 - f.climax_pulse * 0.6);
        } else if matches!(prof.temperament, Temperament::Apex | Temperament::Titan) {
            let rate = 1.15 + f.resonance_glow * 1.1;
            let frac = (ts * rate).fract();
            motif = (frac * 54.0 * core::f32::consts::TAU).sin() * (-frac * 8.5).exp() * 0.22 * (0.35 + f.resonance_glow * 0.65);
        }

        // Seal chime resolution right at 88..96%!
        let mut seal = 0.0f32;
        let seal_start = duration_s * 0.88;
        if ts >= seal_start {
            let dt = ts - seal_start;
            for (k, &m) in [1.0f32, 1.25, 1.5, 2.0].iter().enumerate() {
                let dtn = dt - k as f32 * 0.08;
                if dtn >= 0.0 {
                    seal += (dtn * root * 2.0 * m * core::f32::consts::TAU).sin() * (-dtn * 3.5).exp() * 0.11;
                }
            }
        }

        // Low sub-boom right at climax onset (70%)!
        let mut boom = 0.0f32;
        let c_start = duration_s * 0.70;
        if ts >= c_start && ts < c_start + 1.2 {
            let dt = ts - c_start;
            let bf = if prof.temperament == Temperament::Whimsical { 190.0 - 90.0 * dt } else { 78.0 - 38.0 * dt };
            boom = (dt * bf * core::f32::consts::TAU).sin() * (-dt * 3.2).exp() * 0.28 * prof.energy.min(1.2);
        }

        // Smooth 0.75 s cosine tail fade-out so discover underscore never clips off abruptly.
        let tail_fade = if duration_s - ts < 0.75 {
            (((duration_s - ts) / 0.75).clamp(0.0, 1.0) * core::f32::consts::FRAC_PI_2).sin()
        } else {
            1.0
        };
        let l = soft_limit((pad * swell * env + air * 0.8 + motif + seal * 0.9 + boom) * vol * tail_fade);
        let r = soft_limit((pad * swell * env * 1.03 + air * 1.1 + motif * 0.95 + seal * 1.05 + boom) * vol * tail_fade);
        out[i * 2] = l;
        out[i * 2 + 1] = r;
    }
    let _ = Vec3::ZERO;
    out
}

/// Writes interleaved stereo `f32` samples as a standard 16-bit PCM WAV file.
pub fn encode_wav_i16(stereo: &[f32], sample_rate: u32) -> Vec<u8> {
    let n_samples = stereo.len();
    let data_bytes = (n_samples * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_bytes as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&2u16.to_le_bytes()); // stereo
    b.extend_from_slice(&sample_rate.to_le_bytes());
    b.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in stereo {
        let q = (s.clamp(-1.0, 1.0) * 32_767.0) as i16;
        b.extend_from_slice(&q.to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_and_discover_audio_render_finite_non_silent_waveforms() {
        let r = CastRecipe::from_catalog_index(3);
        let ev = CastShowEvent {
            show_id: 1,
            seed: 3,
            action: CastAction::Deploy,
            caster_id: 1,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "Rex_Character_BP_C".into(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: 1,
            level: 250,
            rune_stage: 5,
            is_shiny: true,
            book_tier: 3,
            target_pos: [400.0, 0.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 300.0,
            duration_ms: 1900,
            appear_ms: 820,
        };
        let pcm = synth_cast_stereo(&r, &ev, 0.85);
        assert!(pcm.len() > SAMPLE_RATE as usize * 2);
        let peak = pcm.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.15 && peak <= 1.0 && pcm.iter().all(|s| s.is_finite()), "peak={peak}");
        let wav = encode_wav_i16(&pcm, SAMPLE_RATE);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
    }
}
