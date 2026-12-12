//! Exact UE5.8 `PostProcessTonemap` filmic pipeline (Mode B), transcribed from
//! the captured D3D12 shader (`af1b89e4…`, island-eH66g2 pass 461) rather than
//! the previous Hill-fit approximation. Verified against captured
//! `p460` HDR -> `p461` LDR: mean |sRGB error| 0.00027 (10-bit quantization).
//!
//! Pipeline: white-balance/black-clip (identity at defaults) ->
//! sRGB->AP0 -> RRT glow -> RRT red modifier -> AP0->ACEScg(AP1) ->
//! RRT saturation (0.96) -> log10 -> two chained piecewise-quadratic log
//! splines (UE's compiled FilmSlope/Toe/Shoulder tables) -> 10^y scaled by
//! 1/48-ish (`0.02084201*(v-0.02)`) -> blue correction (`lum^-0.0189`) ->
//! AP1->sRGB (ODT saturation folded in). Returns *linear* sRGB (the caller
//! applies the sRGB OETF), matching the existing LUT contract.
//!
//! Channel order: the pipeline is RGB->RGB as decoded. (Capture note: the
//! island-eH66g2 `p461` R10G10B10A2 raw readback is BGR-ordered — a staging
//! artifact — while its PNG and the p460 HDR raw are screen-true RGB; the CLI
//! compensates for the raw file in its `--ref-raw` path.)

use super::{json_num_any, mul3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmSettings {
    pub film_slope: f32,
    pub film_toe: f32,
    pub film_shoulder: f32,
    pub film_black_clip: f32,
    pub film_white_clip: f32,
    pub white_temp: f32,
    pub white_tint: f32,
}

impl Default for FilmSettings {
    fn default() -> Self {
        let (film_slope, film_toe, film_shoulder) = (0.88, 0.55, 0.26);
        let (film_black_clip, film_white_clip, white_temp, white_tint) = (0.0, 0.04, 6500.0, 0.0);
        Self {
            film_slope,
            film_toe,
            film_shoulder,
            film_black_clip,
            film_white_clip,
            white_temp,
            white_tint,
        }
    }
}

/// Parses snake_case or PascalCase post-process JSON (manual scan).
/// Note: slope/toe/shoulder/black-clip are baked into the captured UE spline
/// tables (ASA runs UE defaults); `film_white_clip` drives the stage-2
/// extension slope. White temp/tint apply as a kelvin ratio (identity at 6500/0).
pub fn parse_film_settings_json(text: &str) -> FilmSettings {
    let d = FilmSettings::default();
    let f = |keys: &[&str], def: f32| {
        json_num_any(text, keys)
            .map(|v| v as f32)
            .filter(|v: &f32| v.is_finite())
            .unwrap_or(def)
    };
    FilmSettings {
        film_slope: f(&["film_slope", "FilmSlope"], d.film_slope),
        film_toe: f(&["film_toe", "FilmToe"], d.film_toe),
        film_shoulder: f(&["film_shoulder", "FilmShoulder"], d.film_shoulder),
        film_black_clip: f(&["film_black_clip", "FilmBlackClip"], d.film_black_clip),
        film_white_clip: f(&["film_white_clip", "FilmWhiteClip"], d.film_white_clip),
        white_temp: f(&["white_temp", "WhiteTemp"], d.white_temp),
        white_tint: f(&["white_tint", "WhiteTint"], d.white_tint),
    }
}

fn kelvin_rgb(kelvin: f32) -> [f32; 3] {
    let c = |v: f32| v.clamp(0.0, 1.0).powf(2.2);
    match kelvin.clamp(1000.0, 20000.0) / 100.0 {
        t if t <= 19.0 => [c(1.0), c((99.47 * t.ln() - 161.12) / 255.0), c(0.0)],
        t if t <= 66.0 => [
            c(1.0),
            c((99.47 * t.ln() - 161.12) / 255.0),
            c((138.52 * t.ln() - 305.04) / 255.0),
        ],
        t => [
            c(329.7 * (t - 60.0).powf(-0.1332) / 255.0),
            c(288.12 * (t - 60.0).powf(-0.07551) / 255.0),
            c(1.0),
        ],
    }
}

// sRGB -> AP0 (shader M1; rows sum to 1, white-preserving).
const SRGB_TO_AP0: [[f32; 3]; 3] = [
    [0.43963298201560974, 0.38298869132995605, 0.1773783266544342],
    [0.08977644145488739, 0.8134394288063049, 0.09678412973880768],
    [0.017541170120239258, 0.11154655367136002, 0.8709122538566589],
];
// AP0 -> ACEScg (AP1).
const AP0_TO_AP1: [[f32; 3]; 3] = [
    [1.4514392614364624, -0.2365107536315918, -0.21492856740951538],
    [-0.07655377686023712, 1.17622971534729, -0.09967592358589172],
    [0.008316148072481155, -0.006032449658960104, 0.9977163076400757],
];
// RRT saturation: 0.96 desaturation toward AP1 luma (0.27223, 0.67408, 0.05369).
const RRT_SAT: [[f32; 3]; 3] = [
    [0.970889151096344, 0.02696327120065689, 0.0021475807297974825],
    [0.010889148339629173, 0.9869632720947266, 0.0021475807297974825],
    [0.010889148339629173, 0.02696327120065689, 0.96214759349823],
];
// AP1 -> sRGB with ODT saturation (0.93) folded in.
const AP1_TO_SRGB_ODT: [[f32; 3]; 3] = [
    [1.6047533750534058, -0.531080961227417, -0.07367248833179474],
    [-0.10208246111869812, 1.108134150505066, -0.006051670294255018],
    [-0.003267111722379923, -0.07275542616844177, 1.0760225057601929],
];

// Stage-1 log spline: 8 quadratic segments over log10 breakpoints.
const S1_BP: [f32; 9] = [
    -5.2601776, -3.7550275, -2.2498775, -0.7447275, 1.0614525, 1.9657348, 2.8676324, 3.7752604, 4.6738124,
];
const S1_A: [f32; 8] = [
    0.1859704, 0.4037789, -0.0748505, -0.1858337, -0.1921294, -0.1931468, -0.0501051, -0.0511224,
];
const S1_B: [f32; 8] = [
    0.0, 0.5598269, 1.7753224, 1.55, 0.8787017, 0.5312232, 0.1828259, 0.0918723,
];
const S1_C: [f32; 8] = [
    -4.0, -3.5786884, -1.8213133, 0.6812412, 2.8745775, 3.5120625, 3.8340621, 3.958724,
];
// Stage-2 log spline: 14 quadratic segments.
const S2_BP: [f32; 15] = [
    -2.5406237, -2.0803573, -1.6200908, -1.1598244, -0.699558, -0.2392916, 0.2209748, 0.6812412, 1.0128464, 1.3444514,
    1.6760565, 2.0076616, 2.3392665, 2.6708717, 3.0024767,
];
const S2_A: [f32; 14] = [
    0.5217727, 0.0654487, 0.2726047, 0.1239113, 0.0858646, -0.0171163, 0.0338417, -0.194835, -0.201689, -0.4769833,
    -0.2760046, -0.1391391, -0.0922631, -0.0665909,
];
const S2_B: [f32; 14] = [
    0.0, 0.4803088, 0.5405565, 0.7914981, 0.9055625, 0.9846037, 0.9688476, 1.0, 0.8707834, 0.7370213, 0.4206811,
    0.2376321, 0.1453536, 0.0841638,
];
const S2_C: [f32; 14] = [
    -1.69897, -1.5884351, -1.3535, -1.04695, -0.6564, -0.22141, 0.228144, 0.6812412, 0.9914219, 1.258, 1.44995, 1.5591,
    1.6226, 1.6606545,
];
const S2_LO_Y: f32 = -1.6989699602127075;
const S2_HI_Y: f32 = 1.6812411546707153;
const OUT_SCALE: f32 = 0.020842017605900764;
const OUT_OFF: f32 = 0.0004168403393123299;

fn segment(bp: &[f32], x: f32) -> usize {
    bp.iter().filter(|&&b| b <= x).count().saturating_sub(1)
}

fn spline_stage1(x: f32) -> f32 {
    if x <= S1_BP[0] {
        return -4.0;
    }
    if x >= S1_BP[8] {
        return 4.0;
    }
    let seg = segment(&S1_BP, x).min(7);
    let d = x - S1_BP[seg];
    S1_C[seg] + S1_B[seg] * d + S1_A[seg] * d * d
}

fn spline_stage2(x: f32, white_clip: f32) -> f32 {
    if x <= S2_BP[0] {
        return S2_LO_Y;
    }
    if x >= S2_BP[14] {
        return S2_HI_Y + white_clip * (x - S2_BP[14]);
    }
    let seg = segment(&S2_BP, x).min(13);
    let d = x - S2_BP[seg];
    S2_C[seg] + S2_B[seg] * d + S2_A[seg] * d * d
}

/// ACES RRT glow module (as compiled in UE5.8): saturation-windowed lift
/// gated by luminance (`avg > 0.16` disables it entirely).
fn glow_fwd(c: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = c;
    let spr = ((b - g) * (b - g) + (g - r) * (g - r) + (r - b) * (r - b)).sqrt();
    let t = r + g + b + 1.75 * spr;
    if t == 0.0 {
        return c;
    }
    let avg = t / 3.0;
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let sat = (mx.max(1e-10) - mn.max(1e-10)) / mx.max(0.01);
    let u = (sat - 0.4) * 5.0;
    let w = (1.0 - 0.5 * u.abs()).max(0.0);
    let sgn = if u > 0.0 {
        1.0
    } else if u < 0.0 {
        -1.0
    } else {
        0.0
    };
    let amt0 = 0.025 * (1.0 + sgn * (1.0 - w * w));
    let amt1 = if avg > 0.05333333 {
        amt0 * (0.24 / t - 0.5)
    } else {
        amt0
    };
    let amt = if avg > 0.16 { 0.0 } else { amt1 };
    c.map(|v| v * (1.0 + amt))
}

/// ACES RRT red modifier (as compiled in UE5.8): hue-angle cubic adjustment
/// of channel 0, weighted by saturation and `(0.03 - R)`.
fn red_modifier_fwd(c: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = c;
    let num = 1.7320507764816284 * (g - b);
    let den = 2.0 * r - g - b;
    let h = if den == 0.0 && num < 0.0 {
        -0.6666667461395264
    } else if den == 0.0 && num >= 0.0 {
        4.6666669845581055
    } else {
        let a = (num / den).atan();
        let mut ang = a;
        if den < 0.0 && num >= 0.0 {
            ang = a + core::f32::consts::PI;
        }
        if den < 0.0 && num < 0.0 {
            ang = a - core::f32::consts::PI;
        }
        ang * 1.6976526975631714 + 2.0
    };
    let hc = h.clamp(0.0, 4.0);
    let seg = hc.min(3.0) as i32;
    let t = hc - seg as f32;
    let s1 = if seg == 1 { 1.0 } else { 0.0 };
    let s2 = if seg == 2 { 1.0 } else { 0.0 };
    let s3 = if seg == 3 { 1.0 } else { 0.0 };
    let d338 = s1 * 0.75;
    let d340 = s1 * 0.25;
    let d345 = s1 + 0.5;
    let d346 = -1.5 - d338;
    let d348 = 1.0 - d340;
    let c0 = d345 * s2 + (0.25 - s1);
    let c1 = d346 * s2 + d338;
    let c2 = d338 - d338 * s2;
    let c3 = d348 * s2 + d340;
    let k0 = (-0.25 - c0) * s3 + c0;
    let k1 = (0.75 - c1) * s3 + c1;
    let k2 = (-0.75 - c2) * s3 + c2;
    let k3 = (0.25 - c3) * s3 + c3;
    let hadj = k0 * t * t * t + k1 * t * t + k2 * t + k3;
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let sat2 = (mx.max(1e-10) - mn.max(1e-10)) / mx.max(0.01);
    let r3 = r + hadj * 0.18 * sat2 * (0.03 - r);
    [r3.max(0.0), g.max(0.0), b.max(0.0)]
}

/// Exact UE5.8 filmic tonemap (Mode B): linear sRGB in -> linear sRGB out
/// (pre-sRGB-OETF; the existing LUT apply path encodes once).
#[must_use]
pub fn film_tonemap(rgb: [f32; 3], pp: &FilmSettings) -> [f32; 3] {
    // White balance + black clip (identity at UE defaults 6500 K / tint 0 / clip 0).
    // The captured shader's signed-power pre-stage uses exponent 1.0 (identity).
    let (tint, ref_tint) = (kelvin_rgb(pp.white_temp), kelvin_rgb(6500.0));
    let mut x = [0f32; 3];
    for i in 0..3 {
        x[i] = (rgb[i].max(0.0) - pp.film_black_clip).max(0.0) * (tint[i] / ref_tint[i].max(1e-4));
    }
    x[1] *= 1.0 + pp.white_tint;
    let wc = pp.film_white_clip.clamp(0.0, 0.9);
    let c = mul3(SRGB_TO_AP0, x);
    let c = red_modifier_fwd(glow_fwd(c));
    let c = mul3(AP0_TO_AP1, c).map(|v| v.max(0.0));
    let c = mul3(RRT_SAT, c);
    let mut v = [0f32; 3];
    let mut out = [0f32; 3];
    for i in 0..3 {
        let lg = c[i].max(1.1754943508222875e-38).log10();
        v[i] = 10f32.powf(spline_stage2(spline_stage1(lg), wc));
        out[i] = v[i] * OUT_SCALE - OUT_OFF;
    }
    // Blue correction: scale by luminance^(-0.0189).
    let lum =
        (v[0] * 0.005673795938491821 + v[1] * 0.014049223624169827 + v[2] * 0.001118997810408473 - OUT_OFF).max(1e-10);
    let f = lum.powf(-0.018899977207183838);
    mul3(AP1_TO_SRGB_ODT, out.map(|o| o * f))
}
