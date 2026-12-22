//! Real ARK cooked `USoundWave` Ogg Vorbis extraction + subtle layered magic audio synthesis
//! for studio clip export (`ffmpeg` muxes the embedded real Dodo `.ogg` cues directly!).

use ark_mesh_preview::Content;
use std::path::Path;

/// Extracts the embedded `OggS` Vorbis stream straight out of a cooked UE4.5 `USoundWave` `.uasset`.
pub fn extract_uasset_ogg(content: &Content, game_path: &str) -> Result<Vec<u8>, String> {
    let file = content.file(game_path)?;
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let start = bytes
        .windows(4)
        .position(|w| w == b"OggS")
        .ok_or_else(|| format!("{game_path}: no embedded OggS Vorbis stream"))?;
    // Trim trailing Unreal padding after the last OggS page CRC if any by scanning pages.
    let mut pos = start;
    while pos + 27 <= bytes.len() && &bytes[pos..pos + 4] == b"OggS" {
        let segs = bytes[pos + 26] as usize;
        let hdr_end = pos + 27 + segs;
        if hdr_end > bytes.len() {
            break;
        }
        let body: usize = bytes[pos + 27..hdr_end].iter().map(|&b| b as usize).sum();
        let next = hdr_end + body;
        if next > bytes.len() {
            break;
        }
        let eos = bytes[pos + 5] & 0x04 != 0;
        pos = next;
        if eos {
            break;
        }
    }
    Ok(bytes[start..pos].to_vec())
}

/// Writes a warm stereo 48 kHz WAV bed (earth rumble, stone carving resonance, golden chime peak)
/// so `ffmpeg` can mix it right under ARK's real decoded Dodo `.ogg` vocalizations!
pub fn write_magic_bed_wav(path: &Path, duration_s: f32) -> Result<(), String> {
    let sr = 48_000u32;
    let total = (duration_s * sr as f32).round() as usize;
    let mut samples: Vec<i16> = Vec::with_capacity(total * 2);

    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut noise = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng as f64 / u64::MAX as f64 * 2.0 - 1.0) as f32
    };
    let mut lp = 0.0f32;
    let mut lp2 = 0.0f32;

    for i in 0..total {
        let t = i as f32 / sr as f32;
        let p = (t / duration_s.max(0.1)).clamp(0.0, 1.0);

        // Low ground-crack rumble (0.04..0.75)
        let n = noise();
        lp += 0.015 * (n - lp);
        lp2 += 0.045 * (lp - lp2);
        let crack_env = ((-((p - 0.16) / 0.11).powi(2)).exp() * 0.75
            + (-((p - 0.56) / 0.10).powi(2)).exp() * 0.95)
            * (1.0 - p * 0.4);
        let rumble = lp2 * 1.9 * crack_env;

        // Warm rune harmonic drone (D3 + A3 + F#4 rising gently as rings lock in)
        let drone_env = (p / 0.18).min(1.0) * (1.0 - ((p - 0.88) / 0.12).clamp(0.0, 1.0));
        let f0 = 146.83 * (1.0 + 0.015 * p);
        let d_l = (t * f0 * std::f32::consts::TAU).sin() * 0.09
            + (t * f0 * 1.5 * std::f32::consts::TAU).sin() * 0.055;
        let d_r = (t * (f0 + 0.45) * std::f32::consts::TAU).sin() * 0.09
            + (t * (f0 * 1.5 - 0.35) * std::f32::consts::TAU).sin() * 0.055;

        // Crisp crystalline ring chime when the carved emblem locks in (~p=0.58)
        let chime_dt = (p - 0.58) * duration_s;
        let chime = if chime_dt > 0.0 {
            let env = (-chime_dt * 1.35).exp() * (1.0 - (-chime_dt * 45.0).exp());
            ((chime_dt * 587.33 * std::f32::consts::TAU).sin() * 0.18
                + (chime_dt * 880.00 * std::f32::consts::TAU).sin() * 0.12
                + (chime_dt * 1174.66 * std::f32::consts::TAU).sin() * 0.08)
                * env
        } else {
            0.0
        };

        // Subtle stone-scrape ticks as each stage layer carves in
        let mut tick = 0.0f32;
        for mark in [0.16, 0.28, 0.40, 0.52] {
            let dt = (p - mark) * duration_s;
            if (0.0..0.35).contains(&dt) {
                tick += (dt * 392.0 * (1.0 + mark) * std::f32::consts::TAU).sin() * (-dt * 14.0).exp() * 0.09;
            }
        }

        let l = (rumble + d_l * drone_env + chime + tick).clamp(-0.92, 0.92);
        let r = (rumble + d_r * drone_env + chime * 0.95 + tick * 1.05).clamp(-0.92, 0.92);
        samples.push((l * 32767.0) as i16);
        samples.push((r * 32767.0) as i16);
    }

    let data_bytes = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&(sr * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, wav).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_bed_writes_valid_stereo_wav_header() {
        let p = std::env::temp_dir().join(format!("ark-studio-bed-{}.wav", std::process::id()));
        write_magic_bed_wav(&p, 0.25).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + (48_000 / 4) * 4);
    }
}
