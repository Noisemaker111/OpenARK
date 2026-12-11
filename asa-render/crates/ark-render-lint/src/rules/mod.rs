//! Deterministic compiler-style parity rules (`E001`-`E010`, `W001`-`W006`) and
//! reverse-engineered UE 5.8.3 rule explanations (`explain`).

mod audit_evidence;
mod geometry;
mod landscape;
mod lighting_slate;
mod materials;
mod pixel_diff;

use self::audit_evidence::{check_e009_missing_evidence, check_e009_real_shader_receipts};
use self::geometry::{check_e001_nanite, check_w001_nanite_budget};
use self::landscape::{
    check_e004_landscape_weightmaps, check_e005_clutter_dropped, check_w004_landscape_proj_cull,
    check_w006_minor_scene_invariants,
};
use self::lighting_slate::{
    check_e006_lighting_drift, check_e007_slate_cutover, check_e008_shader_invariants, check_w005_lighting_minor_drift,
};
use self::materials::{
    check_e002_materials, check_e003_textures, check_w002_material_unmapped_params, check_w003_texture_mild_mip_cap,
};
use self::pixel_diff::evaluate_pixel_diff_diagnostic;
use crate::audit::{EvidenceStatus, RealShaderReceiptsFile, RenderParityAudit, StrictParityAudit};
use crate::pixel_diff::{PixelDiffInput, PixelDiffReport};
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
pub fn lint_strict_audit(audit: &StrictParityAudit, pixel_input: Option<&PixelDiffInput>) -> LintResult {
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

    let frame_index = receipts.receipts.iter().map(|r| r.frame_index).max().unwrap_or(0);
    finalize_real_shader_lint_result(
        capture_id,
        frame_index,
        pixel_input.is_some(),
        diagnostics,
        pixel_diff_report,
    )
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
    let error_count = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    let warning_count = diagnostics.iter().filter(|d| d.severity == Severity::Warning).count();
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

    let error_count = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    let warning_count = diagnostics.iter().filter(|d| d.severity == Severity::Warning).count();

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
                    Pillar::NaniteGeometry => Some((&audit.section_evidence.meshes, audit.meshes.is_empty())),
                    Pillar::Materials => Some((&audit.section_evidence.materials, audit.materials.is_empty())),
                    Pillar::Textures => Some((&audit.section_evidence.textures, audit.textures.is_empty())),
                    Pillar::Landscape | Pillar::FoliageClutter => {
                        Some((&audit.section_evidence.landscape, audit.landscape.is_empty()))
                    }
                    Pillar::LightingAtmosphere => {
                        Some((&audit.section_evidence.scene_lighting, audit.scene_lighting.is_none()))
                    }
                    Pillar::SlateCutover => Some((&audit.section_evidence.cutover, audit.cutover.is_none())),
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
                    EvidenceStatus::ProvenAbsent { reason } if !reason.trim().is_empty() => "ABSENT".to_string(),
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
