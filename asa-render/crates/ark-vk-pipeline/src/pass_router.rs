//! Pass-by-pass real-shader cutover router (`pass_router`).
//!
//! Enforces the Sol Audit rule: cut over UE5 RDG passes to Vulkan 1.3 only when the exact pass
//! signature, PSO/shader SHA-256, `spirv-val` check, and `ark-render-lint E010` pixel-exact
//! receipt hash all verify. Any unknown PSO, unsupported shader feature, failed SPIR-V validation,
//! missing/mismatched `E010` receipt, or runtime execution error fails closed back to
//! [`PassEligibility::NativeOnly`] with an explicit typed [`NativeFallbackReason`] — never
//! silently substituting a synthetic/fallback shader.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use ark_dxil_vk::dxil_container::{sha256_hex, ShaderStage};
use ark_dxil_vk::translator::TranslatedShader;
use ark_dxil_vk::validate::validate_spirv;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::abi::PASS_RECEIPT_SCHEMA_VERSION;
use crate::abi::{NativeFallbackReasonC, PassEligibilityC};
use crate::manifest::ManifestPsoKind;
use crate::readback::E010VerificationSummary;

/// Shader features currently unsupported for direct Vulkan 1.3 cutover (fail closed to D3D12).
pub const UNSUPPORTED_SHADER_FEATURES: &[&str] = &[
    "RayTracingTier1_1",
    "WorkGraphs",
    "MeshShaders",
    "AmplificationShaders",
    "Barycentrics",
    "ShadingRate",
];

/// Per-RDG-pass execution eligibility state.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PassEligibility {
    /// Execute exclusively on native D3D12 (fail-closed default).
    NativeOnly = 0,
    /// Run real SPIR-V on Vulkan in parallel to prove `E010` parity; native D3D12 owns output.
    ShadowVerify = 1,
    /// Proven pixel-exact under the strict `E010` contract (`failing_tiles == 0`,
    /// `ssim >= 0.999`, `delta_e_mean <= 0.05`, bound receipt hash; Phase 2 · Track 3f):
    /// Vulkan 1.3 owns and replaces the native D3D12 pass output.
    PixelExactCutover = 2,
}

impl PassEligibility {
    #[must_use]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::NativeOnly),
            1 => Some(Self::ShadowVerify),
            2 => Some(Self::PixelExactCutover),
            _ => None,
        }
    }
}

/// Explicit typed reason why a pass routed (or demoted) back to [`PassEligibility::NativeOnly`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NativeFallbackReason {
    None = 0,
    UnknownPso = 1,
    UnsupportedShaderFeature = 2,
    SpirvValidationFailed = 3,
    MissingE010Receipt = 4,
    E010NotPixelExact = 5,
    E010ReceiptHashMismatch = 6,
    PassPolicyNativeOnly = 7,
    PsoTranslationFailed = 8,
    PipelineCreationFailed = 9,
    ExecutionFailed = 10,
    ShaderHashMismatch = 11,
    UnboundRealResource = 12,
}

impl NativeFallbackReason {
    #[must_use]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::UnknownPso),
            2 => Some(Self::UnsupportedShaderFeature),
            3 => Some(Self::SpirvValidationFailed),
            4 => Some(Self::MissingE010Receipt),
            5 => Some(Self::E010NotPixelExact),
            6 => Some(Self::E010ReceiptHashMismatch),
            7 => Some(Self::PassPolicyNativeOnly),
            8 => Some(Self::PsoTranslationFailed),
            9 => Some(Self::PipelineCreationFailed),
            10 => Some(Self::ExecutionFailed),
            11 => Some(Self::ShaderHashMismatch),
            12 => Some(Self::UnboundRealResource),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UnknownPso => "unknown_pso",
            Self::UnsupportedShaderFeature => "unsupported_shader_feature",
            Self::SpirvValidationFailed => "spirv_validation_failed",
            Self::MissingE010Receipt => "missing_e010_receipt",
            Self::E010NotPixelExact => "e010_not_pixel_exact",
            Self::E010ReceiptHashMismatch => "e010_receipt_hash_mismatch",
            Self::PassPolicyNativeOnly => "pass_policy_native_only",
            Self::PsoTranslationFailed => "pso_translation_failed",
            Self::PipelineCreationFailed => "pipeline_creation_failed",
            Self::ExecutionFailed => "execution_failed",
            Self::ShaderHashMismatch => "shader_hash_mismatch",
            Self::UnboundRealResource => "unbound_real_resource",
        }
    }
}

// Compile-time guarantee that `pass_router` serde enums match the shared `'ARKV'` C-ABI discriminants 1:1.
const _: () = {
    assert!(PassEligibility::NativeOnly as u32 == PassEligibilityC::NativeOnly as u32);
    assert!(PassEligibility::ShadowVerify as u32 == PassEligibilityC::ShadowVerify as u32);
    assert!(PassEligibility::PixelExactCutover as u32 == PassEligibilityC::PixelExactCutover as u32);

    assert!(NativeFallbackReason::None as u32 == NativeFallbackReasonC::None as u32);
    assert!(NativeFallbackReason::UnknownPso as u32 == NativeFallbackReasonC::UnknownPso as u32);
    assert!(
        NativeFallbackReason::UnsupportedShaderFeature as u32 == NativeFallbackReasonC::UnsupportedShaderFeature as u32
    );
    assert!(NativeFallbackReason::SpirvValidationFailed as u32 == NativeFallbackReasonC::SpirvValidationFailed as u32);
    assert!(NativeFallbackReason::MissingE010Receipt as u32 == NativeFallbackReasonC::MissingE010Receipt as u32);
    assert!(NativeFallbackReason::E010NotPixelExact as u32 == NativeFallbackReasonC::E010NotPixelExact as u32);
    assert!(
        NativeFallbackReason::E010ReceiptHashMismatch as u32 == NativeFallbackReasonC::E010ReceiptHashMismatch as u32
    );
    assert!(NativeFallbackReason::PassPolicyNativeOnly as u32 == NativeFallbackReasonC::PassPolicyNativeOnly as u32);
    assert!(NativeFallbackReason::PsoTranslationFailed as u32 == NativeFallbackReasonC::PsoTranslationFailed as u32);
    assert!(
        NativeFallbackReason::PipelineCreationFailed as u32 == NativeFallbackReasonC::PipelineCreationFailed as u32
    );
    assert!(NativeFallbackReason::ExecutionFailed as u32 == NativeFallbackReasonC::ExecutionFailed as u32);
    assert!(NativeFallbackReason::ShaderHashMismatch as u32 == NativeFallbackReasonC::ShaderHashMismatch as u32);
    assert!(NativeFallbackReason::UnboundRealResource as u32 == NativeFallbackReasonC::UnboundRealResource as u32);
};

/// Canonical RDG pass signature binding cutover policy & `E010` receipts to one exact pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassSignature {
    pub pass_path: String,
    pub kind: ManifestPsoKind,
    pub rt_dxgi_formats: Vec<u32>,
    pub dsv_dxgi_format: Option<u32>,
    pub sample_count: u32,
}

impl PassSignature {
    #[must_use]
    pub fn graphics(
        pass_path: impl Into<String>,
        rt_dxgi_formats: &[u32],
        dsv_dxgi_format: Option<u32>,
        sample_count: u32,
    ) -> Self {
        Self {
            pass_path: pass_path.into(),
            kind: ManifestPsoKind::Graphics,
            rt_dxgi_formats: rt_dxgi_formats.to_vec(),
            dsv_dxgi_format,
            sample_count: sample_count.max(1),
        }
    }

    #[must_use]
    pub fn compute(pass_path: impl Into<String>) -> Self {
        Self {
            pass_path: pass_path.into(),
            kind: ManifestPsoKind::Compute,
            rt_dxgi_formats: Vec::new(),
            dsv_dxgi_format: None,
            sample_count: 1,
        }
    }

    /// Deterministic canonical signature string (`<pass_path>#<sha256_prefix>`).
    #[must_use]
    pub fn canonical_id(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"ark-rdg-pass-sig-v1:");
        h.update(self.pass_path.as_bytes());
        let kind_tag = match self.kind {
            ManifestPsoKind::Graphics => b"|gfx".as_slice(),
            ManifestPsoKind::Compute => b"|cs".as_slice(),
            ManifestPsoKind::Mesh => b"|ms".as_slice(),
        };
        h.update(kind_tag);
        for &fmt in &self.rt_dxgi_formats {
            h.update(b"|rt=");
            h.update(fmt.to_le_bytes());
        }
        if let Some(dsv) = self.dsv_dxgi_format {
            h.update(b"|dsv=");
            h.update(dsv.to_le_bytes());
        }
        h.update(b"|msaa=");
        h.update(self.sample_count.to_le_bytes());
        let hex: String = h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
        format!("{}#{hex}", self.pass_path)
    }
}

/// Cryptographic composite key binding an RDG pass cutover decision to exact shaders & E010 proof.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PassCutoverKey {
    pub pass_signature: String,
    pub pso_hash: String,
    pub shader_sha256: String,
    pub e010_receipt_hash: String,
}

/// Verified `ark-render-lint E010` (or bit-exact compute) receipt authorizing `PixelExactCutover`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E010ReceiptRecord {
    pub receipt_hash: String,
    pub pass_signature: String,
    pub pso_hash: String,
    pub spirv_sha256: String,
    pub pixel_exact: bool,
    pub delta_e_mean: f64,
    pub delta_e_max: f64,
    pub ssim: f64,
    pub failing_tile_count: usize,
    pub reference_png: Option<String>,
    pub vulkan_png: Option<String>,
}

/// Maximum mean ΔE for an E010 receipt to authorize `PixelExactCutover`
/// (strict `ark-render-lint E010` contract; Phase 2 · Track 3f).
pub const E010_MAX_DELTA_E_MEAN: f64 = 0.05;
/// Minimum SSIM for an E010 receipt to authorize `PixelExactCutover`.
pub const E010_MIN_SSIM: f64 = 0.999;

/// Strict-E010 pixel-exact metric predicate shared by receipt construction and
/// validation: finite metrics, `0` failing tiles, SSIM and mean ΔE inside the
/// strict E010 envelope. Bit-exact receipts (ΔE 0 / SSIM 1.0) still pass.
#[must_use]
pub fn e010_metrics_pixel_exact(delta_e_mean: f64, delta_e_max: f64, ssim: f64, failing_tiles: usize) -> bool {
    delta_e_mean.is_finite()
        && delta_e_max.is_finite()
        && ssim.is_finite()
        && (0.0..=E010_MAX_DELTA_E_MEAN).contains(&delta_e_mean)
        && ssim >= E010_MIN_SSIM
        && failing_tiles == 0
}

impl E010ReceiptRecord {
    /// Deterministic SHA-256 binding `(pass_signature, pso_hash, spirv_sha256, E010 metrics)`.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn compute_hash(
        pass_signature: &str,
        pso_hash: &str,
        spirv_sha256: &str,
        pixel_exact: bool,
        delta_e_mean: f64,
        delta_e_max: f64,
        ssim: f64,
        failing_tile_count: usize,
    ) -> String {
        let mut h = Sha256::new();
        h.update(b"ark-e010-receipt-v1|");
        h.update(pass_signature.as_bytes());
        h.update(b"|");
        h.update(pso_hash.as_bytes());
        h.update(b"|");
        h.update(spirv_sha256.as_bytes());
        h.update([u8::from(pixel_exact)]);
        h.update(delta_e_mean.to_bits().to_le_bytes());
        h.update(delta_e_max.to_bits().to_le_bytes());
        h.update(ssim.to_bits().to_le_bytes());
        h.update((failing_tile_count as u64).to_le_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[must_use]
    pub fn from_e010_summary(
        pass_signature: impl Into<String>,
        pso_hash: impl Into<String>,
        spirv_sha256: impl Into<String>,
        summary: &E010VerificationSummary,
    ) -> Self {
        let (pass_signature, pso_hash, spirv_sha256) = (pass_signature.into(), pso_hash.into(), spirv_sha256.into());
        // Aligned with the strict E010 contract (Track 3f): do NOT require the
        // summary's bit-exact `pixel_exact` flag (ΔE == 0.0 / SSIM == 1.0) —
        // real hardware passes E010 at ΔE 0.0014 / SSIM 0.9999 / 0 tiles.
        let pixel_exact = summary.passed
            && e010_metrics_pixel_exact(
                summary.delta_e_mean,
                summary.delta_e_max,
                summary.ssim,
                summary.failing_tile_count,
            );
        let receipt_hash = Self::compute_hash(
            &pass_signature,
            &pso_hash,
            &spirv_sha256,
            pixel_exact,
            summary.delta_e_mean,
            summary.delta_e_max,
            summary.ssim,
            summary.failing_tile_count,
        );
        Self {
            receipt_hash,
            pass_signature,
            pso_hash,
            spirv_sha256,
            pixel_exact,
            delta_e_mean: summary.delta_e_mean,
            delta_e_max: summary.delta_e_max,
            ssim: summary.ssim,
            failing_tile_count: summary.failing_tile_count,
            reference_png: Some(summary.reference_png.clone()),
            vulkan_png: Some(summary.vulkan_png.clone()),
        }
    }

    #[must_use]
    pub fn from_compute_verification(
        pass_signature: impl Into<String>,
        pso_hash: impl Into<String>,
        spirv_sha256: impl Into<String>,
        assertions_checked: usize,
        max_abs_error: f64,
    ) -> Self {
        let (pass_signature, pso_hash, spirv_sha256) = (pass_signature.into(), pso_hash.into(), spirv_sha256.into());
        let exact = assertions_checked > 0 && max_abs_error.is_finite() && max_abs_error == 0.0;
        let (delta_e_mean, delta_e_max, ssim, failing_tile_count) = if exact {
            (0.0, 0.0, 1.0, 0)
        } else {
            let err = max_abs_error.abs().max(1.0);
            (err, err, 0.0, 1)
        };
        let receipt_hash = Self::compute_hash(
            &pass_signature,
            &pso_hash,
            &spirv_sha256,
            exact,
            delta_e_mean,
            delta_e_max,
            ssim,
            failing_tile_count,
        );
        Self {
            receipt_hash,
            pass_signature,
            pso_hash,
            spirv_sha256,
            pixel_exact: exact,
            delta_e_mean,
            delta_e_max,
            ssim,
            failing_tile_count,
            reference_png: None,
            vulkan_png: None,
        }
    }

    /// Strict fail-closed check verifying `pixel_exact` AND cryptographic binding.
    pub fn validate_for(
        &self,
        pass_signature: &str,
        pso_hash: &str,
        spirv_sha256: &str,
    ) -> Result<(), NativeFallbackReason> {
        if self.receipt_hash.is_empty() {
            return Err(NativeFallbackReason::MissingE010Receipt);
        }
        let metrics_exact = self.pixel_exact
            && e010_metrics_pixel_exact(self.delta_e_mean, self.delta_e_max, self.ssim, self.failing_tile_count);
        if !metrics_exact {
            return Err(NativeFallbackReason::E010NotPixelExact);
        }
        if self.pass_signature != pass_signature || self.pso_hash != pso_hash || self.spirv_sha256 != spirv_sha256 {
            return Err(NativeFallbackReason::E010ReceiptHashMismatch);
        }
        let expected = Self::compute_hash(
            pass_signature,
            pso_hash,
            spirv_sha256,
            self.pixel_exact,
            self.delta_e_mean,
            self.delta_e_max,
            self.ssim,
            self.failing_tile_count,
        );
        if self.receipt_hash != expected {
            return Err(NativeFallbackReason::E010ReceiptHashMismatch);
        }
        Ok(())
    }
}

/// Deterministic combined SHA-256 across ordered `(stage_label, hash_hex)` pairs.
#[must_use]
pub fn combine_stage_hashes(stages: &[(&str, &str)]) -> String {
    let mut h = Sha256::new();
    h.update(b"ark-stage-hashes-v1:");
    for (stage, hash) in stages {
        h.update(stage.as_bytes());
        h.update(b"=");
        h.update(hash.as_bytes());
        h.update(b";");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Compute SHA-256 hex digest of a translated SPIR-V binary word stream.
#[must_use]
pub fn spirv_words_sha256(words: &[u32]) -> String {
    sha256_hex(bytemuck::cast_slice(words))
}

/// Inspect a translated shader's reflection flags for features not yet supported for cutover.
#[must_use]
pub fn detect_unsupported_features(shader: &TranslatedShader) -> Vec<String> {
    let mut unsupported: Vec<String> = shader
        .reflection
        .feature_names
        .iter()
        .filter(|f| UNSUPPORTED_SHADER_FEATURES.iter().any(|u| *u == f.as_str()))
        .cloned()
        .collect();
    if matches!(
        shader.reflection.stage,
        ShaderStage::Mesh | ShaderStage::Amplification | ShaderStage::Library
    ) {
        unsupported.push(format!("unsupported_stage:{:?}", shader.reflection.stage));
    }
    unsupported
}

/// Registered PSO metadata tracked by [`PassCutoverRouter`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredPsoEntry {
    pub pso_hash: String,
    pub kind: ManifestPsoKind,
    pub dxil_sha256: String,
    pub spirv_sha256: String,
    pub spirv_valid: bool,
    pub pso_translated: bool,
    pub pipeline_ready: bool,
    #[serde(default)]
    pub deferred: bool,
    pub unsupported_features: Vec<String>,
    pub validation_detail: Option<String>,
}

impl RegisteredPsoEntry {
    /// Build a [`RegisteredPsoEntry`] from real `ark-dxil-vk` translated shaders, running
    /// `validate_spirv` and unsupported-feature checks immediately.
    #[must_use]
    pub fn from_translated_shaders(
        pso_hash: impl Into<String>,
        kind: ManifestPsoKind,
        stages: &[(&str, &TranslatedShader)],
        run_spirv_val: bool,
    ) -> Self {
        let mut dxil_pairs: Vec<(&str, &str)> = Vec::with_capacity(stages.len());
        let mut spv_hashes: Vec<(&str, String)> = Vec::with_capacity(stages.len());
        let mut unsupported_features = Vec::new();
        let mut all_valid = !stages.is_empty();
        let mut val_errors = Vec::new();

        if kind == ManifestPsoKind::Mesh {
            unsupported_features.push("mesh_shader_pipeline".to_owned());
        }
        for &(label, shader) in stages {
            dxil_pairs.push((label, shader.reflection.sha256.as_str()));
            spv_hashes.push((label, spirv_words_sha256(&shader.spirv)));
            unsupported_features.extend(detect_unsupported_features(shader));
            if run_spirv_val {
                let rep = validate_spirv(&shader.spirv, false);
                if !rep.valid {
                    all_valid = false;
                    val_errors.push(format!("{label}: {} ({:?})", rep.validator, rep.message));
                }
            }
        }
        let spv_refs: Vec<(&str, &str)> = spv_hashes.iter().map(|(l, s)| (*l, s.as_str())).collect();
        let dxil_sha256 = if dxil_pairs.len() == 1 {
            dxil_pairs[0].1.to_owned()
        } else {
            combine_stage_hashes(&dxil_pairs)
        };
        let spirv_sha256 = if spv_refs.len() == 1 {
            spv_refs[0].1.to_owned()
        } else {
            combine_stage_hashes(&spv_refs)
        };
        Self {
            pso_hash: pso_hash.into(),
            kind,
            dxil_sha256,
            spirv_sha256,
            spirv_valid: all_valid,
            pso_translated: unsupported_features.is_empty(),
            pipeline_ready: all_valid && unsupported_features.is_empty(),
            deferred: false,
            unsupported_features,
            validation_detail: (!val_errors.is_empty()).then(|| val_errors.join("; ")),
        }
    }

    /// Lightweight metadata-only registration for `NativeOnly` PSOs whose DXIL translation and
    /// `VkPipeline` compilation are deferred until explicitly promoted to `ShadowVerify` or
    /// `PixelExactCutover`.
    #[must_use]
    pub fn deferred_native(pso_hash: impl Into<String>, kind: ManifestPsoKind, dxil_sha256: impl Into<String>) -> Self {
        Self {
            pso_hash: pso_hash.into(),
            kind,
            dxil_sha256: dxil_sha256.into(),
            spirv_sha256: String::new(),
            spirv_valid: false,
            pso_translated: false,
            pipeline_ready: false,
            deferred: true,
            unsupported_features: Vec::new(),
            validation_detail: Some("deferred native-only PSO (lazy Vulkan compile)".to_owned()),
        }
    }

    #[must_use]
    pub fn failed(
        pso_hash: impl Into<String>,
        kind: ManifestPsoKind,
        dxil_sha256: impl Into<String>,
        unsupported_features: Vec<String>,
        spirv_valid: bool,
        pso_translated: bool,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            pso_hash: pso_hash.into(),
            kind,
            dxil_sha256: dxil_sha256.into(),
            spirv_sha256: String::new(),
            spirv_valid,
            pso_translated,
            pipeline_ready: false,
            deferred: false,
            unsupported_features,
            validation_detail: Some(detail.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PassPolicyEntry {
    pass_signature: String,
    pso_hash: String,
    shader_sha256: String,
    desired: PassEligibility,
    e010_receipt: Option<E010ReceiptRecord>,
}

/// Routing decision produced by [`PassCutoverRouter::route_pass`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassRouteDecision {
    pub eligibility: PassEligibility,
    pub execute_on_vulkan: bool,
    pub replace_native_output: bool,
    pub fallback_reason: NativeFallbackReason,
    pub spirv_hash: String,
    pub shader_sha256: String,
    pub e010_receipt_hash: Option<String>,
    pub detail: String,
}

impl PassRouteDecision {
    pub(crate) fn native(
        reason: NativeFallbackReason,
        shader_sha256: String,
        spirv_hash: String,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            eligibility: PassEligibility::NativeOnly,
            execute_on_vulkan: false,
            replace_native_output: false,
            fallback_reason: reason,
            spirv_hash,
            shader_sha256,
            e010_receipt_hash: None,
            detail: detail.into(),
        }
    }
}

/// Per-frame, per-pass execution receipt serializable to JSON for `ark-render-lint`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassExecutionReceipt {
    pub schema_version: u32,
    pub frame_index: u64,
    pub pass_name: String,
    pub pass_signature: String,
    pub pso_hash: String,
    pub shader_sha256: String,
    pub spirv_hash: String,
    pub decision: PassEligibility,
    pub executed_on_vulkan: bool,
    pub replaced_native: bool,
    pub vulkan_gpu_ms: f64,
    pub timeline_fence_value: u64,
    pub fallback_reason: NativeFallbackReason,
    pub fallback_detail: Option<String>,
    pub e010_receipt_hash: Option<String>,
}

/// Frame-level receipt bundle serialized to JSON for `ark-render-lint` audits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameReceiptBatch {
    pub schema_version: u32,
    pub frame_index: u64,
    pub total_passes: usize,
    pub pixel_exact_cutover_passes: usize,
    pub shadow_verify_passes: usize,
    pub native_fallback_passes: usize,
    pub total_vulkan_gpu_ms: f64,
    pub receipts: Vec<PassExecutionReceipt>,
}

/// Cumulative counters exposed by [`PassCutoverRouter`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterStats {
    pub registered_psos: usize,
    pub configured_policies: usize,
    pub total_routed_passes: u64,
    pub pixel_exact_cutover_count: u64,
    pub shadow_verify_count: u64,
    pub native_fallback_count: u64,
    pub runtime_demotion_count: u64,
    pub current_timeline_fence: u64,
}

/// Fail-closed pass-by-pass real-shader cutover router.
pub struct PassCutoverRouter {
    psos: HashMap<String, RegisteredPsoEntry>,
    policies: HashMap<(String, String), PassPolicyEntry>,
    receipts: Vec<PassExecutionReceipt>,
    last_receipt: Option<PassExecutionReceipt>,
    timeline_fence: u64,
    max_retained_receipts: usize,
    stats: RouterStats,
}

impl Default for PassCutoverRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl PassCutoverRouter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            psos: HashMap::new(),
            policies: HashMap::new(),
            receipts: Vec::new(),
            last_receipt: None,
            timeline_fence: 0,
            max_retained_receipts: 4096,
            stats: RouterStats::default(),
        }
    }

    pub fn register_pso(&mut self, entry: RegisteredPsoEntry) {
        self.psos.insert(entry.pso_hash.clone(), entry);
        self.stats.registered_psos = self.psos.len();
    }

    #[must_use]
    pub fn get_pso(&self, pso_hash: &str) -> Option<&RegisteredPsoEntry> {
        self.psos.get(pso_hash)
    }

    #[must_use]
    pub fn policy_desired(&self, pass_signature: &str, pso_hash: &str) -> Option<PassEligibility> {
        self.policies
            .get(&(pass_signature.to_owned(), pso_hash.to_owned()))
            .map(|p| p.desired)
    }

    pub fn set_pipeline_ready(&mut self, pso_hash: &str, ready: bool, detail: Option<String>) {
        if let Some(entry) = self.psos.get_mut(pso_hash) {
            entry.pipeline_ready = ready;
            if let Some(msg) = detail {
                entry.validation_detail = Some(msg);
            }
        }
    }

    /// Configure eligibility for `(pass_signature, pso_hash)`. Fails closed to `NativeOnly` on any
    /// missing/invalid PSO, SPIR-V failure, shader mismatch, or missing/invalid `E010` receipt.
    pub fn set_pass_policy(
        &mut self,
        pass_signature: impl Into<String>,
        pso_hash: impl Into<String>,
        shader_sha256: impl Into<String>,
        desired: PassEligibility,
        e010_receipt: Option<E010ReceiptRecord>,
    ) -> Result<PassEligibility, NativeFallbackReason> {
        let (pass_signature, pso_hash, shader_sha256) = (pass_signature.into(), pso_hash.into(), shader_sha256.into());
        let res = self.validate_policy_request(
            &pass_signature,
            &pso_hash,
            &shader_sha256,
            desired,
            e010_receipt.as_ref(),
        );
        let (stored_desired, stored_receipt) = match res {
            Ok(()) => (desired, e010_receipt),
            Err(_) => (PassEligibility::NativeOnly, None),
        };
        self.policies.insert(
            (pass_signature.clone(), pso_hash.clone()),
            PassPolicyEntry {
                pass_signature,
                pso_hash,
                shader_sha256,
                desired: stored_desired,
                e010_receipt: stored_receipt,
            },
        );
        self.stats.configured_policies = self.policies.len();
        res.map(|()| stored_desired)
    }

    pub fn promote_with_e010(
        &mut self,
        pass_signature: &str,
        pso_hash: &str,
        summary: &E010VerificationSummary,
    ) -> Result<E010ReceiptRecord, NativeFallbackReason> {
        let pso = self.psos.get(pso_hash).ok_or(NativeFallbackReason::UnknownPso)?.clone();
        let receipt = E010ReceiptRecord::from_e010_summary(pass_signature, pso_hash, &pso.spirv_sha256, summary);
        self.set_pass_policy(
            pass_signature,
            pso_hash,
            &pso.dxil_sha256,
            PassEligibility::PixelExactCutover,
            Some(receipt.clone()),
        )?;
        Ok(receipt)
    }

    pub fn promote_compute_exact(
        &mut self,
        pass_signature: &str,
        pso_hash: &str,
        assertions_checked: usize,
        max_abs_error: f64,
    ) -> Result<E010ReceiptRecord, NativeFallbackReason> {
        let pso = self.psos.get(pso_hash).ok_or(NativeFallbackReason::UnknownPso)?.clone();
        let receipt = E010ReceiptRecord::from_compute_verification(
            pass_signature,
            pso_hash,
            &pso.spirv_sha256,
            assertions_checked,
            max_abs_error,
        );
        self.set_pass_policy(
            pass_signature,
            pso_hash,
            &pso.dxil_sha256,
            PassEligibility::PixelExactCutover,
            Some(receipt.clone()),
        )?;
        Ok(receipt)
    }

    pub fn demote_to_native(&mut self, pass_signature: &str, pso_hash: &str) {
        if let Some(pol) = self.policies.get_mut(&(pass_signature.to_owned(), pso_hash.to_owned())) {
            pol.desired = PassEligibility::NativeOnly;
            pol.e010_receipt = None;
        }
        self.stats.runtime_demotion_count += 1;
    }

    /// Re-validates every fail-closed invariant on every RDG pass invocation.
    #[must_use]
    pub fn route_pass(
        &self,
        pass_signature: &str,
        pso_hash: &str,
        expected_shader_sha256: Option<&str>,
    ) -> PassRouteDecision {
        let Some(pso) = self.psos.get(pso_hash) else {
            return PassRouteDecision::native(
                NativeFallbackReason::UnknownPso,
                expected_shader_sha256.unwrap_or_default().to_owned(),
                String::new(),
                format!("PSO `{pso_hash}` is not registered with PassCutoverRouter"),
            );
        };
        if let Some(exp) = expected_shader_sha256.filter(|s| !s.is_empty()) {
            if exp != pso.dxil_sha256 {
                return PassRouteDecision::native(
                    NativeFallbackReason::ShaderHashMismatch,
                    exp.to_owned(),
                    pso.spirv_sha256.clone(),
                    format!("shader SHA-256 mismatch for PSO `{pso_hash}`"),
                );
            }
        }
        if pso.deferred && pso.unsupported_features.is_empty() && pso.kind != ManifestPsoKind::Mesh {
            let Some(policy) = self.policies.get(&(pass_signature.to_owned(), pso_hash.to_owned())) else {
                return PassRouteDecision::native(
                    NativeFallbackReason::MissingE010Receipt,
                    pso.dxil_sha256.clone(),
                    String::new(),
                    format!("deferred native-only PSO `{pso_hash}` has no cutover policy for `{pass_signature}`"),
                );
            };
            return match policy.desired {
                PassEligibility::NativeOnly => PassRouteDecision::native(
                    NativeFallbackReason::PassPolicyNativeOnly,
                    pso.dxil_sha256.clone(),
                    String::new(),
                    format!("pass `{pass_signature}` pinned to NativeOnly (lazy compile skipped)"),
                ),
                _ => PassRouteDecision::native(
                    NativeFallbackReason::PipelineCreationFailed,
                    pso.dxil_sha256.clone(),
                    String::new(),
                    format!("deferred PSO `{pso_hash}` was not yet compiled for Vulkan execution"),
                ),
            };
        }
        if let Err(reason) = Self::check_pso_runnable(pso) {
            return PassRouteDecision::native(
                reason,
                pso.dxil_sha256.clone(),
                pso.spirv_sha256.clone(),
                pso.validation_detail
                    .clone()
                    .unwrap_or_else(|| format!("PSO `{pso_hash}` rejected ({})", reason.as_str())),
            );
        }
        let Some(policy) = self.policies.get(&(pass_signature.to_owned(), pso_hash.to_owned())) else {
            return PassRouteDecision::native(
                NativeFallbackReason::MissingE010Receipt,
                pso.dxil_sha256.clone(),
                pso.spirv_sha256.clone(),
                format!("no verified cutover policy/E010 receipt for `{pass_signature}`"),
            );
        };
        if !policy.shader_sha256.is_empty() && policy.shader_sha256 != pso.dxil_sha256 {
            return PassRouteDecision::native(
                NativeFallbackReason::ShaderHashMismatch,
                pso.dxil_sha256.clone(),
                pso.spirv_sha256.clone(),
                "policy shader SHA-256 differs from registered PSO shader",
            );
        }
        match policy.desired {
            PassEligibility::NativeOnly => PassRouteDecision::native(
                NativeFallbackReason::PassPolicyNativeOnly,
                pso.dxil_sha256.clone(),
                pso.spirv_sha256.clone(),
                format!("pass `{pass_signature}` pinned to NativeOnly"),
            ),
            PassEligibility::ShadowVerify => PassRouteDecision {
                eligibility: PassEligibility::ShadowVerify,
                execute_on_vulkan: true,
                replace_native_output: false,
                fallback_reason: NativeFallbackReason::None,
                spirv_hash: pso.spirv_sha256.clone(),
                shader_sha256: pso.dxil_sha256.clone(),
                e010_receipt_hash: policy.e010_receipt.as_ref().map(|r| r.receipt_hash.clone()),
                detail: format!("shadow-verifying `{pass_signature}` on Vulkan 1.3"),
            },
            PassEligibility::PixelExactCutover => {
                let Some(receipt) = policy.e010_receipt.as_ref() else {
                    return PassRouteDecision::native(
                        NativeFallbackReason::MissingE010Receipt,
                        pso.dxil_sha256.clone(),
                        pso.spirv_sha256.clone(),
                        "PixelExactCutover missing required E010 receipt",
                    );
                };
                if let Err(reason) = receipt.validate_for(pass_signature, pso_hash, &pso.spirv_sha256) {
                    return PassRouteDecision::native(
                        reason,
                        pso.dxil_sha256.clone(),
                        pso.spirv_sha256.clone(),
                        format!("E010 receipt failed validation: {}", reason.as_str()),
                    );
                }
                PassRouteDecision {
                    eligibility: PassEligibility::PixelExactCutover,
                    execute_on_vulkan: true,
                    replace_native_output: true,
                    fallback_reason: NativeFallbackReason::None,
                    spirv_hash: pso.spirv_sha256.clone(),
                    shader_sha256: pso.dxil_sha256.clone(),
                    e010_receipt_hash: Some(receipt.receipt_hash.clone()),
                    detail: format!(
                        "pixel-exact Vulkan 1.3 cutover active (E010={})",
                        &receipt.receipt_hash[..receipt.receipt_hash.len().min(16)]
                    ),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_receipt(
        &mut self,
        frame_index: u64,
        pass_name: impl Into<String>,
        pass_signature: impl Into<String>,
        pso_hash: impl Into<String>,
        decision: &PassRouteDecision,
        vulkan_gpu_ms: f64,
        explicit_timeline_fence: Option<u64>,
    ) -> PassExecutionReceipt {
        let fence_val = if decision.execute_on_vulkan {
            let next = match explicit_timeline_fence {
                Some(v) if v > self.timeline_fence => v,
                _ => self.timeline_fence.saturating_add(1),
            };
            self.timeline_fence = next;
            next
        } else {
            0
        };
        let receipt = PassExecutionReceipt {
            schema_version: PASS_RECEIPT_SCHEMA_VERSION,
            frame_index,
            pass_name: pass_name.into(),
            pass_signature: pass_signature.into(),
            pso_hash: pso_hash.into(),
            shader_sha256: decision.shader_sha256.clone(),
            spirv_hash: decision.spirv_hash.clone(),
            decision: decision.eligibility,
            executed_on_vulkan: decision.execute_on_vulkan,
            replaced_native: decision.replace_native_output,
            vulkan_gpu_ms: if decision.execute_on_vulkan && vulkan_gpu_ms.is_finite() {
                vulkan_gpu_ms.max(0.0)
            } else {
                0.0
            },
            timeline_fence_value: fence_val,
            fallback_reason: decision.fallback_reason,
            fallback_detail: (decision.fallback_reason != NativeFallbackReason::None).then(|| decision.detail.clone()),
            e010_receipt_hash: decision.e010_receipt_hash.clone(),
        };
        self.push_receipt(receipt.clone());
        receipt
    }

    pub fn record_runtime_fallback(
        &mut self,
        frame_index: u64,
        pass_name: impl Into<String>,
        pass_signature: &str,
        pso_hash: &str,
        reason: NativeFallbackReason,
        error_detail: impl Into<String>,
    ) -> PassExecutionReceipt {
        self.demote_to_native(pass_signature, pso_hash);
        let (dxil, spv) = self
            .psos
            .get(pso_hash)
            .map(|p| (p.dxil_sha256.clone(), p.spirv_sha256.clone()))
            .unwrap_or_default();
        let dec = PassRouteDecision::native(reason, dxil, spv, error_detail);
        self.record_receipt(frame_index, pass_name, pass_signature, pso_hash, &dec, 0.0, None)
    }

    #[must_use]
    pub fn last_receipt(&self) -> Option<&PassExecutionReceipt> {
        self.last_receipt.as_ref()
    }

    #[must_use]
    pub fn receipts(&self) -> &[PassExecutionReceipt] {
        &self.receipts
    }

    #[must_use]
    pub fn stats(&self) -> RouterStats {
        let mut s = self.stats.clone();
        s.current_timeline_fence = self.timeline_fence;
        s
    }

    #[must_use]
    pub fn frame_batch(&self, frame_index: u64) -> FrameReceiptBatch {
        let receipts: Vec<PassExecutionReceipt> = self
            .receipts
            .iter()
            .filter(|r| r.frame_index == frame_index)
            .cloned()
            .collect();
        FrameReceiptBatch {
            schema_version: PASS_RECEIPT_SCHEMA_VERSION,
            frame_index,
            total_passes: receipts.len(),
            pixel_exact_cutover_passes: receipts
                .iter()
                .filter(|r| r.decision == PassEligibility::PixelExactCutover)
                .count(),
            shadow_verify_passes: receipts
                .iter()
                .filter(|r| r.decision == PassEligibility::ShadowVerify)
                .count(),
            native_fallback_passes: receipts
                .iter()
                .filter(|r| r.decision == PassEligibility::NativeOnly)
                .count(),
            total_vulkan_gpu_ms: receipts.iter().map(|r| r.vulkan_gpu_ms).sum(),
            receipts,
        }
    }

    pub fn write_frame_receipts_json(&self, frame_index: u64, path: &Path) -> std::io::Result<FrameReceiptBatch> {
        let batch = self.frame_batch(frame_index);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&batch).map_err(std::io::Error::other)?;
        fs::write(path, json)?;
        Ok(batch)
    }

    fn push_receipt(&mut self, receipt: PassExecutionReceipt) {
        self.stats.total_routed_passes += 1;
        match receipt.decision {
            PassEligibility::NativeOnly => self.stats.native_fallback_count += 1,
            PassEligibility::ShadowVerify => self.stats.shadow_verify_count += 1,
            PassEligibility::PixelExactCutover => self.stats.pixel_exact_cutover_count += 1,
        }
        self.last_receipt = Some(receipt.clone());
        if self.receipts.len() >= self.max_retained_receipts {
            self.receipts.remove(0);
        }
        self.receipts.push(receipt);
    }

    fn check_pso_runnable(pso: &RegisteredPsoEntry) -> Result<(), NativeFallbackReason> {
        if !pso.unsupported_features.is_empty() || pso.kind == ManifestPsoKind::Mesh {
            return Err(NativeFallbackReason::UnsupportedShaderFeature);
        }
        if !pso.spirv_valid {
            return Err(NativeFallbackReason::SpirvValidationFailed);
        }
        if !pso.pso_translated {
            return Err(NativeFallbackReason::PsoTranslationFailed);
        }
        if !pso.pipeline_ready {
            return Err(NativeFallbackReason::PipelineCreationFailed);
        }
        Ok(())
    }

    fn validate_policy_request(
        &self,
        pass_signature: &str,
        pso_hash: &str,
        shader_sha256: &str,
        desired: PassEligibility,
        e010_receipt: Option<&E010ReceiptRecord>,
    ) -> Result<(), NativeFallbackReason> {
        if desired == PassEligibility::NativeOnly {
            return Ok(());
        }
        let pso = self.psos.get(pso_hash).ok_or(NativeFallbackReason::UnknownPso)?;
        if !shader_sha256.is_empty() && shader_sha256 != pso.dxil_sha256 {
            return Err(NativeFallbackReason::ShaderHashMismatch);
        }
        Self::check_pso_runnable(pso)?;
        if desired == PassEligibility::PixelExactCutover {
            let receipt = e010_receipt.ok_or(NativeFallbackReason::MissingE010Receipt)?;
            receipt.validate_for(pass_signature, pso_hash, &pso.spirv_sha256)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use ark_dxil_vk::translator::{translate_dxil, TranslateOptions};

    fn exact_e010() -> E010VerificationSummary {
        E010VerificationSummary {
            reference_png: "ref.png".into(),
            vulkan_png: "vk.png".into(),
            passed: true,
            pixel_exact: true,
            delta_e_mean: 0.0,
            delta_e_p95: 0.0,
            delta_e_max: 0.0,
            ssim: 1.0,
            luma_hist_jsd: 0.0,
            chroma_hist_jsd: 0.0,
            hf_ratio: 1.0,
            failing_tile_count: 0,
            whole_frame_failures: Vec::new(),
        }
    }

    #[test]
    fn fail_closed_routes_unknown_unsupported_invalid_spirv_and_missing_e010_to_native() {
        let mut router = PassCutoverRouter::new();
        let d_unknown = router.route_pass("Scene/BasePass", "pso_unknown", None);
        assert_eq!(d_unknown.eligibility, PassEligibility::NativeOnly);
        assert_eq!(d_unknown.fallback_reason, NativeFallbackReason::UnknownPso);

        let ms = translate_dxil(FIXTURE_MS_CLUSTER, &TranslateOptions::default()).unwrap();
        router.register_pso(RegisteredPsoEntry::from_translated_shaders(
            "pso_mesh_cluster",
            ManifestPsoKind::Mesh,
            &[("MS", &ms)],
            true,
        ));
        let d_mesh = router.route_pass("Scene/NaniteMesh", "pso_mesh_cluster", None);
        assert_eq!(d_mesh.fallback_reason, NativeFallbackReason::UnsupportedShaderFeature);

        let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let mut bad_spv = RegisteredPsoEntry::from_translated_shaders(
            "pso_bad_spirv",
            ManifestPsoKind::Compute,
            &[("CS", &cs)],
            false,
        );
        bad_spv.spirv_valid = false;
        router.register_pso(bad_spv);
        assert_eq!(
            router
                .route_pass("Scene/Compute", "pso_bad_spirv", None)
                .fallback_reason,
            NativeFallbackReason::SpirvValidationFailed
        );

        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();
        let gfx = RegisteredPsoEntry::from_translated_shaders(
            "pso_gfx_mat",
            ManifestPsoKind::Graphics,
            &[("VS", &vs), ("PS", &ps)],
            true,
        );
        let (dxil_sha, spv_sha) = (gfx.dxil_sha256.clone(), gfx.spirv_sha256.clone());
        router.register_pso(gfx);

        let sig = PassSignature::graphics("Scene/BasePass/Material", &[28], Some(40), 1).canonical_id();
        assert_eq!(
            router.set_pass_policy(&sig, "pso_gfx_mat", &dxil_sha, PassEligibility::PixelExactCutover, None),
            Err(NativeFallbackReason::MissingE010Receipt)
        );
        let mut imperfect = exact_e010();
        imperfect.pixel_exact = false;
        imperfect.delta_e_mean = 0.42;
        imperfect.ssim = 0.992;
        assert_eq!(
            router.promote_with_e010(&sig, "pso_gfx_mat", &imperfect),
            Err(NativeFallbackReason::E010NotPixelExact)
        );
        let mut tampered = E010ReceiptRecord::from_e010_summary(&sig, "pso_gfx_mat", &spv_sha, &exact_e010());
        tampered.receipt_hash = "0".repeat(64);
        assert_eq!(
            router.set_pass_policy(
                &sig,
                "pso_gfx_mat",
                &dxil_sha,
                PassEligibility::PixelExactCutover,
                Some(tampered)
            ),
            Err(NativeFallbackReason::E010ReceiptHashMismatch)
        );
        let promoted = router.promote_with_e010(&sig, "pso_gfx_mat", &exact_e010()).unwrap();
        assert_eq!(
            router.route_pass(&sig, "pso_gfx_mat", Some("deadbeef")).fallback_reason,
            NativeFallbackReason::ShaderHashMismatch
        );
        let d_ok = router.route_pass(&sig, "pso_gfx_mat", Some(&dxil_sha));
        assert_eq!(d_ok.eligibility, PassEligibility::PixelExactCutover);
        assert!(d_ok.execute_on_vulkan && d_ok.replace_native_output);
        assert_eq!(d_ok.e010_receipt_hash.as_deref(), Some(promoted.receipt_hash.as_str()));
    }

    #[test]
    fn strict_e010_live_metrics_promote_to_pixel_exact_cutover_and_violations_fail_closed() {
        // Real RTX 3070 live E010 numbers (Phase 2 Track 3f): ΔE mean 0.0014,
        // SSIM 0.9999, 0/64 failed tiles. The summary `pixel_exact` flag is the
        // old bit-exact predicate (ΔE == 0.0), so it is false here by design.
        let live = |delta_e_mean: f64, ssim: f64, failing_tile_count: usize| -> E010VerificationSummary {
            let mut s = exact_e010();
            s.pixel_exact = false;
            s.delta_e_mean = delta_e_mean;
            s.delta_e_max = 0.02;
            s.ssim = ssim;
            s.failing_tile_count = failing_tile_count;
            s
        };
        let mut router = PassCutoverRouter::new();
        let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let entry = RegisteredPsoEntry::from_translated_shaders(
            "pso_cs_e010live",
            ManifestPsoKind::Compute,
            &[("CS", &cs)],
            true,
        );
        let dxil_sha = entry.dxil_sha256.clone();
        router.register_pso(entry);
        let sig = PassSignature::compute("RDG/PrePass/E010Live").canonical_id();

        // Any failed tile, ΔE above the envelope, SSIM below it, or non-finite
        // metrics stay fail-closed NativeOnly.
        for bad in [
            live(0.0014, 0.9999, 1),
            live(0.06, 0.9999, 0),
            live(0.0014, 0.998, 0),
            live(f64::NAN, 0.9999, 0),
        ] {
            assert_eq!(
                router.promote_with_e010(&sig, "pso_cs_e010live", &bad),
                Err(NativeFallbackReason::E010NotPixelExact),
                "must fail closed: {bad:?}"
            );
            assert_eq!(
                router.route_pass(&sig, "pso_cs_e010live", Some(&dxil_sha)).eligibility,
                PassEligibility::NativeOnly
            );
        }

        // The verified live numbers promote and route PixelExactCutover.
        let receipt = router
            .promote_with_e010(&sig, "pso_cs_e010live", &live(0.0014, 0.9999, 0))
            .unwrap();
        assert!(receipt.pixel_exact);
        let d = router.route_pass(&sig, "pso_cs_e010live", Some(&dxil_sha));
        assert_eq!(d.eligibility, PassEligibility::PixelExactCutover);
        assert!(d.execute_on_vulkan && d.replace_native_output);
    }

    #[test]
    fn receipts_serialize_to_json_with_monotonic_fences_and_runtime_demotion() {
        let mut router = PassCutoverRouter::new();
        let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let entry =
            RegisteredPsoEntry::from_translated_shaders("pso_cs_alu", ManifestPsoKind::Compute, &[("CS", &cs)], true);
        let dxil_sha = entry.dxil_sha256.clone();
        router.register_pso(entry);

        let sig = PassSignature::compute("RDG/PrePass/MaterialData").canonical_id();
        assert_eq!(
            router.set_pass_policy(&sig, "pso_cs_alu", &dxil_sha, PassEligibility::ShadowVerify, None),
            Ok(PassEligibility::ShadowVerify)
        );
        let d1 = router.route_pass(&sig, "pso_cs_alu", Some(&dxil_sha));
        let r1 = router.record_receipt(10, "PrePass", &sig, "pso_cs_alu", &d1, 0.35, None);
        assert_eq!(
            (r1.decision, r1.timeline_fence_value, r1.replaced_native),
            (PassEligibility::ShadowVerify, 1, false)
        );

        router.promote_compute_exact(&sig, "pso_cs_alu", 128, 0.0).unwrap();
        let d2 = router.route_pass(&sig, "pso_cs_alu", Some(&dxil_sha));
        let r2 = router.record_receipt(11, "PrePass", &sig, "pso_cs_alu", &d2, 0.28, None);
        assert_eq!(
            (r2.decision, r2.timeline_fence_value, r2.replaced_native),
            (PassEligibility::PixelExactCutover, 2, true)
        );

        let r3 = router.record_runtime_fallback(
            12,
            "PrePass",
            &sig,
            "pso_cs_alu",
            NativeFallbackReason::ExecutionFailed,
            "device lost",
        );
        assert_eq!(
            (r3.decision, r3.fallback_reason, r3.timeline_fence_value),
            (PassEligibility::NativeOnly, NativeFallbackReason::ExecutionFailed, 0)
        );
        assert_eq!(
            router.route_pass(&sig, "pso_cs_alu", Some(&dxil_sha)).eligibility,
            PassEligibility::NativeOnly
        );

        let json = serde_json::to_string_pretty(&router.frame_batch(11)).unwrap();
        let parsed: FrameReceiptBatch = serde_json::from_str(&json).unwrap();
        assert_eq!(
            (
                parsed.pixel_exact_cutover_passes,
                parsed.receipts[0].timeline_fence_value
            ),
            (1, 2)
        );
    }
}
