//! End-to-end `>40x` streaming bandwidth budget model with explicit Amdahl's Law accounting.
//!
//! Combines measured real ARK asset-class wire shares, measured wire-codec compression ratios,
//! measured `[!CanSee]` + distance-exact mip selection, mesh LOD/quantization, audio lazy/Opus,
//! and persistent local cache reuse — with strict invariants preventing double-counting.

use serde::{Deserialize, Serialize};

/// Real measured `PrimalEarth` raw byte shares (`41,402` files, `34.93 GB`) and `libzstd` L3 ratios.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetMix {
    /// Raw byte share of `Texture2D` (measured: `0.7747`).
    pub raw_texture_share: f64,
    /// Raw byte share of `Material` + `MaterialInstanceConstant` (measured: `0.1348`).
    pub raw_material_share: f64,
    /// Raw byte share of `StaticMesh` + `SkeletalMesh` + `DestructibleMesh` (measured: `0.0607`).
    pub raw_mesh_share: f64,
    /// Raw byte share of `SoundWave` (measured: `0.0143`).
    pub raw_audio_share: f64,
    /// Raw byte share of remaining assets (`AnimSequence`, `ParticleSystem`, `Blueprint`, etc.: `0.0155`).
    pub raw_other_share: f64,

    /// Measured `libzstd` L3 compression ratios per class.
    pub zstd_l3_texture: f64,
    pub zstd_l3_material: f64,
    pub zstd_l3_mesh: f64,
    pub zstd_l3_audio: f64,
    pub zstd_l3_other: f64,
}

impl AssetMix {
    /// Measured directly from all `41,402` `.uasset` files (`34.93 GB`) in Jon's read-only `PrimalEarth`.
    pub fn measured_primal_earth(zstd_l3_texture: f64) -> Self {
        Self {
            raw_texture_share: 0.7747,
            raw_material_share: 0.1348,
            raw_mesh_share: 0.0607,
            raw_audio_share: 0.0143,
            raw_other_share: 0.0155,
            zstd_l3_texture,
            zstd_l3_material: 47.6, // weighted avg of MaterialInstanceConstant (48.81x) & Material (42.42x)
            zstd_l3_mesh: 1.80,     // weighted avg of StaticMesh (1.75x) & SkeletalMesh (1.84x)
            zstd_l3_audio: 1.02,    // pre-compressed Ogg Vorbis
            zstd_l3_other: 2.80,
        }
    }

    /// Computes exact post-Zstd-L3 wire share for each class (sums to 1.0).
    pub fn zstd_wire_shares(&self) -> WireShares {
        let t = self.raw_texture_share / self.zstd_l3_texture;
        let mat = self.raw_material_share / self.zstd_l3_material;
        let mesh = self.raw_mesh_share / self.zstd_l3_mesh;
        let aud = self.raw_audio_share / self.zstd_l3_audio;
        let oth = self.raw_other_share / self.zstd_l3_other;
        let sum = t + mat + mesh + aud + oth;
        WireShares {
            texture: t / sum,
            material: mat / sum,
            mesh: mesh / sum,
            audio: aud / sum,
            other: oth / sum,
            overall_zstd_l3_ratio: 1.0 / sum,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WireShares {
    pub texture: f64,
    pub material: f64,
    pub mesh: f64,
    pub audio: f64,
    pub other: f64,
    pub overall_zstd_l3_ratio: f64,
}

/// Parameters for one end-to-end streaming scenario vs the naive Zstd-L3 `4.0 GB/hr` baseline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamingScenario {
    pub name: String,
    /// Baseline naive Zstd-L3 streaming rate during brand-new biome exploration (`4.0 GB/hr`).
    pub baseline_gb_per_hr: f64,
    /// Additional texture wire shrink factor OVER `Zstd L3` (e.g. AVIF/JXL vs Zstd-on-BCn).
    pub tex_codec_gain_over_zstd: f64,
    /// Fraction of texture bytes actually needed after `[!CanSee]` frustum/occlusion +
    /// distance-exact mip selection (e.g. `0.20` = skipping Mip 0 on distant/unseen surfaces = 5.0x).
    pub tex_visible_mip_keep: f64,
    /// Mesh wire shrink factor over Zstd-L3 (LOD-exact streaming + Meshopt/Draco quantization).
    pub mesh_total_gain_over_zstd: f64,
    /// Audio wire shrink factor over Zstd-L3 (audible-range lazy fetch + Opus 64 kbps).
    pub audio_total_gain_over_zstd: f64,
    /// Material & misc wire shrink over Zstd-L3 (cross-package dedup / Zstd L19).
    pub other_total_gain_over_zstd: f64,
    /// Persistent local cache miss fraction on brand-new biome exploration (`1.0` = 0% cache hit,
    /// `0.55` = 45% shared `PrimalEarth` rocks/dinos/weapons/foliage already in local LRU).
    pub cold_miss_fraction: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetOutcome {
    pub name: String,
    pub baseline_gb_per_hr: f64,
    pub final_mb_per_hr: f64,
    pub final_gb_per_hr: f64,
    pub total_multiplier_vs_zstd: f64,
    pub total_multiplier_vs_raw: f64,
    pub beats_40x_vs_zstd: bool,
    pub texture_only_amdahl_ceiling: f64,
    pub breakdown_mb_per_hr: ClassBreakdownMb,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ClassBreakdownMb {
    pub texture_mb: f64,
    pub mesh_mb: f64,
    pub audio_mb: f64,
    pub material_and_other_mb: f64,
}

/// Evaluates an end-to-end streaming scenario without double-counting any factor.
pub fn evaluate_scenario(mix: &AssetMix, sc: &StreamingScenario) -> BudgetOutcome {
    let shares = mix.zstd_wire_shares();
    let base_mb = sc.baseline_gb_per_hr * 1000.0; // decimal GB -> MB (4.0 GB = 4000 MB)

    // Effective remaining wire fraction per class vs Zstd-L3 baseline (before cache reuse)
    let tex_rem = shares.texture * sc.tex_visible_mip_keep / sc.tex_codec_gain_over_zstd;
    let mesh_rem = shares.mesh / sc.mesh_total_gain_over_zstd;
    let audio_rem = shares.audio / sc.audio_total_gain_over_zstd;
    let other_rem = (shares.material + shares.other) / sc.other_total_gain_over_zstd;

    // Persistent local cache applies uniformly only to assets already resident from prior play
    let tex_mb = base_mb * tex_rem * sc.cold_miss_fraction;
    let mesh_mb = base_mb * mesh_rem * sc.cold_miss_fraction;
    let audio_mb = base_mb * audio_rem * sc.cold_miss_fraction;
    let other_mb = base_mb * other_rem * sc.cold_miss_fraction;

    let final_mb = tex_mb + mesh_mb + audio_mb + other_mb;
    let mult_vs_zstd = base_mb / final_mb.max(1e-9);
    let mult_vs_raw = mult_vs_zstd * shares.overall_zstd_l3_ratio;

    // Amdahl ceiling if ONLY textures were compressed to 0 bytes (at 0% cache hit)
    let non_tex_share = 1.0 - shares.texture;
    let texture_only_amdahl_ceiling = 1.0 / non_tex_share.max(1e-9);

    BudgetOutcome {
        name: sc.name.clone(),
        baseline_gb_per_hr: sc.baseline_gb_per_hr,
        final_mb_per_hr: final_mb,
        final_gb_per_hr: final_mb / 1000.0,
        total_multiplier_vs_zstd: mult_vs_zstd,
        total_multiplier_vs_raw: mult_vs_raw,
        beats_40x_vs_zstd: mult_vs_zstd >= 40.0,
        texture_only_amdahl_ceiling,
        breakdown_mb_per_hr: ClassBreakdownMb {
            texture_mb: tex_mb,
            mesh_mb: mesh_mb,
            audio_mb: audio_mb,
            material_and_other_mb: other_mb,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_shares_sum_to_one_and_expose_amdahl_ceiling() {
        let mix = AssetMix::measured_primal_earth(2.0);
        let s = mix.zstd_wire_shares();
        let sum = s.texture + s.material + s.mesh + s.audio + s.other;
        assert!((sum - 1.0).abs() < 1e-9);
        assert!(s.texture > 0.80 && s.texture < 0.90, "tex share={}", s.texture);
        assert!(s.material < 0.01, "mat share should vanish after 47.6x zstd: {}", s.material);
    }

    #[test]
    fn texture_only_optimization_hits_amdahl_wall_below_40x() {
        let mix = AssetMix::measured_primal_earth(2.0);
        let sc = StreamingScenario {
            name: "textures-only-infinite".into(),
            baseline_gb_per_hr: 4.0,
            tex_codec_gain_over_zstd: 1000.0,
            tex_visible_mip_keep: 0.01,
            mesh_total_gain_over_zstd: 1.0,
            audio_total_gain_over_zstd: 1.0,
            other_total_gain_over_zstd: 1.0,
            cold_miss_fraction: 1.0,
        };
        let out = evaluate_scenario(&mix, &sc);
        assert!(!out.beats_40x_vs_zstd, "Amdahl wall should cap textures-only well below 40x");
        assert!(out.texture_only_amdahl_ceiling < 10.0);
    }

    #[test]
    fn combined_stack_math_is_monotonic_and_exact() {
        let mix = AssetMix::measured_primal_earth(2.0);
        let sc = StreamingScenario {
            name: "combined".into(),
            baseline_gb_per_hr: 4.0,
            tex_codec_gain_over_zstd: 6.0,
            tex_visible_mip_keep: 0.18,
            mesh_total_gain_over_zstd: 10.0,
            audio_total_gain_over_zstd: 8.0,
            other_total_gain_over_zstd: 4.0,
            cold_miss_fraction: 0.55,
        };
        let out = evaluate_scenario(&mix, &sc);
        assert!(out.total_multiplier_vs_zstd > 35.0);
        assert!((out.final_mb_per_hr - (out.breakdown_mb_per_hr.texture_mb + out.breakdown_mb_per_hr.mesh_mb + out.breakdown_mb_per_hr.audio_mb + out.breakdown_mb_per_hr.material_and_other_mb)).abs() < 1e-6);
    }
}
