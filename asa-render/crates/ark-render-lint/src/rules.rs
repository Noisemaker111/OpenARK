//! Deterministic compiler-style parity rules (`E001`–`E010`, `W001`–`W006`) and
//! reverse-engineered UE 5.8.3 rule explanations (`explain`).

use crate::audit::{
    verify_wgsl_normal_y_code, ClutterReferenceSource, EvidenceStatus, LightingState,
    MapNameSource, MaterialBindingProvenance, MeshGeometrySource, NormalYConvention,
    PresentOutcome, RealShaderReceiptsFile, RenderParityAudit, ShaderCheckProvenance, SlateRtMode,
    StrictParityAudit, TangentProvenance, TextureAuditStatus, TextureDimsProvenance,
    WeightmapSource, REAL_SHADER_RECEIPT_SCHEMA_VERSION, REQUIRED_LIGHTING_PRESENT_FLAGS,
    SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_LIGHT,
    SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
};
use crate::pixel_diff::{evaluate_pixel_diff, PixelDiffInput, PixelDiffReport};
use serde::{Deserialize, Serialize};

/// Severity classification matching `rustc` diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// Visual parity pillar grouping for summary tables and triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pillar {
    NaniteGeometry,
    Materials,
    Textures,
    Landscape,
    FoliageClutter,
    LightingAtmosphere,
    SlateCutover,
    ShaderInvariants,
    AuditEvidence,
    VisualPixelDiff,
}

impl Pillar {
    pub const ALL: &'static [Pillar] = &[
        Pillar::NaniteGeometry,
        Pillar::Materials,
        Pillar::Textures,
        Pillar::Landscape,
        Pillar::FoliageClutter,
        Pillar::LightingAtmosphere,
        Pillar::SlateCutover,
        Pillar::ShaderInvariants,
        Pillar::AuditEvidence,
        Pillar::VisualPixelDiff,
    ];

    pub const LEGACY_ALL: &'static [Pillar] = &[
        Pillar::NaniteGeometry,
        Pillar::Materials,
        Pillar::Textures,
        Pillar::Landscape,
        Pillar::FoliageClutter,
        Pillar::LightingAtmosphere,
        Pillar::SlateCutover,
        Pillar::ShaderInvariants,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NaniteGeometry => "Nanite & Geometry",
            Self::Materials => "Materials",
            Self::Textures => "Textures & VT",
            Self::Landscape => "Landscape",
            Self::FoliageClutter => "Foliage & Clutter",
            Self::LightingAtmosphere => "Lighting & Atmosphere",
            Self::SlateCutover => "Slate & Cutover",
            Self::ShaderInvariants => "Shader Invariants",
            Self::AuditEvidence => "Audit Evidence",
            Self::VisualPixelDiff => "Visual Pixel Diff",
        }
    }
}

/// Single offending asset, material, texture, tile, or parameter inside a diagnostic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OffenderItem {
    pub name: String,
    pub detail: String,
    pub impact_weight: f64,
}

/// Compiler-style diagnostic emitted by `lint_audit` / `lint_strict_audit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub slug: String,
    pub severity: Severity,
    pub pillar: Pillar,
    pub impact_score: f64,
    pub title: String,
    pub offenders: Vec<OffenderItem>,
    pub notes: Vec<String>,
    pub help: Vec<String>,
}

/// Per-pillar rollup row for the summary table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PillarSummary {
    pub pillar: Pillar,
    pub errors: usize,
    pub warnings: usize,
    pub status: String,
}

/// Complete deterministic lint output for a `RenderParityAudit` or `StrictParityAudit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintResult {
    pub capture_id: String,
    pub map_name: String,
    pub engine_version: String,
    pub frame_index: u64,
    pub error_count: usize,
    pub warning_count: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub pillar_summary: Vec<PillarSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_diff: Option<PixelDiffReport>,
}

impl LintResult {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
}

/// Detailed reverse-engineered explanation for `ark-render-lint explain <CODE>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleExplanation {
    pub code: &'static str,
    pub slug: &'static str,
    pub severity: Severity,
    pub pillar: Pillar,
    pub summary: &'static str,
    pub symptoms: &'static str,
    pub ue5_root_cause: &'static str,
    pub fix_checklist: &'static [&'static str],
}

/// Runs deterministic rules (`E001`–`E008`, `W001`–`W006`) against a legacy in-memory v1
/// `RenderParityAudit` (kept for backward compatibility with existing host crate tests, while
/// enforcing tightened unconditional `E001` static-cap and `E003` mip-ratio checks).
#[must_use]
pub fn lint_audit(audit: &RenderParityAudit) -> LintResult {
    let strict = StrictParityAudit::from_legacy(audit);
    lint_internal(&strict, None, false)
}

/// Runs the full strict parity gate (`E001`–`E010`, `W001`–`W006`) against a `StrictParityAudit`
/// and optional same-frame PNG pixel diff inputs. Closes all P2 #1–#8 fake-PASS loopholes.
#[must_use]
pub fn lint_strict_audit(
    audit: &StrictParityAudit,
    pixel_input: Option<&PixelDiffInput>,
) -> LintResult {
    lint_internal(audit, pixel_input, true)
}

/// Validates live real-shader Vulkan 1.3 cutover evidence (`pass_receipts.json` via `E009`)
/// alongside deterministic whole-frame & 8x8 worst-tile pixel differential checks (`E010`),
/// without demanding the deleted legacy renderer's `parity-audit.json`.
#[must_use]
pub fn lint_real_shader_receipts(
    receipts: &RealShaderReceiptsFile,
    capture_id: &str,
    pixel_input: Option<&PixelDiffInput>,
) -> LintResult {
    let mut diagnostics = Vec::new();
    let mut pixel_diff_report: Option<PixelDiffReport> = None;

    if let Some(d) = check_e009_real_shader_receipts(receipts) {
        diagnostics.push(d);
    }
    evaluate_pixel_diff_diagnostic(pixel_input, &mut diagnostics, &mut pixel_diff_report);

    let frame_index = receipts
        .receipts
        .iter()
        .map(|r| r.frame_index)
        .max()
        .unwrap_or(0);
    finalize_real_shader_lint_result(capture_id, frame_index, pixel_input.is_some(), diagnostics, pixel_diff_report)
}

/// Reports a strict `E009` missing-evidence failure when `--real-shader-receipts` points to a
/// missing `pass_receipts.json` file, while still evaluating `E010` pixel diff if PNGs were given.
#[must_use]
pub fn lint_missing_real_shader_receipts(
    missing_path: &str,
    capture_id: &str,
    pixel_input: Option<&PixelDiffInput>,
) -> LintResult {
    let mut diagnostics = vec![Diagnostic {
        code: "E009".to_string(),
        slug: "missing-evidence".to_string(),
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        impact_score: 100.0,
        title: "Real-shader pass_receipts.json evidence file missing on disk".to_string(),
        offenders: vec![OffenderItem {
            name: "pass_receipts.json".to_string(),
            detail: format!(
                "real-shader receipts file missing at `{missing_path}` (cannot verify ark_vk_pipeline.dll cutover without pass receipts)"
            ),
            impact_weight: 100.0,
        }],
        notes: vec![
            "Real-shader Vulkan 1.3 runs must emit pass_receipts.json via ASA_REAL_SHADER_RECEIPTS_OUT.".to_string(),
        ],
        help: vec![
            "Verify ASA_REAL_SHADER_CUTOVER=1 and ASA_REAL_SHADER_RECEIPTS_OUT were set and ark_vk_pipeline.dll armed cleanly.".to_string(),
        ],
    }];
    let mut pixel_diff_report: Option<PixelDiffReport> = None;
    evaluate_pixel_diff_diagnostic(pixel_input, &mut diagnostics, &mut pixel_diff_report);
    finalize_real_shader_lint_result(capture_id, 0, pixel_input.is_some(), diagnostics, pixel_diff_report)
}

fn evaluate_pixel_diff_diagnostic(
    pixel_input: Option<&PixelDiffInput>,
    diagnostics: &mut Vec<Diagnostic>,
    pixel_diff_report: &mut Option<PixelDiffReport>,
) {
    if let Some(p_in) = pixel_input {
        match evaluate_pixel_diff(p_in) {
            Ok(report) => {
                if let Some(d) = check_e010_visual_pixel_diff(&report) {
                    diagnostics.push(d);
                }
                *pixel_diff_report = Some(report);
            }
            Err(err_msg) => {
                diagnostics.push(Diagnostic {
                    code: "E010".to_string(),
                    slug: "visual-pixel-diff".to_string(),
                    severity: Severity::Error,
                    pillar: Pillar::VisualPixelDiff,
                    impact_score: 100.0,
                    title: format!("Visual pixel diff failed to evaluate: {err_msg}"),
                    offenders: vec![OffenderItem {
                        name: "pixel_diff_input".to_string(),
                        detail: err_msg,
                        impact_weight: 100.0,
                    }],
                    notes: vec![
                        "Native and Vulkan PNG captures must be valid, non-empty, and identical in resolution.".to_string(),
                    ],
                    help: vec![
                        "Verify --native-png, --vulkan-png, and --baseline-png paths and matching capture dimensions.".to_string(),
                    ],
                });
            }
        }
    }
}

fn finalize_real_shader_lint_result(
    capture_id: &str,
    frame_index: u64,
    has_pixel_input: bool,
    mut diagnostics: Vec<Diagnostic>,
    pixel_diff: Option<PixelDiffReport>,
) -> LintResult {
    diagnostics.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| {
                b.impact_score
                    .partial_cmp(&a.impact_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.code.cmp(&b.code))
    });
    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warning_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    let pillar_summary = [Pillar::AuditEvidence, Pillar::VisualPixelDiff]
        .into_iter()
        .map(|pillar| {
            let errors = diagnostics
                .iter()
                .filter(|d| d.pillar == pillar && d.severity == Severity::Error)
                .count();
            let warnings = diagnostics
                .iter()
                .filter(|d| d.pillar == pillar && d.severity == Severity::Warning)
                .count();
            let status = if pillar == Pillar::VisualPixelDiff && !has_pixel_input {
                "SKIP".to_string()
            } else if errors > 0 {
                "FAIL".to_string()
            } else if warnings > 0 {
                "WARN".to_string()
            } else {
                "PASS".to_string()
            };
            PillarSummary {
                pillar,
                errors,
                warnings,
                status,
            }
        })
        .collect();

    LintResult {
        capture_id: capture_id.to_string(),
        map_name: "TheIsland_WP".to_string(),
        engine_version: "UE 5.8.3 (ARK 98.15 real-shader Vulkan 1.3)".to_string(),
        frame_index,
        error_count,
        warning_count,
        diagnostics,
        pillar_summary,
        pixel_diff,
    }
}

fn check_e009_real_shader_receipts(receipts: &RealShaderReceiptsFile) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if receipts.schema_version != REAL_SHADER_RECEIPT_SCHEMA_VERSION {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "schema_version".to_string(),
            detail: format!(
                "pass_receipts.json schema_version={} (expected {REAL_SHADER_RECEIPT_SCHEMA_VERSION})",
                receipts.schema_version
            ),
            impact_weight: 50.0,
        });
    }

    let t = &receipts.telemetry;
    if !t.active {
        score += 55.0;
        offenders.push(OffenderItem {
            name: "telemetry.active".to_string(),
            detail: "real_shader_cutover.active=false (ark_vk_pipeline.dll did not arm cleanly)"
                .to_string(),
            impact_weight: 60.0,
        });
    }
    if let Some(err) = t.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
        score += 50.0;
        offenders.push(OffenderItem {
            name: "telemetry.last_error".to_string(),
            detail: format!("fatal real_shader_cutover error recorded: `{err}`"),
            impact_weight: 55.0,
        });
    }
    if t.registered_psos == 0 {
        score += 40.0;
        offenders.push(OffenderItem {
            name: "telemetry.registered_psos".to_string(),
            detail: "0 real DXIL PSOs registered with ark_vk_pipeline.dll".to_string(),
            impact_weight: 45.0,
        });
    }
    // Cumulative GPU time was never validated: NaN/negative slips past JSON
    // round-trips in-memory and must fail closed like per-receipt gpu_ms.
    if !t.total_vulkan_gpu_ms.is_finite() || t.total_vulkan_gpu_ms < 0.0 {
        score += 30.0;
        offenders.push(OffenderItem {
            name: "telemetry.total_vulkan_gpu_ms".to_string(),
            detail: format!(
                "total_vulkan_gpu_ms={} is non-finite or negative",
                t.total_vulkan_gpu_ms
            ),
            impact_weight: 35.0,
        });
    }
    let total_routed = t
        .cutover_passes
        .saturating_add(t.shadow_passes)
        .saturating_add(t.native_fallback_passes);
    if total_routed == 0 || receipts.receipts.is_empty() {
        score += 40.0;
        offenders.push(OffenderItem {
            name: "receipts".to_string(),
            detail: format!(
                "no pass execution receipts recorded (total_routed={total_routed}, receipts_len={})",
                receipts.receipts.len()
            ),
            impact_weight: 45.0,
        });
    }

    let mut invalid_vk_receipts = 0usize;
    let mut unverified_cutover_receipts = 0usize;
    for r in &receipts.receipts {
        if r.executed_on_vulkan {
            let valid_spv = r.spirv_hash.len() == 64
                && r.spirv_hash.bytes().all(|b| b.is_ascii_hexdigit());
            let valid_decision =
                r.decision == "ShadowVerify" || r.decision == "PixelExactCutover";
            let valid_ms = r.vulkan_gpu_ms.is_finite() && r.vulkan_gpu_ms >= 0.0;
            if !valid_spv || !valid_decision || !valid_ms {
                invalid_vk_receipts += 1;
            }
        }
        if r.replaced_native {
            let has_e010 = r
                .e010_receipt_hash
                .as_deref()
                .is_some_and(|h| !h.trim().is_empty());
            if r.decision != "PixelExactCutover" || !r.executed_on_vulkan || !has_e010 {
                unverified_cutover_receipts += 1;
            }
        }
    }
    if invalid_vk_receipts > 0 {
        score += 35.0;
        offenders.push(OffenderItem {
            name: "vulkan_executed_receipts".to_string(),
            detail: format!(
                "{invalid_vk_receipts} Vulkan-executed receipt(s) missing valid 64-hex spirv_hash, decision, or finite gpu_ms"
            ),
            impact_weight: 40.0,
        });
    }
    if unverified_cutover_receipts > 0 {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "unverified_native_replacement".to_string(),
            detail: format!(
                "{unverified_cutover_receipts} receipt(s) set replaced_native=true without PixelExactCutover + bound e010_receipt_hash"
            ),
            impact_weight: 50.0,
        });
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    let count = offenders.len();
    Some(Diagnostic {
        code: "E009".to_string(),
        slug: "missing-evidence".to_string(),
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        impact_score: (55.0 + score * 0.45).min(100.0),
        title: format!(
            "{count} real-shader pass_receipts.json evidence check(s) failed"
        ),
        offenders,
        notes: vec![
            "Real-shader Vulkan 1.3 evidence requires active=true, last_error=null, registered_psos>0, non-empty pass receipts, and valid 64-hex spirv_hash on every Vulkan-executed pass.".to_string(),
        ],
        help: vec![
            "Inspect pass_receipts.json telemetry and ensure ark_vk_pipeline.dll armed cleanly with zero fatal last_error.".to_string(),
        ],
    })
}

fn lint_internal(
    audit: &StrictParityAudit,
    pixel_input: Option<&PixelDiffInput>,
    enforce_provenance: bool,
) -> LintResult {
    let mut diagnostics = Vec::new();
    let mut pixel_diff_report: Option<PixelDiffReport> = None;

    if enforce_provenance {
        if let Some(d) = check_e009_missing_evidence(audit) {
            diagnostics.push(d);
        }
    }
    if let Some(d) = check_e001_nanite(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e002_materials(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e003_textures(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e004_landscape_weightmaps(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e005_clutter_dropped(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e006_lighting_drift(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e007_slate_cutover(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e008_shader_invariants(audit, enforce_provenance) {
        diagnostics.push(d);
    }
    evaluate_pixel_diff_diagnostic(pixel_input, &mut diagnostics, &mut pixel_diff_report);

    // Warnings (W001-W006)
    if let Some(d) = check_w001_nanite_budget(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_w002_material_unmapped_params(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_w003_texture_mild_mip_cap(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_w004_landscape_proj_cull(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_w005_lighting_minor_drift(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_w006_minor_scene_invariants(audit) {
        diagnostics.push(d);
    }

    diagnostics.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| {
                b.impact_score
                    .partial_cmp(&a.impact_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.code.cmp(&b.code))
    });

    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warning_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();

    let pillars = if enforce_provenance {
        Pillar::ALL
    } else {
        Pillar::LEGACY_ALL
    };

    let pillar_summary = pillars
        .iter()
        .map(|&pillar| {
            let errors = diagnostics
                .iter()
                .filter(|d| d.pillar == pillar && d.severity == Severity::Error)
                .count();
            let warnings = diagnostics
                .iter()
                .filter(|d| d.pillar == pillar && d.severity == Severity::Warning)
                .count();
            let section_state: Option<(&EvidenceStatus, bool)> = if enforce_provenance {
                match pillar {
                    Pillar::NaniteGeometry => {
                        Some((&audit.section_evidence.meshes, audit.meshes.is_empty()))
                    }
                    Pillar::Materials => {
                        Some((&audit.section_evidence.materials, audit.materials.is_empty()))
                    }
                    Pillar::Textures => {
                        Some((&audit.section_evidence.textures, audit.textures.is_empty()))
                    }
                    Pillar::Landscape | Pillar::FoliageClutter => {
                        Some((&audit.section_evidence.landscape, audit.landscape.is_empty()))
                    }
                    Pillar::LightingAtmosphere => Some((
                        &audit.section_evidence.scene_lighting,
                        audit.scene_lighting.is_none(),
                    )),
                    Pillar::SlateCutover => {
                        Some((&audit.section_evidence.cutover, audit.cutover.is_none()))
                    }
                    Pillar::ShaderInvariants => Some((
                        &audit.section_evidence.shader_invariants,
                        audit.shader_invariants.is_none(),
                    )),
                    Pillar::AuditEvidence | Pillar::VisualPixelDiff => None,
                }
            } else {
                None
            };

            let status = if pillar == Pillar::VisualPixelDiff && pixel_input.is_none() {
                "SKIP".to_string()
            } else if errors > 0 {
                "FAIL".to_string()
            } else if let Some((ev, is_empty)) = section_state {
                match ev {
                    EvidenceStatus::Omitted => "NO_EVIDENCE".to_string(),
                    EvidenceStatus::ProvenAbsent { reason } if !reason.trim().is_empty() => {
                        "ABSENT".to_string()
                    }
                    EvidenceStatus::ProvenAbsent { .. } => "NO_EVIDENCE".to_string(),
                    EvidenceStatus::Present if is_empty => "NO_EVIDENCE".to_string(),
                    EvidenceStatus::Present if warnings > 0 => "WARN".to_string(),
                    EvidenceStatus::Present => "PASS".to_string(),
                }
            } else if warnings > 0 {
                "WARN".to_string()
            } else {
                "PASS".to_string()
            };
            PillarSummary {
                pillar,
                errors,
                warnings,
                status,
            }
        })
        .collect();

    LintResult {
        capture_id: audit.capture_id.clone(),
        map_name: audit.map_name.clone(),
        engine_version: audit.engine_version.clone(),
        frame_index: audit.frame_index,
        error_count,
        warning_count,
        diagnostics,
        pillar_summary,
        pixel_diff: pixel_diff_report,
    }
}

// =============================================================================
// E009 — Missing or unproven audit evidence (closes P2 #8 empty/omitted PASS)
// =============================================================================

fn check_e009_missing_evidence(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if let Some(missing_path) = &audit.missing_audit_file {
        score += 55.0;
        offenders.push(OffenderItem {
            name: "parity-audit.json".to_string(),
            detail: format!(
                "audit file missing on disk at `{missing_path}` (cannot certify render parity without telemetry)"
            ),
            impact_weight: 60.0,
        });
    }

    let check_vec_section = |offenders: &mut Vec<OffenderItem>,
                             score: &mut f64,
                             name: &str,
                             status: &EvidenceStatus,
                             len: usize| {
        match status {
            EvidenceStatus::Omitted => {
                *score += 18.0;
                offenders.push(OffenderItem {
                    name: name.to_string(),
                    detail: format!(
                        "section `{name}` was omitted from audit JSON (must be populated or marked EvidenceStatus::ProvenAbsent with non-empty reason)"
                    ),
                    impact_weight: 28.0,
                });
            }
            EvidenceStatus::ProvenAbsent { reason } => {
                if reason.trim().is_empty() {
                    *score += 18.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!(
                            "section `{name}` marked ProvenAbsent with an empty reason"
                        ),
                        impact_weight: 26.0,
                    });
                }
            }
            EvidenceStatus::Present => {
                if len == 0 {
                    *score += 16.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!(
                            "section `{name}` is an empty array `[]` without EvidenceStatus::ProvenAbsent {{ reason }}"
                        ),
                        impact_weight: 24.0,
                    });
                }
            }
        }
    };

    let check_opt_section = |offenders: &mut Vec<OffenderItem>,
                             score: &mut f64,
                             name: &str,
                             status: &EvidenceStatus,
                             present: bool| {
        match status {
            EvidenceStatus::Omitted => {
                *score += 20.0;
                offenders.push(OffenderItem {
                    name: name.to_string(),
                    detail: format!(
                        "required section `{name}` was omitted from audit JSON (must be present or ProvenAbsent with reason)"
                    ),
                    impact_weight: 30.0,
                });
            }
            EvidenceStatus::ProvenAbsent { reason } => {
                if reason.trim().is_empty() {
                    *score += 18.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!(
                            "section `{name}` marked ProvenAbsent with an empty reason"
                        ),
                        impact_weight: 26.0,
                    });
                }
            }
            EvidenceStatus::Present => {
                if !present {
                    *score += 20.0;
                    offenders.push(OffenderItem {
                        name: name.to_string(),
                        detail: format!("section `{name}` declared Present but value is null"),
                        impact_weight: 28.0,
                    });
                }
            }
        }
    };

    check_vec_section(
        &mut offenders,
        &mut score,
        "meshes",
        &audit.section_evidence.meshes,
        audit.meshes.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "materials",
        &audit.section_evidence.materials,
        audit.materials.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "textures",
        &audit.section_evidence.textures,
        audit.textures.len(),
    );
    check_vec_section(
        &mut offenders,
        &mut score,
        "landscape",
        &audit.section_evidence.landscape,
        audit.landscape.len(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "scene_lighting",
        &audit.section_evidence.scene_lighting,
        audit.scene_lighting.is_some(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "cutover",
        &audit.section_evidence.cutover,
        audit.cutover.is_some(),
    );
    check_opt_section(
        &mut offenders,
        &mut score,
        "shader_invariants",
        &audit.section_evidence.shader_invariants,
        audit.shader_invariants.is_some(),
    );

    if audit.map_name.trim().is_empty() {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "map_name".to_string(),
            detail: "map_name is missing or empty".to_string(),
            impact_weight: 16.0,
        });
    } else if audit.map_name_source == Some(MapNameSource::DefaultFallback) {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "map_name".to_string(),
            detail: format!(
                "map_name=\"{}\" came from hardcoded DefaultFallback instead of live UWorld",
                audit.map_name
            ),
            impact_weight: 16.0,
        });
    }

    if audit.resolution[0] == 0 || audit.resolution[1] == 0 {
        score += 10.0;
        offenders.push(OffenderItem {
            name: "resolution".to_string(),
            detail: format!(
                "capture resolution {}x{} is missing or zero",
                audit.resolution[0], audit.resolution[1]
            ),
            impact_weight: 14.0,
        });
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    Some(Diagnostic {
        code: "E009".to_string(),
        slug: "missing-evidence".to_string(),
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        impact_score: (55.0 + score * 0.45).min(100.0),
        title: format!(
            "{count} required audit evidence section(s) or metadata field(s) missing without EvidenceStatus::ProvenAbsent"
        ),
        offenders,
        notes: vec![
            "Omitted JSON sections or empty arrays never count as PASS; absent scene subsystems must be explicitly declared via EvidenceStatus::ProvenAbsent { reason }.".to_string(),
        ],
        help: vec![
            "Emit all 7 sections (meshes, materials, textures, landscape, scene_lighting, cutover, shader_invariants) in parity-audit.json, or include typed section_evidence ProvenAbsent reasons.".to_string(),
        ],
    })
}

// =============================================================================
// E001 — Nanite fallback, single-page leaf decode, or static triangle cap
// =============================================================================

fn check_e001_nanite(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_missing_tris: u64 = 0;
    let mut total_instances: u64 = 0;
    let mut root_only_count = 0usize;
    let mut lod0_fallback_count = 0usize;
    let mut missing_count = 0usize;
    let mut capped_or_single_page_count = 0usize;
    let mut unverified_leaf_count = 0usize;
    let mut total_impact = 0.0_f64;

    for mesh in &audit.meshes {
        let mut issues: Vec<String> = Vec::new();
        let mut is_degraded = false;

        match mesh.source {
            MeshGeometrySource::Missing => {
                missing_count += 1;
                is_degraded = true;
                issues.push("source=Missing".to_string());
            }
            MeshGeometrySource::NaniteRootOnly if mesh.has_nanite_resources => {
                root_only_count += 1;
                is_degraded = true;
                issues.push("source=NaniteRootOnly".to_string());
            }
            MeshGeometrySource::Lod0Fallback if mesh.has_nanite_resources => {
                lod0_fallback_count += 1;
                is_degraded = true;
                issues.push("source=Lod0Fallback".to_string());
            }
            MeshGeometrySource::NaniteLeafPages if mesh.has_nanite_resources => {
                // Close P2 #5 & P0 #4: never unconditionally PASS NaniteLeafPages!
                let single_page = match (
                    mesh.nanite_streamable_pages_decoded,
                    mesh.nanite_total_streamable_pages,
                ) {
                    (Some(dec), Some(tot)) if tot > 1 && dec <= 1 => {
                        issues.push(format!(
                            "single_page_nanite_leaf(decoded_pages={dec}/{tot})"
                        ));
                        true
                    }
                    (Some(0), Some(tot)) if tot > 0 => {
                        issues.push(format!("zero_pages_decoded(0/{tot})"));
                        true
                    }
                    _ => false,
                };

                let explicit_cap = mesh.static_triangle_cap_applied == Some(true);
                if explicit_cap {
                    let cap_str = mesh
                        .triangle_cap_limit
                        .map(|c| format!("(limit={c})"))
                        .unwrap_or_default();
                    issues.push(format!("static_triangle_cap_applied{cap_str}"));
                }

                // Catch static ~15k-16k triangle cap or >90% collapse even on legacy v1 JSON.
                let severe_ratio_cap = (mesh.nanite_input_tris >= 20_000
                    && mesh.decoded_tris.saturating_mul(10) < mesh.nanite_input_tris)
                    || (mesh.nanite_input_tris >= 50_000 && mesh.decoded_tris <= 16_384);
                if severe_ratio_cap {
                    issues.push(format!(
                        "nanite_static_tri_cap({}/{} = {:.1}%)",
                        mesh.decoded_tris,
                        mesh.nanite_input_tris,
                        (mesh.decoded_tris as f64) * 100.0
                            / (mesh.nanite_input_tris.max(1) as f64)
                    ));
                }

                // Impossible evidence must fail closed: more pages decoded than
                // exist, or more tris decoded than the Nanite input contains,
                // cannot certify leaf parity (counts are fabricated/misread).
                let invalid_page_count = matches!(
                    (
                        mesh.nanite_streamable_pages_decoded,
                        mesh.nanite_total_streamable_pages
                    ),
                    (Some(dec), Some(tot)) if dec > tot
                );
                if invalid_page_count {
                    issues.push(format!(
                        "invalid_page_count(decoded={:?} > total={:?})",
                        mesh.nanite_streamable_pages_decoded, mesh.nanite_total_streamable_pages
                    ));
                }
                let invalid_tri_count = mesh.nanite_input_tris > 0
                    && mesh.decoded_tris > mesh.nanite_input_tris;
                if invalid_tri_count {
                    issues.push(format!(
                        "invalid_tri_count(decoded={} > input={})",
                        mesh.decoded_tris, mesh.nanite_input_tris
                    ));
                }

                if single_page || explicit_cap || severe_ratio_cap {
                    capped_or_single_page_count += 1;
                    is_degraded = true;
                }
                if invalid_page_count || invalid_tri_count {
                    is_degraded = true;
                }

                if enforce_provenance
                    && mesh.nanite_input_tris >= 10_000
                    && (mesh.nanite_streamable_pages_decoded.is_none()
                        || mesh.nanite_total_streamable_pages.is_none()
                        || mesh.static_triangle_cap_applied.is_none())
                {
                    unverified_leaf_count += 1;
                    is_degraded = true;
                    issues.push("unverified_nanite_page_provenance".to_string());
                }
            }
            _ => {}
        }

        if !is_degraded {
            continue;
        }

        let missing_tris = mesh.nanite_input_tris.saturating_sub(mesh.decoded_tris);
        let inst = u64::from(mesh.instance_count.max(1));
        total_missing_tris = total_missing_tris.saturating_add(missing_tris.saturating_mul(inst));
        total_instances = total_instances.saturating_add(u64::from(mesh.instance_count));

        let loss_ratio = if mesh.nanite_input_tris > 0 {
            (missing_tris as f64) / (mesh.nanite_input_tris as f64)
        } else {
            1.0
        };
        // Severity-only weight, but sanitize anyway: an Inf coverage would
        // poison total_impact/offender weights into non-finite JSON values.
        let cov_raw = mesh.screen_coverage_pct.unwrap_or(1.0);
        let cov_boost = f64::from(if cov_raw.is_finite() { cov_raw.max(0.5) } else { 1.0 });
        let weight = (inst as f64) * loss_ratio.max(0.25) * cov_boost;
        total_impact += weight;

        let reason = mesh
            .fallback_reason
            .as_deref()
            .unwrap_or("unspecified fallback");
        offenders.push(OffenderItem {
            name: mesh.asset_name.clone(),
            detail: format!(
                "source={:?}, issues=[{}], tris={}/{} (-{}%), instances={}, reason=\"{}\"",
                mesh.source,
                issues.join(", "),
                mesh.decoded_tris,
                mesh.nanite_input_tris,
                (loss_ratio * 100.0).round() as u64,
                mesh.instance_count,
                reason
            ),
            impact_weight: weight,
        });
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    let impact_score = (total_impact.ln_1p() * 18.0).min(100.0);

    Some(Diagnostic {
        code: "E001".to_string(),
        slug: "nanite-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::NaniteGeometry,
        impact_score,
        title: format!(
            "{count} Nanite mesh asset(s) degraded ({root_only_count} RootData-only, {lod0_fallback_count} LOD0 fallback, {capped_or_single_page_count} static-cap/single-page leaf, {unverified_leaf_count} unverified provenance, {missing_count} missing; {total_instances} instances, {total_missing_tris} missing instance-tris)"
        ),
        offenders,
        notes: vec![
            "NaniteLeafPages is no longer unconditionally accepted: decoding 1 streamable page, applying a static triangle cap (e.g. ~15k/500k tris), or omitting page-decode provenance fails E001.".to_string(),
            format!("Total instanced triangles lost across frame: {total_missing_tris}."),
        ],
        help: vec![
            "Consume native per-view Nanite cluster visibility/pages without static triangle caps, and emit nanite_streamable_pages_decoded, nanite_total_streamable_pages, and static_triangle_cap_applied=false.".to_string(),
        ],
    })
}

// =============================================================================
// E002 — Material silent fallback / unverified bindings / neutral-view spoof
// =============================================================================

fn check_e002_materials(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut total_instances: u64 = 0;
    let mut unverified_count = 0usize;
    let mut spoofed_count = 0usize;

    for mat in &audit.materials {
        let mut broken_channels = Vec::new();
        if mat.albedo_status.is_degraded() {
            broken_channels.push(format!("albedo={:?}", mat.albedo_status));
        }

        let sm = mat.shading_model.to_ascii_lowercase();
        let is_lit = !sm.contains("unlit");
        let is_sss = sm.contains("subsurface") || sm.contains("foliage");
        let bm = mat.blend_mode.to_ascii_lowercase();
        let needs_opacity = bm.contains("masked") || bm.contains("translucent");

        if is_lit && mat.normal_status.is_degraded() {
            broken_channels.push(format!("normal={:?}", mat.normal_status));
        }
        if is_lit && mat.orm_status.is_degraded() {
            broken_channels.push(format!("orm={:?}", mat.orm_status));
        }
        if mat.emissive_status.is_degraded() {
            broken_channels.push(format!("emissive={:?}", mat.emissive_status));
        }
        if is_sss && mat.subsurface_status.is_degraded() {
            broken_channels.push(format!("subsurface={:?}", mat.subsurface_status));
        }
        if needs_opacity && mat.opacity_status.is_degraded() {
            broken_channels.push(format!("opacity={:?}", mat.opacity_status));
        }
        if bm.contains("translucent") && mat.opacity_status != crate::audit::ChannelStatus::Mapped {
            if !mat.opacity_status.is_degraded() {
                broken_channels.push(format!("translucent_opacity={:?}", mat.opacity_status));
            }
        }

        // Close P2 #3: reject tint/obelisk exemptions, neutral-view substitutions, and unverified Mapped claims.
        let mut prov_issues = Vec::new();
        if mat.neutral_view_substituted == Some(true)
            || mat.binding_provenance == Some(MaterialBindingProvenance::NeutralViewSubstituted)
        {
            spoofed_count += 1;
            prov_issues.push("neutral_view_substituted".to_string());
        }
        if mat.obelisk_or_name_exemption == Some(true)
            || mat.binding_provenance == Some(MaterialBindingProvenance::HeuristicOrTintExemption)
        {
            spoofed_count += 1;
            prov_issues.push("heuristic_or_obelisk_tint_exemption".to_string());
        }

        let claims_any_mapped = [
            mat.albedo_status,
            mat.normal_status,
            mat.orm_status,
            mat.emissive_status,
            mat.subsurface_status,
            mat.opacity_status,
        ]
        .contains(&crate::audit::ChannelStatus::Mapped);

        if enforce_provenance
            && claims_any_mapped
            && matches!(
                mat.binding_provenance,
                None | Some(MaterialBindingProvenance::Unverified)
            )
        {
            unverified_count += 1;
            prov_issues.push("unverified_material_binding_provenance".to_string());
        }

        let has_fallback = mat.fallback_reason.is_some();
        if !has_fallback && broken_channels.is_empty() && prov_issues.is_empty() {
            continue;
        }

        let inst = u64::from(mat.instance_count.max(1));
        total_instances = total_instances.saturating_add(u64::from(mat.instance_count));
        let severity_mult = (broken_channels.len().max(1) as f64)
            + (prov_issues.len() as f64) * 1.5
            + if has_fallback { 1.5 } else { 0.0 };
        let weight = (inst as f64) * severity_mult;
        total_impact += weight;

        let parent = mat.parent_name.as_deref().unwrap_or("<none>");
        let unmapped = if mat.unmapped_params.is_empty() {
            String::new()
        } else {
            format!(", unmapped_params=[{}]", mat.unmapped_params.join(", "))
        };
        let prov = if prov_issues.is_empty() {
            String::new()
        } else {
            format!(", provenance=[{}]", prov_issues.join(", "))
        };
        let reason = mat
            .fallback_reason
            .as_deref()
            .map(|r| format!(", fallback_reason=\"{r}\""))
            .unwrap_or_default();

        offenders.push(OffenderItem {
            name: mat.material_name.clone(),
            detail: format!(
                "parent={parent}, model={}/{}, degraded=[{}], instances={}{}{}{}",
                mat.shading_model,
                mat.blend_mode,
                broken_channels.join(", "),
                mat.instance_count,
                prov,
                unmapped,
                reason
            ),
            impact_weight: weight,
        });
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    let impact_score = (total_impact.ln_1p() * 16.0).min(96.0);

    Some(Diagnostic {
        code: "E002".to_string(),
        slug: "material-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Materials,
        impact_score,
        title: format!(
            "{count} material(s) fell back, dropped PBR channels, or lacked verified draw provenance ({spoofed_count} neutral/exemption spoofs, {unverified_count} unverified; {total_instances} instances)"
        ),
        offenders,
        notes: vec![
            "Reporting `Mapped` via scalar tint/obelisk exemption, neutral 1x1 view substitution, or without VerifiedDrawBindings provenance fails E002.".to_string(),
        ],
        help: vec![
            "Bind real shader/SRV resources at draw time without substituting 1x1 neutral views and record binding_provenance=VerifiedDrawBindings.".to_string(),
        ],
    })
}

// =============================================================================
// E003 — Unconditional texture mip ratio check + dim provenance + BC5 sRGB bug
// =============================================================================

fn check_e003_textures(audit: &StrictParityAudit, enforce_provenance: bool) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut mip_degraded_count = 0usize;
    let mut vt_unreadable_count = 0usize;
    let mut neutral_fallback_count = 0usize;
    let mut normal_srgb_bug_count = 0usize;
    let mut provenance_fail_count = 0usize;

    for tex in &audit.textures {
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);

        // Close P2 #3 (`MI_Shared_Rocks` loophole): run mip ratio checks UNCONDITIONALLY,
        // never trusting whether producer declared `TextureAuditStatus::MipDegraded`!
        let zero_dim = tex.source_dim[0] == 0
            || tex.source_dim[1] == 0
            || tex.decoded_dim[0] == 0
            || tex.decoded_dim[1] == 0;
        let severe_mip = zero_dim
            || (src_max >= 512 && dec_max < 256)
            || (src_max >= 2048 && dec_max < 512)
            || (src_max > 1 && dec_max <= 1);
        let is_neutral =
            tex.status == TextureAuditStatus::Neutral1x1Fallback || tex.neutral_view_bound == Some(true);
        let is_gpu_only = tex.status == TextureAuditStatus::GpuOnlyUnreadable;
        let is_bc5 = tex.pixel_format.eq_ignore_ascii_case("BC5")
            || tex.pixel_format.to_ascii_uppercase().contains("BC5");
        let srgb_normal_bug = (tex.is_normal_map || is_bc5) && tex.is_srgb_gpu;

        let prov_bad = match tex.dims_provenance {
            Some(TextureDimsProvenance::InferredFromAlbedoOrFloor) => {
                Some("dims_inferred_from_albedo_or_256px_floor")
            }
            Some(TextureDimsProvenance::SourceCopiedFromDecoded) => {
                Some("source_dim_copied_from_decoded_dim")
            }
            Some(TextureDimsProvenance::Unverified) if enforce_provenance => {
                Some("unverified_texture_dims_provenance")
            }
            None if enforce_provenance => Some("missing_texture_dims_provenance"),
            _ => None,
        };

        if !severe_mip && !is_neutral && !is_gpu_only && !srgb_normal_bug && prov_bad.is_none() {
            continue;
        }

        let mut tags = Vec::new();
        let mut severity_mult = 0.0_f64;
        if severe_mip {
            mip_degraded_count += 1;
            tags.push(format!(
                "mip_degraded({}x{} -> {}x{}, declared={:?})",
                tex.source_dim[0], tex.source_dim[1], tex.decoded_dim[0], tex.decoded_dim[1], tex.status
            ));
            severity_mult += 2.2;
        }
        if is_neutral {
            neutral_fallback_count += 1;
            tags.push("neutral_1x1_fallback".to_string());
            severity_mult += 3.0;
        }
        if is_gpu_only {
            vt_unreadable_count += 1;
            tags.push(if tex.is_virtual_texture {
                "vt_gpu_only_unreadable".to_string()
            } else {
                "gpu_only_unreadable".to_string()
            });
            severity_mult += 2.5;
        }
        if srgb_normal_bug {
            normal_srgb_bug_count += 1;
            tags.push(format!(
                "srgb_normal_bug(fmt={}, is_srgb_gpu=true)",
                tex.pixel_format
            ));
            severity_mult += 3.5;
        }
        if let Some(p) = prov_bad {
            provenance_fail_count += 1;
            tags.push(p.to_string());
            severity_mult += 2.0;
        }

        let uses = f64::from(tex.usage_count.max(1));
        let weight = uses * severity_mult;
        total_impact += weight;

        offenders.push(OffenderItem {
            name: tex.texture_name.clone(),
            detail: format!(
                "fmt={}, vt={}, status={:?}, issues=[{}], usages={}",
                tex.pixel_format,
                tex.is_virtual_texture,
                tex.status,
                tags.join(", "),
                tex.usage_count
            ),
            impact_weight: weight,
        });
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    let impact_score = (total_impact.ln_1p() * 15.0).min(94.0);

    Some(Diagnostic {
        code: "E003".to_string(),
        slug: "texture-degradation".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Textures,
        impact_score,
        title: format!(
            "{count} texture(s) degraded or unverified ({mip_degraded_count} severe mip loss, {vt_unreadable_count} GPU-only/VT miss, {neutral_fallback_count} 1x1/neutral fallback, {normal_srgb_bug_count} normal/BC5 sRGB bug, {provenance_fail_count} dim-provenance failure)"
        ),
        offenders,
        notes: vec![
            "E003 enforces mip ratios unconditionally regardless of producer-declared TextureAuditStatus, and rejects normal/ORM dims inferred from albedo or non-VT source dims copied from decoded dims.".to_string(),
        ],
        help: vec![
            "Read authored source dimensions directly from UTexture2D/VT headers, verify GPU VkImageView dimensions/formats, and set dims_provenance=VerifiedSourceAndGpuView.".to_string(),
        ],
    })
}

// =============================================================================
// E004 — Landscape fallback weight flags, truncated layers, or missing textures
// =============================================================================

fn check_e004_landscape_weightmaps(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut synthetic_count = 0usize;
    let mut missing_weightmap_count = 0usize;
    let mut fallback_flag_count = 0usize;
    let mut missing_layer_tex_tiles = 0usize;
    let total_tiles = audit.landscape.len();

    for tile in &audit.landscape {
        let mut issues = Vec::new();
        let mut weight = 0.0_f64;

        match tile.weightmap_source {
            WeightmapSource::RealUeWeightmap => {
                // Close P2 #4: RealUeWeightmap MUST NOT ignore used_fallback_weights!
                if tile.used_fallback_weights == Some(true) {
                    fallback_flag_count += 1;
                    issues.push("used_fallback_weights=true(despite RealUeWeightmap)".to_string());
                    weight += 12.0;
                } else if enforce_provenance && tile.used_fallback_weights.is_none() {
                    fallback_flag_count += 1;
                    issues.push("used_fallback_weights=unverified(omitted)".to_string());
                    weight += 8.0;
                }
            }
            WeightmapSource::SyntheticSlopeFallback => {
                synthetic_count += 1;
                issues.push("weightmap=SyntheticSlopeFallback".to_string());
                weight += 10.0;
            }
            WeightmapSource::Missing => {
                missing_weightmap_count += 1;
                issues.push("weightmap=Missing".to_string());
                weight += 14.0;
            }
        }

        if let Some(trunc) = tile.weightmap_truncated_layers {
            if trunc > 0 {
                issues.push(format!("weightmap_truncated_layers={trunc}"));
                weight += 6.0 * f64::from(trunc);
            }
        }

        if enforce_provenance && tile.layer_names.is_empty() {
            missing_layer_tex_tiles += 1;
            issues.push("layer_names=[] (no landscape layers bound)".to_string());
            weight += 8.0;
        }

        if !tile.missing_layer_textures.is_empty() {
            missing_layer_tex_tiles += 1;
            issues.push(format!(
                "missing_layer_textures=[{}]",
                tile.missing_layer_textures.join(", ")
            ));
            weight += 6.0 * (tile.missing_layer_textures.len() as f64);
        }

        if !issues.is_empty() {
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "layers=[{}], {}",
                    tile.layer_names.join(", "),
                    issues.join("; ")
                ),
                impact_weight: weight,
            });
        }
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let affected = offenders.len();
    let ratio = (affected as f64) / (total_tiles.max(1) as f64);
    let impact_score = (55.0 + ratio * 38.0).min(95.0);

    Some(Diagnostic {
        code: "E004".to_string(),
        slug: "landscape-weightmap".to_string(),
        severity: Severity::Error,
        pillar: Pillar::Landscape,
        impact_score,
        title: format!(
            "{affected}/{total_tiles} landscape tile(s) failed weightmap/layer parity ({synthetic_count} synthetic slope, {fallback_flag_count} fallback-weight flag/unverified, {missing_weightmap_count} missing weightmap, {missing_layer_tex_tiles} missing layer textures)"
        ),
        offenders,
        notes: vec![
            "Declaring RealUeWeightmap while used_fallback_weights=true (or omitting used_fallback_weights) fails E004.".to_string(),
        ],
        help: vec![
            "Bind real UE5 landscape weightmap allocations without fallback weights or 8-layer truncation, and emit used_fallback_weights=false with verified layer textures.".to_string(),
        ],
    })
}

// =============================================================================
// E005 — Foliage / beach clutter dropped OR circular synthetic scatter reference
// =============================================================================

fn check_e005_clutter_dropped(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let mut total_ue: u64 = 0;
    let mut total_drawn: u64 = 0;
    let mut offenders = Vec::new();
    let mut zero_clutter_with_grass = 0usize;
    let mut synthetic_ref_tiles = 0usize;
    let mut overshoot_tiles = 0usize;

    for tile in &audit.landscape {
        total_ue = total_ue.saturating_add(u64::from(tile.ue_foliage_instances));
        total_drawn = total_drawn.saturating_add(u64::from(tile.drawn_clutter_instances));

        let dropped = tile
            .ue_foliage_instances
            .saturating_sub(tile.drawn_clutter_instances);
        let tile_drop_ratio = if tile.ue_foliage_instances > 0 {
            f64::from(dropped) / f64::from(tile.ue_foliage_instances)
        } else if tile.ue_grass_varieties > 0 && tile.drawn_clutter_instances == 0 {
            1.0
        } else {
            0.0
        };

        let zero_grass_tile = tile.ue_grass_varieties > 0 && tile.drawn_clutter_instances == 0;
        if zero_grass_tile {
            zero_clutter_with_grass += 1;
        }

        // Close P2 #4: fail on synthetic/host-capped scatter references (circular ground truth!).
        let mut ref_issues = Vec::new();
        if tile.clutter_reference_source == Some(ClutterReferenceSource::HostSyntheticScatter) {
            ref_issues.push("clutter_reference=HostSyntheticScatter".to_string());
        }
        if tile.host_scatter_capped == Some(true) {
            ref_issues.push("host_scatter_capped=true".to_string());
        }
        if enforce_provenance
            && (tile.ue_grass_varieties > 0 || tile.ue_foliage_instances > 0)
            && matches!(
                tile.clutter_reference_source,
                None | Some(ClutterReferenceSource::Unverified)
            )
        {
            if tile.ue_grass_varieties >= 16 && tile.ue_foliage_instances <= 1_536 {
                ref_issues.push(format!(
                    "unverified_and_suspected_host_scatter_cap(varieties={}, ref_inst={})",
                    tile.ue_grass_varieties, tile.ue_foliage_instances
                ));
            } else {
                ref_issues.push("unverified_clutter_reference_source".to_string());
            }
        }
        if !ref_issues.is_empty() {
            synthetic_ref_tiles += 1;
        }

        // Drawn > UE ground truth is impossible evidence (the producer draws
        // only from the UE-published pool); `saturating_sub` above masked it
        // as "0 dropped". Fail closed on fabricated/overshoot counts.
        let overshoot = tile.ue_foliage_instances > 0
            && tile.drawn_clutter_instances > tile.ue_foliage_instances;
        if overshoot {
            overshoot_tiles += 1;
            ref_issues.push(format!(
                "invalid_drawn_overshoot(drawn={} > ue={})",
                tile.drawn_clutter_instances, tile.ue_foliage_instances
            ));
        }

        if tile_drop_ratio > 0.10 || zero_grass_tile || !ref_issues.is_empty() {
            let base_weight = f64::from(
                dropped.max(tile.ue_grass_varieties.saturating_mul(50)),
            ) * tile_drop_ratio.max(0.5);
            let weight = base_weight + (ref_issues.len() as f64) * 250.0;
            let ref_str = if ref_issues.is_empty() {
                String::new()
            } else {
                format!(", provenance=[{}]", ref_issues.join(", "))
            };
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "drawn={}/{} (-{:.1}%), ue_grass_varieties={}, culled_by_proj={:.1}%{}",
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances,
                    tile_drop_ratio * 100.0,
                    tile.ue_grass_varieties,
                    tile.culled_by_proj_ratio * 100.0,
                    ref_str
                ),
                impact_weight: weight,
            });
        }
    }

    let overall_drop_ratio = if total_ue > 0 {
        (total_ue.saturating_sub(total_drawn) as f64) / (total_ue as f64)
    } else {
        0.0
    };

    let triggered = (total_ue > 0 && (total_drawn == 0 || overall_drop_ratio > 0.10))
        || zero_clutter_with_grass > 0
        || synthetic_ref_tiles > 0
        || overshoot_tiles > 0;
    if !triggered {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let impact_score = (52.0
        + overall_drop_ratio * 35.0
        + if synthetic_ref_tiles > 0 { 12.0 } else { 0.0 })
    .min(94.0);

    Some(Diagnostic {
        code: "E005".to_string(),
        slug: "clutter-dropped".to_string(),
        severity: Severity::Error,
        pillar: Pillar::FoliageClutter,
        impact_score,
        title: format!(
            "Foliage & beach clutter failed parity: drew {total_drawn}/{total_ue} instances (-{:.1}%; {zero_clutter_with_grass} tile(s) drew 0 clutter, {synthetic_ref_tiles} tile(s) used synthetic/host-capped or unverified scatter reference, {overshoot_tiles} tile(s) with drawn > UE ground truth)",
            overall_drop_ratio * 100.0
        ),
        offenders,
        notes: vec![
            "Comparing drawn clutter against the host's own capped synthetic scatter (<=16 rules / 1536 instances) is a circular false-PASS.".to_string(),
        ],
        help: vec![
            "Ingest published UE5 Landscape Grass / HISM PerInstanceSMData buffers and record clutter_reference_source=UePublishedInstanceBuffers with host_scatter_capped=false.".to_string(),
        ],
    })
}

// =============================================================================
// E006 — Lighting drift, missing presence flags, fallback overwrite, post-clamps
// =============================================================================

struct LightingDriftEntry {
    param: &'static str,
    ue_str: String,
    vk_str: String,
    delta_str: String,
    ratio_to_limit: f64,
    offset_hint: &'static str,
}

fn compute_lighting_drifts(ue: &LightingState, vk: &LightingState) -> Vec<LightingDriftEntry> {
    let mut drifts = Vec::new();

    // Always emit the sun_dir drift: a non-finite angle (NaN/Inf sun_dir
    // component) must fail closed (ratio pinned to +Inf below), never be
    // silently skipped as it was when guarded by `angle_deg.is_finite()`.
    let angle_deg = angle_between_deg(ue.sun_dir, vk.sun_dir);
    drifts.push(LightingDriftEntry {
        param: "sun_dir",
        ue_str: fmt_vec3(ue.sun_dir),
        vk_str: fmt_vec3(vk.sun_dir),
        delta_str: format!("{angle_deg:.2} deg (limit 2.00 deg)"),
        ratio_to_limit: if angle_deg.is_finite() { angle_deg / 2.0 } else { f64::INFINITY },
        offset_hint: "UDirectionalLightComponent (SceneComponent::ComponentToWorld +0x0230, AtmosphereSunLightIndex +0x04AC)",
    });

    let sun_int_rel = rel_diff(ue.sun_intensity, vk.sun_intensity);
    drifts.push(LightingDriftEntry {
        param: "sun_intensity",
        ue_str: format!("{:.3}", ue.sun_intensity),
        vk_str: format!("{:.3}", vk.sun_intensity),
        delta_str: format!("{:.1}% (limit 10.0%)", sun_int_rel * 100.0),
        ratio_to_limit: sun_int_rel / 0.10,
        offset_hint: "ULightComponentBase::Intensity (+0x02BC) * FinalIntensityScale (+0x02C4)",
    });

    let sun_col_delta = max_vec3_diff(ue.sun_color, vk.sun_color);
    drifts.push(LightingDriftEntry {
        param: "sun_color",
        ue_str: fmt_vec3(ue.sun_color),
        vk_str: fmt_vec3(vk.sun_color),
        delta_str: format!("max_ch={sun_col_delta:.3} (limit 0.050)"),
        ratio_to_limit: sun_col_delta / 0.05,
        offset_hint: "ULightComponentBase::LightColor (+0x02D8) & ULightComponent::Temperature (+0x0310, bUseTemperature +0x031C)",
    });

    let sky_rel = rel_diff(ue.sky_intensity, vk.sky_intensity);
    drifts.push(LightingDriftEntry {
        param: "sky_intensity",
        ue_str: format!("{:.3}", ue.sky_intensity),
        vk_str: format!("{:.3}", vk.sky_intensity),
        delta_str: format!("{:.1}% (limit 15.0%)", sky_rel * 100.0),
        ratio_to_limit: sky_rel / 0.15,
        offset_hint: "USkyLightComponent::Intensity (+0x02BC inherited) & LowerHemisphereColor (+0x0330)",
    });

    let fog_d_rel = rel_diff(ue.fog_density, vk.fog_density);
    drifts.push(LightingDriftEntry {
        param: "fog_density",
        ue_str: format!("{:.5}", ue.fog_density),
        vk_str: format!("{:.5}", vk.fog_density),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_d_rel * 100.0),
        ratio_to_limit: fog_d_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogDensity (+0x029C)",
    });

    let fog_h_rel = rel_diff(ue.fog_height_falloff, vk.fog_height_falloff);
    drifts.push(LightingDriftEntry {
        param: "fog_height_falloff",
        ue_str: format!("{:.4}", ue.fog_height_falloff),
        vk_str: format!("{:.4}", vk.fog_height_falloff),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_h_rel * 100.0),
        ratio_to_limit: fog_h_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogHeightFalloff (+0x02A0)",
    });

    let cloud_b_abs = abs_diff_f64(ue.cloud_bottom_km, vk.cloud_bottom_km);
    drifts.push(LightingDriftEntry {
        param: "cloud_bottom_km",
        ue_str: format!("{:.2} km", ue.cloud_bottom_km),
        vk_str: format!("{:.2} km", vk.cloud_bottom_km),
        delta_str: format!("{cloud_b_abs:.2} km (limit 0.25 km)"),
        ratio_to_limit: cloud_b_abs / 0.25,
        offset_hint: "UVolumetricCloudComponent::LayerBottomAltitude (+0x0298)",
    });

    let cloud_h_abs = abs_diff_f64(ue.cloud_height_km, vk.cloud_height_km);
    drifts.push(LightingDriftEntry {
        param: "cloud_height_km",
        ue_str: format!("{:.2} km", ue.cloud_height_km),
        vk_str: format!("{:.2} km", vk.cloud_height_km),
        delta_str: format!("{cloud_h_abs:.2} km (limit 0.50 km)"),
        ratio_to_limit: cloud_h_abs / 0.50,
        offset_hint: "UVolumetricCloudComponent::LayerHeight (+0x029C)",
    });

    let ev_abs = abs_diff_f64(ue.exposure_ev100, vk.exposure_ev100);
    drifts.push(LightingDriftEntry {
        param: "exposure_ev100",
        ue_str: format!("{:+.2} EV", ue.exposure_ev100),
        vk_str: format!("{:+.2} EV", vk.exposure_ev100),
        delta_str: format!("{ev_abs:.2} EV (limit 0.25 EV)"),
        ratio_to_limit: ev_abs / 0.25,
        offset_hint: "APostProcessVolume::Settings (+0x04F0) -> AutoExposureBias (+0x04BC) + GlobalExposureCompensationOffset (+0x1720)",
    });

    let water_abs = abs_diff_f64(ue.water_level_z, vk.water_level_z);
    drifts.push(LightingDriftEntry {
        param: "water_level_z",
        ue_str: format!("{:.1} cm", ue.water_level_z),
        vk_str: format!("{:.1} cm", vk.water_level_z),
        delta_str: format!("{water_abs:.1} cm (limit 5.0 cm)"),
        ratio_to_limit: water_abs / 5.0,
        offset_hint: "UWaterMeshComponent::FarDistanceMeshHeightWithoutOcean (+0x0930)",
    });

    drifts
}

fn missing_lighting_flag_names(mask: u32) -> Vec<&'static str> {
    let required = [
        (SCENE_LIGHTING_HAS_SUN, "SUN"),
        (SCENE_LIGHTING_HAS_SKY_LIGHT, "SKY_LIGHT"),
        (SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, "VOLUMETRIC_CLOUD"),
        (SCENE_LIGHTING_HAS_HEIGHT_FOG, "HEIGHT_FOG"),
        (SCENE_LIGHTING_HAS_POST_PROCESS, "POST_PROCESS"),
        (SCENE_LIGHTING_HAS_WATER_LEVEL, "WATER_LEVEL"),
    ];
    required
        .iter()
        .filter(|(bit, _)| (mask & bit) == 0)
        .map(|(_, name)| *name)
        .collect()
}

fn check_e006_lighting_drift(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let sl = audit.scene_lighting.as_ref()?;
    let drifts = compute_lighting_drifts(&sl.ue_truth, &sl.vulkan_uniforms);

    let mut offenders = Vec::new();
    let mut help_lines = Vec::new();
    let mut max_ratio = 0.0_f64;

    for d in drifts {
        // Fail closed on non-finite ratio (NaN > 1.0 is false); clamp the
        // offender weight so an `Inf` ratio never serializes as JSON null.
        if !d.ratio_to_limit.is_finite() || d.ratio_to_limit > 1.0 {
            if d.ratio_to_limit > max_ratio {
                max_ratio = d.ratio_to_limit;
            }
            offenders.push(OffenderItem {
                name: d.param.to_string(),
                detail: format!(
                    "ue5={} vs vulkan={}, delta={}",
                    d.ue_str, d.vk_str, d.delta_str
                ),
                impact_weight: d.ratio_to_limit.min(100.0) * 10.0,
            });
            help_lines.push(format!("Wire `{}` from {}.", d.param, d.offset_hint));
        }
    }

    // Close P2 #1 & #6: require field presence flags, reject fallback overwrite and post-shader clamps!
    if enforce_provenance {
        match sl.ue_present_flags {
            None => {
                max_ratio = max_ratio.max(3.0);
                offenders.push(OffenderItem {
                    name: "ue_present_flags".to_string(),
                    detail: format!(
                        "missing UE5 lighting subsystem presence bitmask (required mask={:#04x})",
                        REQUIRED_LIGHTING_PRESENT_FLAGS
                    ),
                    impact_weight: 32.0,
                });
                help_lines.push(
                    "Export LiveSceneLightingPod::present_flags into scene_lighting.ue_present_flags.".to_string(),
                );
            }
            Some(mask) => {
                let missing = missing_lighting_flag_names(mask);
                if !missing.is_empty() {
                    max_ratio = max_ratio.max(3.0);
                    offenders.push(OffenderItem {
                        name: "ue_present_flags".to_string(),
                        detail: format!(
                            "missing required UE5 lighting components: [{}] (mask={mask:#04x})",
                            missing.join(", ")
                        ),
                        impact_weight: 28.0 + (missing.len() as f64) * 4.0,
                    });
                    help_lines.push(
                        "Extract live UE5 Sun, SkyLight, VolumetricCloud, HeightFog, PostProcess, and WaterLevel before cutover.".to_string(),
                    );
                }
            }
        }
    }

    if sl.ue_truth_overwritten_from_fallback == Some(true) {
        max_ratio = max_ratio.max(3.5);
        offenders.push(OffenderItem {
            name: "ue_truth_overwritten_from_fallback".to_string(),
            detail: "UE5 ground truth was overwritten with Vulkan fallback constant (e.g. cloud_bottom_km)".to_string(),
            impact_weight: 35.0,
        });
        help_lines.push(
            "Never overwrite ue_truth fields with Vulkan defaults before parity comparison.".to_string(),
        );
    }

    if !sl.post_shader_clamps.is_empty() {
        max_ratio = max_ratio.max(4.0);
        offenders.push(OffenderItem {
            name: "post_shader_clamps".to_string(),
            detail: format!(
                "shader mutates lighting after E006 comparison: [{}]",
                sl.post_shader_clamps.join(", ")
            ),
            impact_weight: 40.0,
        });
        help_lines.push(
            "Remove post-uniform lighting compression/clamps (e.g. effective_sun_intensity, fog density caps) in the post shader.".to_string(),
        );
    } else if enforce_provenance && sl.post_shader_clamps_verified_none != Some(true) {
        max_ratio = max_ratio.max(2.5);
        offenders.push(OffenderItem {
            name: "post_shader_clamps_verified_none".to_string(),
            detail: "post_shader_clamps_verified_none is not true (unverified whether WGSL compresses sun/fog after uniform upload)".to_string(),
            impact_weight: 28.0,
        });
        help_lines.push(
            "Verify zero post-uniform lighting clamps in the post shader and emit post_shader_clamps_verified_none=true.".to_string(),
        );
    }

    if sl.scene_epoch_matched == Some(false) {
        max_ratio = max_ratio.max(3.0);
        offenders.push(OffenderItem {
            name: "scene_epoch_matched".to_string(),
            detail: "audit lighting snapshot came from a different scene epoch than the rendered frame".to_string(),
            impact_weight: 30.0,
        });
        help_lines.push(
            "Tie lighting audit export to the exact rendered frame's immutable scene epoch.".to_string(),
        );
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    let impact_score = (50.0 + (count as f64) * 5.0 + max_ratio.min(10.0) * 2.0).min(95.0);

    Some(Diagnostic {
        code: "E006".to_string(),
        slug: "lighting-atmosphere-drift".to_string(),
        severity: Severity::Error,
        pillar: Pillar::LightingAtmosphere,
        impact_score,
        title: format!(
            "{count} lighting/atmosphere drift, missing presence-flag, or post-shader clamp violation(s)"
        ),
        offenders,
        notes: vec![
            "Matching 10 scalars without UE5 presence flags, or compressing sun/fog inside WGSL after E006 compares uniforms, fails E006.".to_string(),
        ],
        help: help_lines,
    })
}

// =============================================================================
// E007 — Slate cutover fallback or missing same-frame composition receipt
// =============================================================================

fn check_e007_slate_cutover(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let c = audit.cutover.as_ref()?;
    let fmt_upper = c.slate_format.to_ascii_uppercase();
    let bad_format = fmt_upper.contains("R10G10B10A2")
        || (!fmt_upper.contains("R8G8B8A8") && !fmt_upper.contains("B8G8R8A8"));
    let bad_mode = c.slate_rt_mode != SlateRtMode::DedicatedRgba8Redirect;
    let zero_draws = c.slate_draws_redirected == 0;
    let has_interop_errs = c.interop_errors > 0;

    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if bad_mode {
        score += 18.0;
        let reason = c
            .fallback_reason
            .as_deref()
            .unwrap_or("no fallback reason recorded");
        offenders.push(OffenderItem {
            name: "slate_rt_mode".to_string(),
            detail: format!(
                "mode={:?} (expected DedicatedRgba8Redirect), reason=\"{reason}\"",
                c.slate_rt_mode
            ),
            impact_weight: 30.0,
        });
    }
    if bad_format {
        score += 15.0;
        offenders.push(OffenderItem {
            name: "slate_format".to_string(),
            detail: format!(
                "format={} (expected R8G8B8A8_UNORM/B8G8R8A8_UNORM; 2-bit alpha destroys translucent UI)",
                c.slate_format
            ),
            impact_weight: 28.0,
        });
    }
    if zero_draws {
        score += 12.0;
        offenders.push(OffenderItem {
            name: "slate_draws_redirected".to_string(),
            detail: "0 Slate draw calls redirected to dedicated RGBA8 RT".to_string(),
            impact_weight: 24.0,
        });
    }
    if has_interop_errs {
        score += 10.0;
        offenders.push(OffenderItem {
            name: "interop_errors".to_string(),
            detail: format!(
                "{} D3D12/D3D11 <-> Vulkan swapchain interop error(s)",
                c.interop_errors
            ),
            impact_weight: 22.0,
        });
    }

    // Close P2 #7: require a same-frame composition receipt with typed format & present outcome!
    if enforce_provenance {
        match &c.composition_receipt {
            None => {
                score += 22.0;
                offenders.push(OffenderItem {
                    name: "composition_receipt".to_string(),
                    detail: format!(
                        "missing same-frame FrameCompositionReceipt (historical cumulative slate_draws_redirected={} is insufficient)",
                        c.slate_draws_redirected
                    ),
                    impact_weight: 34.0,
                });
            }
            Some(receipt) => {
                if receipt.frame_index != audit.frame_index {
                    score += 20.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.frame_index".to_string(),
                        detail: format!(
                            "stale receipt frame_index={} != audit frame_index={}",
                            receipt.frame_index, audit.frame_index
                        ),
                        impact_weight: 32.0,
                    });
                }
                if !receipt.from_client_telemetry {
                    score += 20.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.from_client_telemetry".to_string(),
                        detail: "cutover receipt was host-invented without live client telemetry".to_string(),
                        impact_weight: 32.0,
                    });
                }
                if !receipt.typed_slate_format.has_full_8bit_alpha() {
                    score += 18.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.typed_slate_format".to_string(),
                        detail: format!(
                            "typed format={:?} lacks 8-bit alpha",
                            receipt.typed_slate_format
                        ),
                        impact_weight: 30.0,
                    });
                }
                if receipt.present_outcome != PresentOutcome::CompositedPresented {
                    score += 22.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.present_outcome".to_string(),
                        detail: format!(
                            "present_outcome={:?} (expected CompositedPresented)",
                            receipt.present_outcome
                        ),
                        impact_weight: 34.0,
                    });
                }
                if receipt.frame_slate_draws == 0 {
                    score += 14.0;
                    offenders.push(OffenderItem {
                        name: "composition_receipt.frame_slate_draws".to_string(),
                        detail: "0 Slate draws redirected on this frame (cannot rely on historical counter)".to_string(),
                        impact_weight: 26.0,
                    });
                }
            }
        }
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    Some(Diagnostic {
        code: "E007".to_string(),
        slug: "slate-cutover-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::SlateCutover,
        impact_score: (60.0 + score).min(97.0),
        title: format!(
            "Slate HUD cutover failed strict receipt/format checks: mode={:?}, format={}, draws={}, interop_errors={}",
            c.slate_rt_mode, c.slate_format, c.slate_draws_redirected, c.interop_errors
        ),
        offenders,
        notes: vec![
            "A cumulative historical redirect counter or host-invented DedicatedRgba8Redirect cannot certify the captured frame; E007 requires a same-frame FrameCompositionReceipt from client telemetry.".to_string(),
        ],
        help: vec![
            "Emit a same-frame composition_receipt matching audit.frame_index with typed_slate_format=R8G8B8A8Unorm, frame_slate_draws>0, present_outcome=CompositedPresented, and from_client_telemetry=true.".to_string(),
        ],
    })
}

// =============================================================================
// E008 — Shader & geometry invariants (reject comment checks & hardcoded flags)
// =============================================================================

fn check_e008_shader_invariants(
    audit: &StrictParityAudit,
    enforce_provenance: bool,
) -> Option<Diagnostic> {
    let inv = audit.shader_invariants.as_ref()?;
    let mut offenders = Vec::new();
    let mut score = 0.0_f64;

    if inv.normal_y_convention != NormalYConvention::DirectXMinusY {
        score += 38.0;
        offenders.push(OffenderItem {
            name: "normal_y_convention".to_string(),
            detail: format!(
                "{:?} (UE5 tangent-space normals require DirectXMinusY green-channel flip)",
                inv.normal_y_convention
            ),
            impact_weight: 40.0,
        });
    }

    // Close P2 #5: reject comment-based WGSL normal checks!
    if let Some(excerpt) = &inv.wgsl_source_excerpt {
        if verify_wgsl_normal_y_code(excerpt) != NormalYConvention::DirectXMinusY {
            score += 36.0;
            offenders.push(OffenderItem {
                name: "wgsl_normal_y_executable_check".to_string(),
                detail: "comment-stripped WGSL excerpt contains no executable DirectX -Y normal flip (comment-only mention rejected)".to_string(),
                impact_weight: 38.0,
            });
        }
    }
    if enforce_provenance
        && inv.normal_y_provenance
            != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState)
    {
        score += 24.0;
        offenders.push(OffenderItem {
            name: "normal_y_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting comment/substring heuristic or omitted provenance)",
                inv.normal_y_provenance
            ),
            impact_weight: 30.0,
        });
    }

    if !inv.srgb_albedo_decoded_linear {
        score += 30.0;
        offenders.push(OffenderItem {
            name: "srgb_albedo_decoded_linear".to_string(),
            detail: "false (albedo textures sampled without sRGB -> linear decode wash out shadows/saturation)".to_string(),
            impact_weight: 35.0,
        });
    } else if enforce_provenance
        && inv.srgb_albedo_provenance
            != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState)
    {
        score += 22.0;
        offenders.push(OffenderItem {
            name: "srgb_albedo_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting hardcoded `true` sRGB albedo flag)",
                inv.srgb_albedo_provenance
            ),
            impact_weight: 28.0,
        });
    }

    if !inv.linear_orm_no_srgb {
        score += 26.0;
        offenders.push(OffenderItem {
            name: "linear_orm_no_srgb".to_string(),
            detail: "false (ORM roughness/metallic/AO maps decoded as sRGB distort PBR specular lobes)".to_string(),
            impact_weight: 30.0,
        });
    } else if enforce_provenance
        && inv.linear_orm_provenance
            != Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState)
    {
        score += 22.0;
        offenders.push(OffenderItem {
            name: "linear_orm_provenance".to_string(),
            detail: format!(
                "provenance={:?} (rejecting hardcoded `true` linear ORM flag)",
                inv.linear_orm_provenance
            ),
            impact_weight: 28.0,
        });
    }

    let non_finite_lighting = audit
        .scene_lighting
        .as_ref()
        .map(|sl| {
            count_non_finite_lighting(&sl.ue_truth)
                + count_non_finite_lighting(&sl.vulkan_uniforms)
        })
        .unwrap_or(0);
    if inv.nan_uniform_count > 0 || inv.inf_uniform_count > 0 || non_finite_lighting > 0 {
        score += 45.0;
        offenders.push(OffenderItem {
            name: "non_finite_scalars".to_string(),
            detail: format!(
                "nan_uniforms={}, inf_uniforms={}, non_finite_lighting_fields={non_finite_lighting}",
                inv.nan_uniform_count, inv.inf_uniform_count
            ),
            impact_weight: 50.0,
        });
    }

    if inv.unskinned_skeletal_draws > 0 {
        score += 32.0;
        offenders.push(OffenderItem {
            name: "unskinned_skeletal_draws".to_string(),
            detail: format!(
                "{}/{} skeletal mesh draw(s) rendered unskinned in static bind pose",
                inv.unskinned_skeletal_draws,
                inv.total_skeletal_draws.max(inv.unskinned_skeletal_draws)
            ),
            impact_weight: 34.0,
        });
    }

    let mut missing_tangent_meshes: Vec<(&str, u32)> = audit
        .meshes
        .iter()
        .filter(|m| m.uses_normal_map && !m.has_tangents && m.instance_count > 0)
        .map(|m| (m.asset_name.as_str(), m.instance_count))
        .collect();
    missing_tangent_meshes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    if !missing_tangent_meshes.is_empty() {
        let total_inst: u64 = missing_tangent_meshes
            .iter()
            .map(|(_, c)| u64::from(*c))
            .sum();
        score += 28.0;
        let sample: Vec<String> = missing_tangent_meshes
            .iter()
            .take(5)
            .map(|(n, c)| format!("{n} ({c} inst)"))
            .collect();
        offenders.push(OffenderItem {
            name: "missing_vertex_tangents".to_string(),
            detail: format!(
                "{} normal-mapped mesh(es) ({total_inst} instances) lack vertex tangents: {}",
                missing_tangent_meshes.len(),
                sample.join(", ")
            ),
            impact_weight: 32.0,
        });
    }

    // Close P2 #5: reject tangents inferred from size_of::<LiveVertex>()!
    if enforce_provenance {
        let mut unverified_tan: Vec<(&str, u32)> = audit
            .meshes
            .iter()
            .filter(|m| {
                m.uses_normal_map
                    && m.has_tangents
                    && m.instance_count > 0
                    && m.tangent_provenance != Some(TangentProvenance::VerifiedPerVertexStream)
            })
            .map(|m| (m.asset_name.as_str(), m.instance_count))
            .collect();
        unverified_tan.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        if !unverified_tan.is_empty() {
            let total_inst: u64 = unverified_tan.iter().map(|(_, c)| u64::from(*c)).sum();
            score += 22.0;
            let sample: Vec<String> = unverified_tan
                .iter()
                .take(5)
                .map(|(n, c)| format!("{n} ({c} inst)"))
                .collect();
            offenders.push(OffenderItem {
                name: "unverified_vertex_tangents".to_string(),
                detail: format!(
                    "{} normal-mapped mesh(es) ({total_inst} instances) lacked VerifiedPerVertexStream tangent provenance (rejecting size_of::<LiveVertex>() inference): {}",
                    unverified_tan.len(),
                    sample.join(", ")
                ),
                impact_weight: 29.0,
            });
        }
    }

    if offenders.is_empty() {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let count = offenders.len();
    Some(Diagnostic {
        code: "E008".to_string(),
        slug: "shader-geometry-invariants".to_string(),
        severity: Severity::Error,
        pillar: Pillar::ShaderInvariants,
        impact_score: score.min(98.0),
        title: format!("{count} shader/geometry shading invariant or provenance violation(s) detected"),
        offenders,
        notes: vec![
            "Comment-based WGSL normal checks, hardcoded `true` sRGB/ORM flags, and size_of::<LiveVertex>() tangent inference are rejected under strict E008.".to_string(),
        ],
        help: vec![
            "Verify DirectX -Y normal flip on comment-stripped executable WGSL, verify sRGB/UNORM from actual VkImageView formats, and record tangent_provenance=VerifiedPerVertexStream per mesh.".to_string(),
        ],
    })
}

// =============================================================================
// E010 — Deterministic whole-frame & 8x8 worst-tile visual pixel differential
// =============================================================================

fn check_e010_visual_pixel_diff(report: &PixelDiffReport) -> Option<Diagnostic> {
    if !report.has_failures() {
        return None;
    }

    let mut offenders = Vec::new();
    let wf = &report.whole_frame;

    if !report.whole_frame_failures.is_empty() {
        offenders.push(OffenderItem {
            name: format!("whole_frame [0..{}, 0..{}]", report.width, report.height),
            detail: format!(
                "deltaE(mean={:.2}, p95={:.2}, max={:.2}), ssim={:.4}, luma_jsd={:.4}, chroma_jsd={:.4}, HFx={:.3}x, luma_delta={:+.2}, clip_delta={:+.2}pp | failures=[{}]",
                wf.delta_e_mean,
                wf.delta_e_p95,
                wf.delta_e_max,
                wf.ssim,
                wf.luma_hist_jsd,
                wf.chroma_hist_jsd,
                wf.hf_ratio,
                wf.luma_mean_delta,
                wf.highlight_clip_delta_pct,
                report.whole_frame_failures.join("; ")
            ),
            impact_weight: 200.0 + wf.delta_e_mean * 2.0,
        });
    }

    for tile in &report.worst_tiles {
        if !tile.failed {
            continue;
        }
        let m = &tile.metrics;
        offenders.push(OffenderItem {
            name: tile.locator(),
            detail: format!(
                "deltaE(mean={:.2}, p95={:.2}, max={:.2}), ssim={:.4}, luma_jsd={:.4}, chroma_jsd={:.4}, HFx={:.3}x, luma_delta={:+.1}, clip_delta={:+.2}pp | reasons=[{}]",
                m.delta_e_mean,
                m.delta_e_p95,
                m.delta_e_max,
                m.ssim,
                m.luma_hist_jsd,
                m.chroma_hist_jsd,
                m.hf_ratio,
                m.luma_mean_delta,
                m.highlight_clip_delta_pct,
                tile.failure_reasons.join(", ")
            ),
            impact_weight: tile.severity_score,
        });
    }

    if let Some(base) = &report.baseline {
        for reg in base.regressions.iter().take(8) {
            offenders.push(OffenderItem {
                name: format!("baseline_regression({})", reg.scope),
                detail: reg.reason.clone(),
                impact_weight: 120.0 + reg.severity_score,
            });
        }
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let baseline_regs = report
        .baseline
        .as_ref()
        .map_or(0, |b| b.regressions.len());
    let tile_ratio = (report.failing_tile_count as f64) / ((report.grid[0] * report.grid[1]).max(1) as f64);
    let impact_score = (55.0 + wf.delta_e_mean * 1.5 + tile_ratio * 30.0).min(100.0);

    Some(Diagnostic {
        code: "E010".to_string(),
        slug: "visual-pixel-diff".to_string(),
        severity: Severity::Error,
        pillar: Pillar::VisualPixelDiff,
        impact_score,
        title: format!(
            "Visual pixel diff failed ({}x{}, {}/{} 8x8 tiles failed, {} baseline regression(s)): deltaE_mean={:.2}, p95={:.2}, ssim={:.4}, HFx={:.3}x, luma_jsd={:.4}, chroma_jsd={:.4}, clip_delta={:+.2}pp",
            report.width,
            report.height,
            report.failing_tile_count,
            report.grid[0] * report.grid[1],
            baseline_regs,
            wf.delta_e_mean,
            wf.delta_e_p95,
            wf.ssim,
            wf.hf_ratio,
            wf.luma_hist_jsd,
            wf.chroma_hist_jsd,
            wf.highlight_clip_delta_pct
        ),
        offenders,
        notes: vec![
            format!("Native PNG: {}", report.native_path),
            format!("Vulkan PNG: {}", report.vulkan_path),
        ],
        help: vec![
            "Inspect failing tile(col, row) [x0..x1, y0..y1] coordinates for water, shadows, obelisk emissive blowout, rock/clutter detail loss, and exposure mismatch.".to_string(),
        ],
    })
}

// =============================================================================
// W001–W006 Warnings
// =============================================================================

fn check_w001_nanite_budget(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for mesh in &audit.meshes {
        // W001 covers 10%..50% decode ratio (below 10% is now a hard E001 error).
        let is_e001_cap = (mesh.nanite_input_tris >= 20_000
            && mesh.decoded_tris.saturating_mul(10) < mesh.nanite_input_tris)
            || (mesh.nanite_input_tris >= 50_000 && mesh.decoded_tris <= 16_384);
        if mesh.has_nanite_resources
            && mesh.source == MeshGeometrySource::NaniteLeafPages
            && mesh.nanite_input_tris >= 1_000
            && mesh.decoded_tris.saturating_mul(2) < mesh.nanite_input_tris
            && !is_e001_cap
        {
            let ratio = (mesh.decoded_tris as f64) / (mesh.nanite_input_tris as f64);
            offenders.push(OffenderItem {
                name: mesh.asset_name.clone(),
                detail: format!(
                    "NaniteLeafPages decoded only {:.1}% of input tris ({}/{}, instances={})",
                    ratio * 100.0,
                    mesh.decoded_tris,
                    mesh.nanite_input_tris,
                    mesh.instance_count
                ),
                impact_weight: (1.0 - ratio) * f64::from(mesh.instance_count.max(1)),
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W001".to_string(),
        slug: "nanite-triangle-budget".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::NaniteGeometry,
        impact_score: 35.0,
        title: format!(
            "{} Nanite leaf-page mesh(es) decoded 10%-50% of input triangle detail",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Leaf pages are active, but cluster error threshold or streaming cap may still simplify foreground silhouettes.".to_string(),
        ],
        help: vec![
            "Inspect Nanite cluster LOD error metric (`max_pixels_per_edge`) for close-range hero meshes.".to_string(),
        ],
    })
}

fn check_w002_material_unmapped_params(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for mat in &audit.materials {
        let primary_ok = mat.fallback_reason.is_none()
            && !mat.albedo_status.is_degraded()
            && !mat.normal_status.is_degraded()
            && !mat.orm_status.is_degraded()
            && !mat.emissive_status.is_degraded()
            && !mat.subsurface_status.is_degraded()
            && !mat.opacity_status.is_degraded();
        if primary_ok && !mat.unmapped_params.is_empty() {
            offenders.push(OffenderItem {
                name: mat.material_name.clone(),
                detail: format!(
                    "unmapped_params=[{}] (instances={})",
                    mat.unmapped_params.join(", "),
                    mat.instance_count
                ),
                impact_weight: (mat.unmapped_params.len() as f64)
                    * f64::from(mat.instance_count.max(1)),
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W002".to_string(),
        slug: "material-unmapped-params".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::Materials,
        impact_score: 28.0,
        title: format!(
            "{} mapped material(s) still have unmapped secondary parameters",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Primary PBR channels are bound, but secondary UE5 parameters (detail normal scale, wetness, wind WPO) are ignored.".to_string(),
        ],
        help: vec![
            "Extend crates/ark-material-bridge parameter classifier to forward secondary scalar/vector overrides.".to_string(),
        ],
    })
}

fn check_w003_texture_mild_mip_cap(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tex in &audit.textures {
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        // Unconditional mild mip check (does not require producer-declared MipDegraded).
        let severe = (src_max >= 512 && dec_max < 256)
            || (src_max >= 2048 && dec_max < 512)
            || (src_max > 1 && dec_max <= 1);
        if !severe && dec_max >= 256 && dec_max < src_max {
            offenders.push(OffenderItem {
                name: tex.texture_name.clone(),
                detail: format!(
                    "decoded {}x{} < source {}x{} (fmt={}, vt={}, status={:?})",
                    tex.decoded_dim[0],
                    tex.decoded_dim[1],
                    tex.source_dim[0],
                    tex.source_dim[1],
                    tex.pixel_format,
                    tex.is_virtual_texture,
                    tex.status
                ),
                impact_weight: f64::from(tex.usage_count.max(1)),
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W003".to_string(),
        slug: "texture-mild-mip-cap".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::Textures,
        impact_score: 24.0,
        title: format!(
            "{} texture(s) decoded below native source resolution (>=256px cap)",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Textures are >=256px (not critical E003 blur), but streaming higher mips will sharpen close-up bark/rock surfaces.".to_string(),
        ],
        help: vec![
            "Raise VT/non-VT decode cap toward 1024-2048px when VRAM budget allows.".to_string(),
        ],
    })
}

fn check_w004_landscape_proj_cull(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tile in &audit.landscape {
        // Fail closed: NaN ratio (`NaN > 0.35` is false) or a ratio outside
        // the producer's [0,1] range is malformed evidence, not a PASS.
        let r = tile.culled_by_proj_ratio;
        if !r.is_finite() || r > 0.35 || r < 0.0 {
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "culled_by_proj_ratio={:.1}% (>35.0% threshold or invalid), drawn={}/{}",
                    r * 100.0,
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances
                ),
                impact_weight: if r.is_finite() {
                    f64::from(r.max(0.0)) * 100.0
                } else {
                    100.0
                },
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W004".to_string(),
        slug: "landscape-high-proj-cull".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::FoliageClutter,
        impact_score: 22.0,
        title: format!(
            "{} landscape tile(s) culled >35% of clutter via screen-projection ratio",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Aggressive screen-space projection culling pops grass and pebbles out too close to the camera.".to_string(),
        ],
        help: vec![
            "Match UE5 InstanceStartCullDistance (+0x08B4) / InstanceEndCullDistance (+0x08B8) instead of a steep projection floor.".to_string(),
        ],
    })
}

fn check_w005_lighting_minor_drift(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let sl = audit.scene_lighting.as_ref()?;
    let drifts = compute_lighting_drifts(&sl.ue_truth, &sl.vulkan_uniforms);
    let mut offenders = Vec::new();
    for d in drifts {
        if d.ratio_to_limit > 0.5 && d.ratio_to_limit <= 1.0 {
            offenders.push(OffenderItem {
                name: d.param.to_string(),
                detail: format!(
                    "ue5={} vs vulkan={}, delta={} ({:.0}% of E006 limit)",
                    d.ue_str,
                    d.vk_str,
                    d.delta_str,
                    d.ratio_to_limit * 100.0
                ),
                impact_weight: d.ratio_to_limit * 10.0,
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W005".to_string(),
        slug: "lighting-minor-drift".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::LightingAtmosphere,
        impact_score: 20.0,
        title: format!(
            "{} lighting/atmosphere parameter(s) approaching E006 drift threshold (>50% of limit)",
            offenders.len()
        ),
        offenders,
        notes: vec![
            "Parameters are within hard parity bounds but show measurable divergence from UE5 UWorld truth.".to_string(),
        ],
        help: vec![
            "Verify per-frame extraction cadence and unit conversions (cm vs km, EV100, Kelvin->linear RGB).".to_string(),
        ],
    })
}

fn check_w006_minor_scene_invariants(audit: &StrictParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    if audit.resolution[0] == 0 || audit.resolution[1] == 0 {
        offenders.push(OffenderItem {
            name: "resolution".to_string(),
            detail: format!(
                "resolution={}x{} is unset",
                audit.resolution[0], audit.resolution[1]
            ),
            impact_weight: 12.0,
        });
    }
    for mesh in &audit.meshes {
        if !mesh.uses_normal_map && !mesh.has_tangents && mesh.instance_count > 0 {
            offenders.push(OffenderItem {
                name: mesh.asset_name.clone(),
                detail: format!(
                    "non-normal-mapped mesh missing tangents (instances={})",
                    mesh.instance_count
                ),
                impact_weight: f64::from(mesh.instance_count) * 0.1,
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Some(Diagnostic {
        code: "W006".to_string(),
        slug: "minor-scene-invariants".to_string(),
        severity: Severity::Warning,
        pillar: Pillar::ShaderInvariants,
        impact_score: 14.0,
        title: format!("{} minor scene/geometry metadata warning(s)", offenders.len()),
        offenders,
        notes: vec![
            "Capture metadata or non-normal-mapped tangent streams are incomplete.".to_string(),
        ],
        help: vec![
            "Populate capture resolution and retain tangent buffers for shader flexibility.".to_string(),
        ],
    })
}

// =============================================================================
// Rule explanation catalog (`ark-render-lint explain <CODE>`)
// =============================================================================

pub const RULE_CATALOG: &[RuleExplanation] = &[
    RuleExplanation {
        code: "E001",
        slug: "nanite-fallback",
        severity: Severity::Error,
        pillar: Pillar::NaniteGeometry,
        summary: "Nanite asset fell back to RootData-only clusters, coarse LOD0 proxy, single-page leaf decode, static triangle cap, or omitted page provenance.",
        symptoms: "Blocky faceted PS2-era boulders, cliffs, palm trunks, and simplified silhouettes.",
        ue5_root_cause: "UE 5.8.3 Nanite meshes store full micro-triangle geometry in FNaniteResources::StreamablePages + PageStreamingStates; decoding 1 page or clamping to a ~15k static cap collapses 500k-tri boulders while claiming NaniteLeafPages.",
        fix_checklist: &[
            "Decode native per-view Nanite leaf cluster pages without static triangle caps.",
            "Record nanite_streamable_pages_decoded, nanite_total_streamable_pages, and static_triangle_cap_applied=false.",
            "Emit exact decoded_tris vs nanite_input_tris and fallback_reason in StrictParityAudit::meshes.",
        ],
    },
    RuleExplanation {
        code: "E002",
        slug: "material-fallback",
        severity: Severity::Error,
        pillar: Pillar::Materials,
        summary: "Material hit a silent fallback, dropped PBR channels, substituted a neutral 1x1 view, used a tint/obelisk exemption, or lacked VerifiedDrawBindings provenance.",
        symptoms: "Flat plastic surfaces, uniform matte cliffs, blown-out obelisk fake emissive, or solid-colored foliage cards.",
        ue5_root_cause: "ASA materials are deep UMaterialInstanceConstant hierarchies; reporting Mapped from scalar tints, name exemptions, or bind-group neutral view substitution creates false-PASS audits.",
        fix_checklist: &[
            "Resolve real shader permutations and SRV bindings at draw time.",
            "Never substitute neutral 1x1 views while reporting ChannelStatus::Mapped.",
            "Record binding_provenance=VerifiedDrawBindings with neutral_view_substituted=false and obelisk_or_name_exemption=false.",
        ],
    },
    RuleExplanation {
        code: "E003",
        slug: "texture-degradation",
        severity: Severity::Error,
        pillar: Pillar::Textures,
        summary: "Unconditional mip degradation (<256px for >=512px source or <512px for >=2048px source), GPU-only VT miss, neutral 1x1 fallback, BC5/normal sRGB bug, or unverified/inferred texture dims.",
        symptoms: "Blurry low-res sand/rock/bark textures (`MI_Shared_Rocks` false-PASS), flat grey surfaces, or severely skewed normal lighting.",
        ue5_root_cause: "Gating mip checks on producer-declared status or copying decoded dims into source_dim hides severe mip loss; BC5 normals bound as sRGB skew tangent XY vectors.",
        fix_checklist: &[
            "Read authored source dimensions directly from UE5 UTexture2D/VT headers.",
            "Verify GPU VkImageView dimensions/formats and emit dims_provenance=VerifiedSourceAndGpuView.",
            "Force linear UNORM (`is_srgb_gpu = false`) for all normal maps and BC5 formats.",
        ],
    },
    RuleExplanation {
        code: "E004",
        slug: "landscape-weightmap",
        severity: Severity::Error,
        pillar: Pillar::Landscape,
        summary: "ALandscape tile fell back to SyntheticSlopeFallback, set or omitted used_fallback_weights, truncated weightmap layers, or is missing layer textures.",
        symptoms: "Smooth featureless PS2 beach sand and unnatural elevation/slope banding across terrain.",
        ue5_root_cause: "Reporting RealUeWeightmap while used_fallback_weights=true or truncating >8 allocations into 4 semantic channels hides terrain material mismatches.",
        fix_checklist: &[
            "Consume native UE5 landscape weightmaps without fallback weights or 8-layer truncation.",
            "Emit used_fallback_weights=false and weightmap_truncated_layers=0 alongside bound layer textures.",
        ],
    },
    RuleExplanation {
        code: "E005",
        slug: "clutter-dropped",
        severity: Severity::Error,
        pillar: Pillar::FoliageClutter,
        summary: "More than 10% of UE5 foliage/clutter dropped, 0 clutter drawn with GrassType varieties, or ground truth came from host synthetic/capped scatter.",
        symptoms: "Barren beach sand and empty jungle floors, or synthetic clutter populations that diverge from native UE5.",
        ue5_root_cause: "Comparing drawn clutter against the host's own 16-rule / 1,536-instance synthetic scatter output creates a circular self-reference.",
        fix_checklist: &[
            "Ingest published UE5 Landscape Grass / HISM PerInstanceSMData buffers.",
            "Record clutter_reference_source=UePublishedInstanceBuffers and host_scatter_capped=false.",
        ],
    },
    RuleExplanation {
        code: "E006",
        slug: "lighting-atmosphere-drift",
        severity: Severity::Error,
        pillar: Pillar::LightingAtmosphere,
        summary: "Lighting/atmosphere/cloud/fog/exposure/water drifted, lacked UE5 presence flags, overwrote UE truth with fallback constants, or applied post-shader clamps.",
        symptoms: "Wrong sun angle/intensity, washed-out or over-compressed highlights, mismatched horizon fog, wrong cloud altitude, or floating/submerged water plane.",
        ue5_root_cause: "Comparing 10 scalars without presence flags, overwriting unset UE cloud bottom with Vulkan fallback, or compressing sun/fog inside WGSL after uniform upload hides lighting drift.",
        fix_checklist: &[
            "Export LiveSceneLightingPod::present_flags covering Sun, SkyLight, VolumetricCloud, HeightFog, PostProcess, and WaterLevel.",
            "Never overwrite ue_truth with Vulkan defaults.",
            "Remove post-uniform lighting compression/clamps in the post shader and emit post_shader_clamps_verified_none=true.",
        ],
    },
    RuleExplanation {
        code: "E007",
        slug: "slate-cutover-fallback",
        severity: Severity::Error,
        pillar: Pillar::SlateCutover,
        summary: "Slate UI cutover fell back to 2-bit alpha R10G10B10A2, lacked a same-frame FrameCompositionReceipt from client telemetry, or presented via fallback.",
        symptoms: "Opaque grey/black boxes around ARK hotbars/menus or unverified cutover frames passing on stale historical counters.",
        ue5_root_cause: "Cumulative historical redirect counters and host-invented DedicatedRgba8Redirect states can pass even when the captured frame fell back.",
        fix_checklist: &[
            "Emit a same-frame FrameCompositionReceipt with frame_index == audit.frame_index from live client telemetry.",
            "Verify typed_slate_format=R8G8B8A8Unorm, frame_slate_draws>0, and present_outcome=CompositedPresented.",
        ],
    },
    RuleExplanation {
        code: "E008",
        slug: "shader-geometry-invariants",
        severity: Severity::Error,
        pillar: Pillar::ShaderInvariants,
        summary: "Shading/geometry invariant broken or unverified (comment-based WGSL normal check, hardcoded sRGB booleans, struct-size tangent inference, unskinned skeletal draws, or NaN/Inf).",
        symptoms: "Inverted rock/bark bumps, washed-out albedo, broken roughness lobes, T-posing dinos, or NaN fireflies.",
        ue5_root_cause: "Substring normal checks pass on comments (`// DirectX -Y`), host hardcodes sRGB booleans `true`, and `size_of::<LiveVertex>() >= 48` does not verify uploaded vertex tangent data.",
        fix_checklist: &[
            "Strip WGSL comments before verifying executable DirectX -Y normal decoding.",
            "Inspect live GPU VkImageView formats for sRGB albedo / linear ORM provenance.",
            "Verify per-vertex tangent streams per mesh (`tangent_provenance=VerifiedPerVertexStream`).",
        ],
    },
    RuleExplanation {
        code: "E009",
        slug: "missing-evidence",
        severity: Severity::Error,
        pillar: Pillar::AuditEvidence,
        summary: "Required audit JSON file, section, or metadata was omitted or empty without an explicit typed EvidenceStatus::ProvenAbsent { reason }.",
        symptoms: "Partial or missing parity-audit.json deserializes empty vectors and prints a fake PASS.",
        ue5_root_cause: "`#[serde(default)]` on Vec fields in v1 silently turned omitted JSON sections into empty arrays that passed every loop-based rule.",
        fix_checklist: &[
            "Emit parity-audit.json with all 7 required sections populated.",
            "For genuinely absent subsystems (e.g. indoor test scene with no landscape), emit section_evidence.<section> = { status: \"proven_absent\", reason: \"...\" }.",
        ],
    },
    RuleExplanation {
        code: "E010",
        slug: "visual-pixel-diff",
        severity: Severity::Error,
        pillar: Pillar::VisualPixelDiff,
        summary: "Same-frame pixel and 8x8 tile differential between native UE5 (--native-png) and Vulkan (--vulkan-png) exceeded strict parity thresholds or regressed against --baseline-png.",
        symptoms: "Visible water, shadow, obelisk emissive blowout, rock, clutter, or exposure divergences between native UE5 and Vulkan cutover captures.",
        ue5_root_cause: "Telemetry-only checks can miss visual regressions in shading, water, shadows, emissive tone mapping, or geometry alignment; same-frame pixel diff catches them deterministically.",
        fix_checklist: &[
            "Inspect failing tile(col, row) [x0..x1, y0..y1] coordinates and metric reasons (deltaE, SSIM, luma/chroma JSD, HFx, highlight blowout, exposure).",
            "Re-run `ark-render-lint check --strict --native-png renderer-off.png --vulkan-png renderer-cutover-on.png --baseline-png <prev.png>` to verify non-regression.",
        ],
    },
    RuleExplanation {
        code: "W001",
        slug: "nanite-triangle-budget",
        severity: Severity::Warning,
        pillar: Pillar::NaniteGeometry,
        summary: "Nanite leaf pages decoded 10%-50% of input triangle count (below 10% is an E001 error).",
        symptoms: "Subtle silhouette softening on midground Nanite props.",
        ue5_root_cause: "Coarse cluster LOD error threshold or streaming budget cap.",
        fix_checklist: &["Tune Nanite screen-space error threshold for hero foreground assets."],
    },
    RuleExplanation {
        code: "W002",
        slug: "material-unmapped-params",
        severity: Severity::Warning,
        pillar: Pillar::Materials,
        summary: "Primary PBR channels are mapped, but secondary UE5 material parameters remain unmapped.",
        symptoms: "Minor detail-normal, wetness, or wind-sway differences vs UE5.",
        ue5_root_cause: "Material bridge ignores non-core scalar/vector overrides.",
        fix_checklist: &["Forward secondary scalar/vector parameters into UniversalMaterialGpu."],
    },
    RuleExplanation {
        code: "W003",
        slug: "texture-mild-mip-cap",
        severity: Severity::Warning,
        pillar: Pillar::Textures,
        summary: "Texture decoded >=256px (and >=512px for >=2048px sources) but still below native UE5 source resolution.",
        symptoms: "Slightly softer macro detail when standing inches from a surface.",
        ue5_root_cause: "Mip streaming cap below 1024-2048px.",
        fix_checklist: &["Increase VT/texture decode mip target within VRAM headroom."],
    },
    RuleExplanation {
        code: "W004",
        slug: "landscape-high-proj-cull",
        severity: Severity::Warning,
        pillar: Pillar::FoliageClutter,
        summary: "Over 35% of landscape clutter instances were culled by projection ratio.",
        symptoms: "Visible grass/pebble pop-in at medium view distance.",
        ue5_root_cause: "Projection-ratio cutoff tighter than UE5 HISM cull distances.",
        fix_checklist: &["Relax clutter projection-size culling threshold."],
    },
    RuleExplanation {
        code: "W005",
        slug: "lighting-minor-drift",
        severity: Severity::Warning,
        pillar: Pillar::LightingAtmosphere,
        summary: "Lighting/atmosphere/fog/cloud/exposure parameter is within 50%-100% of E006 tolerance.",
        symptoms: "Slight tonal or haze shift relative to UE5 reference capture.",
        ue5_root_cause: "Approximation or update lag between UE5 tick and FrameUniform upload.",
        fix_checklist: &["Check unit conversions and per-frame synchronization."],
    },
    RuleExplanation {
        code: "W006",
        slug: "minor-scene-invariants",
        severity: Severity::Warning,
        pillar: Pillar::ShaderInvariants,
        summary: "Capture resolution unset or non-normal-mapped meshes missing tangents.",
        symptoms: "Incomplete audit telemetry or inability to hot-swap normal-mapped materials.",
        ue5_root_cause: "Missing capture header metadata or stripped tangent streams.",
        fix_checklist: &["Record viewport resolution and keep tangent buffers intact."],
    },
];

/// Looks up a rule explanation by code (case-insensitive, e.g. `"E001"` or `"e010"`).
#[must_use]
pub fn explain_code(code: &str) -> Option<&'static RuleExplanation> {
    let upper = code.trim().to_ascii_uppercase();
    RULE_CATALOG.iter().find(|r| r.code == upper)
}

// =============================================================================
// Math helpers
// =============================================================================

fn angle_between_deg(a: [f32; 3], b: [f32; 3]) -> f64 {
    let la = (f64::from(a[0]).powi(2) + f64::from(a[1]).powi(2) + f64::from(a[2]).powi(2)).sqrt();
    let lb = (f64::from(b[0]).powi(2) + f64::from(b[1]).powi(2) + f64::from(b[2]).powi(2)).sqrt();
    // Non-finite length (NaN/Inf component): `la <= 1e-6` is false for NaN and
    // acos(NaN) is NaN, which callers must treat as maximal drift, not skip.
    if !la.is_finite() || !lb.is_finite() {
        return f64::INFINITY;
    }
    if la <= 1e-6 || lb <= 1e-6 {
        return 180.0;
    }
    let dot = (f64::from(a[0]) * f64::from(b[0])
        + f64::from(a[1]) * f64::from(b[1])
        + f64::from(a[2]) * f64::from(b[2]))
        / (la * lb);
    let deg = dot.clamp(-1.0, 1.0).acos().to_degrees();
    if deg.is_finite() { deg } else { f64::INFINITY }
}

/// Absolute difference that fails closed: `+Inf` if either side is non-finite
/// (a raw `(NaN - x).abs()` yields NaN, whose `ratio > 1.0` check is false).
fn abs_diff_f64(a: f32, b: f32) -> f64 {
    let (x, y) = (f64::from(a), f64::from(b));
    if !x.is_finite() || !y.is_finite() {
        f64::INFINITY
    } else {
        (x - y).abs()
    }
}

fn rel_diff(ue: f32, vk: f32) -> f64 {
    let a = f64::from(ue);
    let b = f64::from(vk);
    if !a.is_finite() || !b.is_finite() {
        return f64::INFINITY;
    }
    let denom = a.abs().max(1e-6);
    if a.abs() <= 1e-6 && b.abs() <= 1e-6 {
        return 0.0;
    }
    (a - b).abs() / denom
}

fn max_vec3_diff(a: [f32; 3], b: [f32; 3]) -> f64 {
    // `f64::max(NaN, x) == x`, so a NaN channel was silently masked by the
    // other channels. Any non-finite component is maximal drift.
    if a.iter().chain(b.iter()).any(|v| !v.is_finite()) {
        return f64::INFINITY;
    }
    let d0 = f64::from((a[0] - b[0]).abs());
    let d1 = f64::from((a[1] - b[1]).abs());
    let d2 = f64::from((a[2] - b[2]).abs());
    d0.max(d1).max(d2)
}

fn fmt_vec3(v: [f32; 3]) -> String {
    format!("({:.3}, {:.3}, {:.3})", v[0], v[1], v[2])
}

fn count_non_finite_lighting(s: &LightingState) -> u32 {
    let vals = [
        s.sun_dir[0],
        s.sun_dir[1],
        s.sun_dir[2],
        s.sun_intensity,
        s.sun_color[0],
        s.sun_color[1],
        s.sun_color[2],
        s.sky_intensity,
        s.fog_density,
        s.fog_height_falloff,
        s.cloud_bottom_km,
        s.cloud_height_km,
        s.exposure_ev100,
        s.water_level_z,
    ];
    vals.iter().filter(|v| !v.is_finite()).count() as u32
}
