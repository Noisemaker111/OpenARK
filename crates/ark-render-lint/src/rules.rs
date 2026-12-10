//! Deterministic compiler-style parity rules (`E001`–`E008`, `W001`–`W006`) and
//! reverse-engineered UE 5.8.3 rule explanations (`explain`).

use crate::audit::{
    LightingState, MeshGeometrySource, NormalYConvention, RenderParityAudit, SlateRtMode,
    TextureAuditStatus, WeightmapSource,
};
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

/// Compiler-style diagnostic emitted by `lint_audit`.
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

/// Complete deterministic lint output for a `RenderParityAudit`.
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

/// Runs all deterministic rules (`E001`–`E008`, `W001`–`W006`) against a `RenderParityAudit`,
/// returning diagnostics ranked by severity first, then descending visual impact score.
#[must_use]
pub fn lint_audit(audit: &RenderParityAudit) -> LintResult {
    let mut diagnostics = Vec::new();

    if let Some(d) = check_e001_nanite(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e002_materials(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e003_textures(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e004_landscape_weightmaps(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e005_clutter_dropped(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e006_lighting_drift(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e007_slate_cutover(audit) {
        diagnostics.push(d);
    }
    if let Some(d) = check_e008_shader_invariants(audit) {
        diagnostics.push(d);
    }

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

    let pillar_summary = Pillar::ALL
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
            let status = if errors > 0 {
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
        capture_id: audit.capture_id.clone(),
        map_name: audit.map_name.clone(),
        engine_version: audit.engine_version.clone(),
        frame_index: audit.frame_index,
        error_count,
        warning_count,
        diagnostics,
        pillar_summary,
    }
}

// =============================================================================
// E001 — Nanite fallback or RootData-only degradation
// =============================================================================

fn check_e001_nanite(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_missing_tris: u64 = 0;
    let mut total_instances: u64 = 0;
    let mut root_only_count = 0usize;
    let mut lod0_fallback_count = 0usize;
    let mut missing_count = 0usize;
    let mut total_impact = 0.0_f64;

    for mesh in &audit.meshes {
        let degraded = match mesh.source {
            MeshGeometrySource::NaniteLeafPages => false,
            MeshGeometrySource::Missing => {
                missing_count += 1;
                true
            }
            MeshGeometrySource::NaniteRootOnly if mesh.has_nanite_resources => {
                root_only_count += 1;
                true
            }
            MeshGeometrySource::Lod0Fallback if mesh.has_nanite_resources => {
                lod0_fallback_count += 1;
                true
            }
            _ => false,
        };
        if !degraded {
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
        let cov_boost = f64::from(mesh.screen_coverage_pct.unwrap_or(1.0).max(0.5));
        let weight = (inst as f64) * loss_ratio.max(0.25) * cov_boost;
        total_impact += weight;

        let reason = mesh
            .fallback_reason
            .as_deref()
            .unwrap_or("unspecified fallback");
        offenders.push(OffenderItem {
            name: mesh.asset_name.clone(),
            detail: format!(
                "source={:?}, tris={}/{} (-{}%), instances={}, reason=\"{}\"",
                mesh.source,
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
            "{count} Nanite mesh asset(s) degraded ({root_only_count} RootData-only, {lod0_fallback_count} LOD0 fallback, {missing_count} missing; {total_instances} instances, {total_missing_tris} missing instance-tris)"
        ),
        offenders,
        notes: vec![
            "UE5 Nanite assets rely on streamed leaf cluster pages inside FNaniteResources; decoding only RootData or coarse LOD0 produces low-poly PS2 rock/cliff silhouettes.".to_string(),
            format!("Total instanced triangles lost across frame: {total_missing_tris}."),
        ],
        help: vec![
            "Decode full Nanite leaf cluster pages via FNaniteResources::StreamablePages + PageStreamingStates in crates/ark-ue-bridge/src/live_mesh/nanite.rs.".to_string(),
            "Verify pakchunk/IoStore bulk pages are resident before falling back to coarse LOD0.".to_string(),
        ],
    })
}

// =============================================================================
// E002 — Material silent fallback / unmapped shader channels
// =============================================================================

fn check_e002_materials(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut total_instances: u64 = 0;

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

        let has_fallback = mat.fallback_reason.is_some();
        if !has_fallback && broken_channels.is_empty() {
            continue;
        }

        let inst = u64::from(mat.instance_count.max(1));
        total_instances = total_instances.saturating_add(u64::from(mat.instance_count));
        let severity_mult =
            (broken_channels.len().max(1) as f64) + if has_fallback { 1.5 } else { 0.0 };
        let weight = (inst as f64) * severity_mult;
        total_impact += weight;

        let parent = mat.parent_name.as_deref().unwrap_or("<none>");
        let unmapped = if mat.unmapped_params.is_empty() {
            String::new()
        } else {
            format!(", unmapped_params=[{}]", mat.unmapped_params.join(", "))
        };
        let reason = mat
            .fallback_reason
            .as_deref()
            .map(|r| format!(", fallback_reason=\"{r}\""))
            .unwrap_or_default();

        offenders.push(OffenderItem {
            name: mat.material_name.clone(),
            detail: format!(
                "parent={parent}, model={}/{}, degraded=[{}], instances={}{}{}",
                mat.shading_model,
                mat.blend_mode,
                broken_channels.join(", "),
                mat.instance_count,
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
            "{count} material(s) fell back or dropped PBR channels across {total_instances} instances"
        ),
        offenders,
        notes: vec![
            "Silent material fallbacks flatten roughness/metallic/normal/subsurface response into uniform plastic shading.".to_string(),
        ],
        help: vec![
            "Bind full UMaterialInstance parent chain (TextureParameterValues, ScalarParameterValues, VectorParameterValues, StaticSwitchParameters) in crates/ark-material-bridge/.".to_string(),
            "Map missing normal/ORM/SSS/opacity slots instead of substituting FallbackConstant defaults.".to_string(),
        ],
    })
}

// =============================================================================
// E003 — Texture mip degradation / GPU-only VT miss / BC5/normal sRGB bug
// =============================================================================

fn check_e003_textures(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut total_impact = 0.0_f64;
    let mut mip_degraded_count = 0usize;
    let mut vt_unreadable_count = 0usize;
    let mut neutral_fallback_count = 0usize;
    let mut normal_srgb_bug_count = 0usize;

    for tex in &audit.textures {
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);
        let severe_mip = tex.status == TextureAuditStatus::MipDegraded
            && src_max >= 512
            && dec_max < 256;
        let is_neutral = tex.status == TextureAuditStatus::Neutral1x1Fallback;
        let is_gpu_only = tex.status == TextureAuditStatus::GpuOnlyUnreadable;
        let is_bc5 = tex.pixel_format.eq_ignore_ascii_case("BC5")
            || tex.pixel_format.to_ascii_uppercase().contains("BC5");
        let srgb_normal_bug = (tex.is_normal_map || is_bc5) && tex.is_srgb_gpu;

        if !severe_mip && !is_neutral && !is_gpu_only && !srgb_normal_bug {
            continue;
        }

        let mut tags = Vec::new();
        let mut severity_mult = 0.0_f64;
        if severe_mip {
            mip_degraded_count += 1;
            tags.push(format!(
                "mip_degraded({}x{} -> {}x{})",
                tex.source_dim[0], tex.source_dim[1], tex.decoded_dim[0], tex.decoded_dim[1]
            ));
            severity_mult += 2.0;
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
            tags.push(format!("srgb_normal_bug(fmt={}, is_srgb_gpu=true)", tex.pixel_format));
            severity_mult += 3.5;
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
            "{count} texture(s) degraded ({mip_degraded_count} <256px mip, {vt_unreadable_count} GPU-only/VT miss, {neutral_fallback_count} 1x1 fallback, {normal_srgb_bug_count} normal/BC5 sRGB bug)"
        ),
        offenders,
        notes: vec![
            "Sampling <256px mips for >=512px source assets blurs bark, rock, and sand grain into muddy PS2 patches.".to_string(),
            "Creating normal/BC5 GPU views as sRGB applies gamma 2.2 to tangent XY vectors, skewing every normal away from (0,0,1).".to_string(),
        ],
        help: vec![
            "Decode Virtual Texture chunks at >=512-1024px with gutter stripping and full BC1/BC3/BC4/BC5/BC7 decoding.".to_string(),
            "Force linear UNORM Vulkan image views (`is_srgb_gpu = false`) whenever `is_normal_map || format == BC5`.".to_string(),
        ],
    })
}

// =============================================================================
// E004 — Landscape synthetic weightmap fallback or missing layer textures
// =============================================================================

fn check_e004_landscape_weightmaps(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    let mut synthetic_count = 0usize;
    let mut missing_weightmap_count = 0usize;
    let mut missing_layer_tex_tiles = 0usize;
    let total_tiles = audit.landscape.len();

    for tile in &audit.landscape {
        let mut issues = Vec::new();
        let mut weight = 0.0_f64;

        match tile.weightmap_source {
            WeightmapSource::RealUeWeightmap => {}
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
            "{affected}/{total_tiles} landscape tile(s) failed weightmap/layer parity ({synthetic_count} synthetic slope fallback, {missing_weightmap_count} missing weightmap, {missing_layer_tex_tiles} missing layer textures)"
        ),
        offenders,
        notes: vec![
            "SyntheticSlopeFallback replaces artist-painted UE5 beach/mud/grass/cliff splat channels with smooth slope gradients, causing uniform PS2 sand.".to_string(),
        ],
        help: vec![
            "Read ULandscapeComponent::WeightmapTextures (+0x07D0) and WeightmapScaleBias (+0x0710) with per-layer albedo/normal/ORM arrays in crates/ark-ue-bridge/src/live_mesh/landscape.rs.".to_string(),
        ],
    })
}

// =============================================================================
// E005 — Foliage / beach clutter dropped (>10% loss or 0 clutter drawn)
// =============================================================================

fn check_e005_clutter_dropped(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut total_ue: u64 = 0;
    let mut total_drawn: u64 = 0;
    let mut offenders = Vec::new();
    let mut zero_clutter_with_grass = 0usize;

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

        if tile_drop_ratio > 0.10 || zero_grass_tile {
            let weight = f64::from(dropped.max(tile.ue_grass_varieties * 50))
                * tile_drop_ratio.max(0.5);
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "drawn={}/{} (-{:.1}%), ue_grass_varieties={}, culled_by_proj={:.1}%",
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances,
                    tile_drop_ratio * 100.0,
                    tile.ue_grass_varieties,
                    tile.culled_by_proj_ratio * 100.0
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
        || zero_clutter_with_grass > 0;
    if !triggered {
        return None;
    }

    offenders.sort_by(|a, b| {
        b.impact_weight
            .partial_cmp(&a.impact_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    let impact_score = (52.0 + overall_drop_ratio * 40.0).min(93.0);

    Some(Diagnostic {
        code: "E005".to_string(),
        slug: "clutter-dropped".to_string(),
        severity: Severity::Error,
        pillar: Pillar::FoliageClutter,
        impact_score,
        title: format!(
            "Foliage & beach clutter dropped: drew {total_drawn}/{total_ue} instances (-{:.1}%; {zero_clutter_with_grass} tile(s) drew 0 clutter despite UE5 GrassType varieties)",
            overall_drop_ratio * 100.0
        ),
        offenders,
        notes: vec![
            "Dropping HISM / ULandscapeGrassType pebbles, shells, driftwood, and turf blades leaves terrain looking sterile and flat.".to_string(),
        ],
        help: vec![
            "Extract ULandscapeGrassType + HISM PerInstanceSMData batches and relax aggressive projection-size culling for foreground clutter.".to_string(),
        ],
    })
}

// =============================================================================
// E006 — Live UE5 lighting / atmosphere / cloud / fog / exposure / water drift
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

    // 1. Sun direction angular error (> 2.0 degrees)
    let angle_deg = angle_between_deg(ue.sun_dir, vk.sun_dir);
    if angle_deg.is_finite() {
        drifts.push(LightingDriftEntry {
            param: "sun_dir",
            ue_str: fmt_vec3(ue.sun_dir),
            vk_str: fmt_vec3(vk.sun_dir),
            delta_str: format!("{angle_deg:.2} deg (limit 2.00 deg)"),
            ratio_to_limit: angle_deg / 2.0,
            offset_hint: "UDirectionalLightComponent (SceneComponent::ComponentToWorld +0x0230, AtmosphereSunLightIndex +0x04AC)",
        });
    }

    // 2. Sun intensity (> 10% relative)
    let sun_int_rel = rel_diff(ue.sun_intensity, vk.sun_intensity);
    drifts.push(LightingDriftEntry {
        param: "sun_intensity",
        ue_str: format!("{:.3}", ue.sun_intensity),
        vk_str: format!("{:.3}", vk.sun_intensity),
        delta_str: format!("{:.1}% (limit 10.0%)", sun_int_rel * 100.0),
        ratio_to_limit: sun_int_rel / 0.10,
        offset_hint: "ULightComponentBase::Intensity (+0x02BC) * FinalIntensityScale (+0x02C4)",
    });

    // 3. Sun color (max RGB channel delta > 0.05)
    let sun_col_delta = max_vec3_diff(ue.sun_color, vk.sun_color);
    drifts.push(LightingDriftEntry {
        param: "sun_color",
        ue_str: fmt_vec3(ue.sun_color),
        vk_str: fmt_vec3(vk.sun_color),
        delta_str: format!("max_ch={sun_col_delta:.3} (limit 0.050)"),
        ratio_to_limit: sun_col_delta / 0.05,
        offset_hint: "ULightComponentBase::LightColor (+0x02D8) & ULightComponent::Temperature (+0x0310, bUseTemperature +0x031C)",
    });

    // 4. Sky light intensity (> 15% relative)
    let sky_rel = rel_diff(ue.sky_intensity, vk.sky_intensity);
    drifts.push(LightingDriftEntry {
        param: "sky_intensity",
        ue_str: format!("{:.3}", ue.sky_intensity),
        vk_str: format!("{:.3}", vk.sky_intensity),
        delta_str: format!("{:.1}% (limit 15.0%)", sky_rel * 100.0),
        ratio_to_limit: sky_rel / 0.15,
        offset_hint: "USkyLightComponent::Intensity (+0x02BC inherited) & LowerHemisphereColor (+0x0330)",
    });

    // 5. Fog density (> 15% relative)
    let fog_d_rel = rel_diff(ue.fog_density, vk.fog_density);
    drifts.push(LightingDriftEntry {
        param: "fog_density",
        ue_str: format!("{:.5}", ue.fog_density),
        vk_str: format!("{:.5}", vk.fog_density),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_d_rel * 100.0),
        ratio_to_limit: fog_d_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogDensity (+0x029C)",
    });

    // 6. Fog height falloff (> 15% relative)
    let fog_h_rel = rel_diff(ue.fog_height_falloff, vk.fog_height_falloff);
    drifts.push(LightingDriftEntry {
        param: "fog_height_falloff",
        ue_str: format!("{:.4}", ue.fog_height_falloff),
        vk_str: format!("{:.4}", vk.fog_height_falloff),
        delta_str: format!("{:.1}% (limit 15.0%)", fog_h_rel * 100.0),
        ratio_to_limit: fog_h_rel / 0.15,
        offset_hint: "UExponentialHeightFogComponent::FogHeightFalloff (+0x02A0)",
    });

    // 7. Cloud bottom altitude (> 0.25 km abs)
    let cloud_b_abs = f64::from((ue.cloud_bottom_km - vk.cloud_bottom_km).abs());
    drifts.push(LightingDriftEntry {
        param: "cloud_bottom_km",
        ue_str: format!("{:.2} km", ue.cloud_bottom_km),
        vk_str: format!("{:.2} km", vk.cloud_bottom_km),
        delta_str: format!("{cloud_b_abs:.2} km (limit 0.25 km)"),
        ratio_to_limit: cloud_b_abs / 0.25,
        offset_hint: "UVolumetricCloudComponent::LayerBottomAltitude (+0x0298)",
    });

    // 8. Cloud height thickness (> 0.50 km abs)
    let cloud_h_abs = f64::from((ue.cloud_height_km - vk.cloud_height_km).abs());
    drifts.push(LightingDriftEntry {
        param: "cloud_height_km",
        ue_str: format!("{:.2} km", ue.cloud_height_km),
        vk_str: format!("{:.2} km", vk.cloud_height_km),
        delta_str: format!("{cloud_h_abs:.2} km (limit 0.50 km)"),
        ratio_to_limit: cloud_h_abs / 0.50,
        offset_hint: "UVolumetricCloudComponent::LayerHeight (+0x029C)",
    });

    // 9. Exposure EV100 (> 0.25 EV abs)
    let ev_abs = f64::from((ue.exposure_ev100 - vk.exposure_ev100).abs());
    drifts.push(LightingDriftEntry {
        param: "exposure_ev100",
        ue_str: format!("{:+.2} EV", ue.exposure_ev100),
        vk_str: format!("{:+.2} EV", vk.exposure_ev100),
        delta_str: format!("{ev_abs:.2} EV (limit 0.25 EV)"),
        ratio_to_limit: ev_abs / 0.25,
        offset_hint: "APostProcessVolume::Settings (+0x04F0) -> AutoExposureBias (+0x04BC) + GlobalExposureCompensationOffset (+0x1720)",
    });

    // 10. Water plane elevation (> 5.0 cm abs)
    let water_abs = f64::from((ue.water_level_z - vk.water_level_z).abs());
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

fn check_e006_lighting_drift(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let drifts = compute_lighting_drifts(
        &audit.scene_lighting.ue_truth,
        &audit.scene_lighting.vulkan_uniforms,
    );

    let mut offenders = Vec::new();
    let mut help_lines = Vec::new();
    let mut max_ratio = 0.0_f64;

    for d in drifts {
        if d.ratio_to_limit > 1.0 {
            if d.ratio_to_limit > max_ratio {
                max_ratio = d.ratio_to_limit;
            }
            offenders.push(OffenderItem {
                name: d.param.to_string(),
                detail: format!(
                    "ue5={} vs vulkan={}, delta={}",
                    d.ue_str, d.vk_str, d.delta_str
                ),
                impact_weight: d.ratio_to_limit * 10.0,
            });
            help_lines.push(format!("Wire `{}` from {}.", d.param, d.offset_hint));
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
    let impact_score = (50.0 + (count as f64) * 5.0 + max_ratio.min(10.0) * 2.0).min(92.0);

    Some(Diagnostic {
        code: "E006".to_string(),
        slug: "lighting-atmosphere-drift".to_string(),
        severity: Severity::Error,
        pillar: Pillar::LightingAtmosphere,
        impact_score,
        title: format!(
            "{count} live UE5 lighting/atmosphere/cloud/fog/exposure parameter(s) drifted from Vulkan FrameUniforms"
        ),
        offenders,
        notes: vec![
            "Hardcoded WGSL sun/sky/fog/cloud/exposure constants diverge from UE5 time-of-day, biome PostProcessVolumes, and map water planes.".to_string(),
        ],
        help: help_lines,
    })
}

// =============================================================================
// E007 — Slate R8G8B8A8_UNORM RT redirect fallback or 0 redirected draws
// =============================================================================

fn check_e007_slate_cutover(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let c = &audit.cutover;
    let fmt_upper = c.slate_format.to_ascii_uppercase();
    let bad_format = fmt_upper.contains("R10G10B10A2") || !fmt_upper.contains("R8G8B8A8");
    let bad_mode = c.slate_rt_mode != SlateRtMode::DedicatedRgba8Redirect;
    let zero_draws = c.slate_draws_redirected == 0;
    let has_interop_errs = c.interop_errors > 0;

    if !bad_format && !bad_mode && !zero_draws && !has_interop_errs {
        return None;
    }

    let mut offenders = Vec::new();
    let mut score = 60.0_f64;

    if bad_mode {
        score += 18.0;
        let reason = c
            .fallback_reason
            .as_deref()
            .unwrap_or("no fallback reason recorded");
        offenders.push(OffenderItem {
            name: "slate_rt_mode".to_string(),
            detail: format!("mode={:?} (expected DedicatedRgba8Redirect), reason=\"{reason}\"", c.slate_rt_mode),
            impact_weight: 30.0,
        });
    }
    if bad_format {
        score += 15.0;
        offenders.push(OffenderItem {
            name: "slate_format".to_string(),
            detail: format!("format={} (expected R8G8B8A8_UNORM; 2-bit alpha destroys translucent UI)", c.slate_format),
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
            detail: format!("{} D3D12/D3D11 <-> Vulkan swapchain interop error(s)", c.interop_errors),
            impact_weight: 22.0,
        });
    }

    Some(Diagnostic {
        code: "E007".to_string(),
        slug: "slate-cutover-fallback".to_string(),
        severity: Severity::Error,
        pillar: Pillar::SlateCutover,
        impact_score: score.min(97.0),
        title: format!(
            "Slate HUD cutover degraded: mode={:?}, format={}, draws_redirected={}, interop_errors={}",
            c.slate_rt_mode, c.slate_format, c.slate_draws_redirected, c.interop_errors
        ),
        offenders,
        notes: vec![
            "Reading Slate back from an R10G10B10A2_UNORM swapchain quantizes alpha to 4 discrete steps (0, 0.33, 0.67, 1.0), turning translucent ARK hotbars and inventory panels into opaque grey/black boxes.".to_string(),
        ],
        help: vec![
            "Redirect Slate D3D12 OMSetRenderTargets draws to a dedicated DXGI_FORMAT_R8G8B8A8_UNORM shared texture imported into Vulkan before Present compositing.".to_string(),
        ],
    })
}

// =============================================================================
// E008 — Shader & geometry invariants
// =============================================================================

fn check_e008_shader_invariants(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let inv = &audit.shader_invariants;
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
    if !inv.srgb_albedo_decoded_linear {
        score += 30.0;
        offenders.push(OffenderItem {
            name: "srgb_albedo_decoded_linear".to_string(),
            detail: "false (albedo textures sampled without sRGB -> linear decode wash out shadows/saturation)".to_string(),
            impact_weight: 35.0,
        });
    }
    if !inv.linear_orm_no_srgb {
        score += 26.0;
        offenders.push(OffenderItem {
            name: "linear_orm_no_srgb".to_string(),
            detail: "false (ORM roughness/metallic/AO maps decoded as sRGB distort PBR specular lobes)".to_string(),
            impact_weight: 30.0,
        });
    }

    let non_finite_lighting = count_non_finite_lighting(&audit.scene_lighting.ue_truth)
        + count_non_finite_lighting(&audit.scene_lighting.vulkan_uniforms);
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
        let total_inst: u64 = missing_tangent_meshes.iter().map(|(_, c)| u64::from(*c)).sum();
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
        title: format!("{count} shader/geometry shading invariant violation(s) detected"),
        offenders,
        notes: vec![
            "Normal-map Y inversion, missing vertex tangents, sRGB/linear swaps, unskinned skeletal poses, or NaN/Inf uniforms corrupt PBR shading globally.".to_string(),
        ],
        help: vec![
            "Flip green channel (`n.y = -n.y`) in WGSL tangent-space normal decoding for UE5 DirectX -Y assets.".to_string(),
            "Upload per-vertex TangentX + bitangent sign (or MikkTSpace tangents) for all normal-mapped meshes, and sanitize every FrameUniform float before GPU upload.".to_string(),
        ],
    })
}

// =============================================================================
// W001–W006 Warnings
// =============================================================================

fn check_w001_nanite_budget(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for mesh in &audit.meshes {
        if mesh.has_nanite_resources
            && mesh.source == MeshGeometrySource::NaniteLeafPages
            && mesh.nanite_input_tris >= 1_000
            && mesh.decoded_tris * 2 < mesh.nanite_input_tris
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
            "{} Nanite leaf-page mesh(es) decoded <50% of input triangle detail",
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

fn check_w002_material_unmapped_params(audit: &RenderParityAudit) -> Option<Diagnostic> {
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

fn check_w003_texture_mild_mip_cap(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tex in &audit.textures {
        let dec_max = tex.decoded_dim[0].max(tex.decoded_dim[1]);
        let src_max = tex.source_dim[0].max(tex.source_dim[1]);
        if tex.status == TextureAuditStatus::MipDegraded && dec_max >= 256 && dec_max < src_max {
            offenders.push(OffenderItem {
                name: tex.texture_name.clone(),
                detail: format!(
                    "decoded {}x{} < source {}x{} (fmt={}, vt={})",
                    tex.decoded_dim[0],
                    tex.decoded_dim[1],
                    tex.source_dim[0],
                    tex.source_dim[1],
                    tex.pixel_format,
                    tex.is_virtual_texture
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

fn check_w004_landscape_proj_cull(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    for tile in &audit.landscape {
        if tile.culled_by_proj_ratio > 0.35 {
            offenders.push(OffenderItem {
                name: tile.tile_key.clone(),
                detail: format!(
                    "culled_by_proj_ratio={:.1}% (>35.0% threshold), drawn={}/{}",
                    tile.culled_by_proj_ratio * 100.0,
                    tile.drawn_clutter_instances,
                    tile.ue_foliage_instances
                ),
                impact_weight: f64::from(tile.culled_by_proj_ratio) * 100.0,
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

fn check_w005_lighting_minor_drift(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let drifts = compute_lighting_drifts(
        &audit.scene_lighting.ue_truth,
        &audit.scene_lighting.vulkan_uniforms,
    );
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

fn check_w006_minor_scene_invariants(audit: &RenderParityAudit) -> Option<Diagnostic> {
    let mut offenders = Vec::new();
    if audit.resolution[0] == 0 || audit.resolution[1] == 0 {
        offenders.push(OffenderItem {
            name: "resolution".to_string(),
            detail: format!("resolution={}x{} is unset", audit.resolution[0], audit.resolution[1]),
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
        summary: "Nanite asset fell back to RootData-only clusters, coarse LOD0 proxy, or missing geometry.",
        symptoms: "Blocky faceted PS2-era boulders, cliffs, palm trunks, and simplified silhouettes.",
        ue5_root_cause: "UE 5.8.3 Nanite meshes store only a coarse fallback mesh in StaticMeshRenderData::LODResources[0] and minimal RootData clusters; full micro-triangle geometry lives in FNaniteResources::StreamablePages + PageStreamingStates.",
        fix_checklist: &[
            "Decode Nanite leaf cluster pages (position/normal/UV quantization & cluster strip indices) in crates/ark-ue-bridge/src/live_mesh/nanite.rs.",
            "Ensure IoStore / Virtual UCAS streaming delivers resident Nanite bulk pages before upload.",
            "Emit exact decoded_tris vs nanite_input_tris and fallback_reason in RenderParityAudit::meshes.",
        ],
    },
    RuleExplanation {
        code: "E002",
        slug: "material-fallback",
        severity: Severity::Error,
        pillar: Pillar::Materials,
        summary: "Material hit a silent fallback or dropped required Albedo/Normal/ORM/SSS/Opacity channels.",
        symptoms: "Flat plastic surfaces, uniform matte cliffs, solid-colored foliage cards without translucency/SSS.",
        ue5_root_cause: "ASA materials are deep UMaterialInstanceConstant hierarchies over master shaders with StaticSwitchParameters, TextureParameterValues, and custom ORM channel packing.",
        fix_checklist: &[
            "Walk the full UMaterialInterface parent chain in crates/ark-material-bridge/.",
            "Resolve Albedo, Normal, ORM (AO/Roughness/Metallic), Subsurface, Emissive, and OpacityMask slots without silent FallbackConstant substitution.",
            "Record every unmapped parameter name in MaterialAuditEntry::unmapped_params so regressions fail CI immediately.",
        ],
    },
    RuleExplanation {
        code: "E003",
        slug: "texture-degradation",
        severity: Severity::Error,
        pillar: Pillar::Textures,
        summary: "Texture decoded below 256px (for >=512px source), missed GPU-only Virtual Texture pool, used 1x1 neutral fallback, or bound BC5/normal map as sRGB.",
        symptoms: "Blurry low-res sand/bark textures, flat grey surfaces, or severely skewed/plastic normal lighting.",
        ue5_root_cause: "UE 5.8.3 ASA streams most landscape/rock/foliage textures as Virtual Textures (`mips=0, vt != 0`) with BC5 tangent normals that MUST be sampled linearly (UNORM, never SRGB).",
        fix_checklist: &[
            "Decode VT tile payloads at >=512-1024px with border gutter stripping and pure-Rust BC1/BC3/BC4/BC5/BC7 decoding.",
            "Force `is_srgb_gpu = false` for all normal maps and BC5 formats.",
            "Replace silent 1x1 fallback textures with explicit TextureAuditStatus::Neutral1x1Fallback errors.",
        ],
    },
    RuleExplanation {
        code: "E004",
        slug: "landscape-weightmap",
        severity: Severity::Error,
        pillar: Pillar::Landscape,
        summary: "ALandscape tile fell back to SyntheticSlopeFallback weightmaps or is missing layer textures.",
        symptoms: "Smooth featureless PS2 beach sand and unnatural elevation/slope banding across terrain.",
        ue5_root_cause: "UE5 ALandscape stores artist-painted splat weights in ULandscapeComponent::WeightmapTextures (+0x07D0) scaled by WeightmapScaleBias (+0x0710).",
        fix_checklist: &[
            "Decode real ULandscapeComponent::WeightmapTextures RGBA channels per tile in crates/ark-ue-bridge/src/live_mesh/landscape.rs.",
            "Bind all referenced landscape layer albedo/normal/ORM textures with matching UV tiling.",
        ],
    },
    RuleExplanation {
        code: "E005",
        slug: "clutter-dropped",
        severity: Severity::Error,
        pillar: Pillar::FoliageClutter,
        summary: "More than 10% of UE5 foliage/beach clutter instances were dropped, or 0 clutter was drawn on tiles with GrassType varieties.",
        symptoms: "Barren beach sand and empty jungle floors missing pebbles, shells, driftwood, and turf blades.",
        ue5_root_cause: "ASA scatters fine ground cover via ULandscapeGrassType and UHierarchicalInstancedStaticMeshComponent (`PerInstanceSMData` +0x0800), which vanish if skipped or aggressively screen-size culled.",
        fix_checklist: &[
            "Extract all ULandscapeGrassType varieties and HISM PerInstanceSMData instances.",
            "Align culling distances with UInstancedStaticMeshComponent::InstanceStartCullDistance (+0x08B4) and InstanceEndCullDistance (+0x08B8).",
        ],
    },
    RuleExplanation {
        code: "E006",
        slug: "lighting-atmosphere-drift",
        severity: Severity::Error,
        pillar: Pillar::LightingAtmosphere,
        summary: "Vulkan FrameUniforms drifted numerically from live UE5 UWorld lighting, atmosphere, cloud, fog, exposure, or water ground truth.",
        symptoms: "Wrong sun angle/color, flat midday washout, mismatched horizon fog, wrong cloud altitude, over/under-exposed image, or floating/submerged ocean plane.",
        ue5_root_cause: "Hardcoding lighting/atmosphere/fog/cloud constants in live.wgsl bypasses UE5's live DirectionalLightComponent (+0x02BC/+0x02D8/+0x0498/+0x04AC), SkyLightComponent (+0x02BC/+0x0330), SkyAtmosphereComponent (+0x029C..+0x0350), VolumetricCloudComponent (+0x0298..+0x0330), ExponentialHeightFogComponent (+0x029C..+0x0368), PostProcessVolume (+0x04F0/+0x1720), and WaterMeshComponent (+0x0930).",
        fix_checklist: &[
            "Extract all live UE5 scene truth fields using verified client offsets in crates/ark-render-lint/src/ue5_scene_truth.rs.",
            "Run `ark-render-lint verify-offsets` after any ArkAscended.exe patch to catch client offset shifts (like LightSourceAngle +0x0498).",
            "Upload live values into FrameUniforms every frame and assert zero drift in RenderParityAudit::scene_lighting.",
        ],
    },
    RuleExplanation {
        code: "E007",
        slug: "slate-cutover-fallback",
        severity: Severity::Error,
        pillar: Pillar::SlateCutover,
        summary: "Slate UI compositing fell back to backbuffer copy, used R10G10B10A2_UNORM (2-bit alpha), redirected 0 draws, or logged interop errors.",
        symptoms: "Opaque dark grey/black boxes around ARK hotbar, inventory, tooltips, and translucent menus.",
        ue5_root_cause: "HDR swapchains use DXGI_FORMAT_R10G10B10A2_UNORM (only 2 bits = 4 levels of alpha). Compositing Slate cleanly over Vulkan requires redirecting Slate render targets to a dedicated R8G8B8A8_UNORM shared texture.",
        fix_checklist: &[
            "Intercept Slate D3D12 render pass targets and redirect to a dedicated R8G8B8A8_UNORM shared resource.",
            "Verify `slate_draws_redirected > 0` and `interop_errors == 0` in CutoverAudit.",
        ],
    },
    RuleExplanation {
        code: "E008",
        slug: "shader-geometry-invariants",
        severity: Severity::Error,
        pillar: Pillar::ShaderInvariants,
        summary: "Fundamental shading or geometry invariant broken (normal Y axis, sRGB/linear mismatch, missing tangents, unskinned skeletal mesh, or NaN/Inf scalars).",
        symptoms: "Inverted rock/bark bumps (lit from below), washed-out albedo, broken specular roughness, T-posing dinos/1P hands, or black NaN pixel fireflies.",
        ue5_root_cause: "UE5 tangent-space normal maps follow DirectX -Y convention, require per-vertex TangentX+sign, decode albedo as sRGB->linear while keeping ORM linear, and skin dynamic meshes via ComponentSpaceTransformsArray (+0x07A0).",
        fix_checklist: &[
            "Flip normal map Y (`n.y = -n.y`) for UE5 DirectXMinusY assets.",
            "Extract vertex tangents for every normal-mapped mesh (`has_tangents == true`).",
            "Verify `unskinned_skeletal_draws == 0` and zero NaN/Inf values in FrameUniforms.",
        ],
    },
    RuleExplanation {
        code: "W001",
        slug: "nanite-triangle-budget",
        severity: Severity::Warning,
        pillar: Pillar::NaniteGeometry,
        summary: "Nanite leaf pages are active but decoded <50% of input triangle count.",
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
        summary: "Texture decoded >=256px but still below native UE5 source resolution.",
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

/// Looks up a rule explanation by code (case-insensitive, e.g. `"E001"` or `"e001"`).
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
    if la <= 1e-6 || lb <= 1e-6 {
        return 180.0;
    }
    let dot = (f64::from(a[0]) * f64::from(b[0])
        + f64::from(a[1]) * f64::from(b[1])
        + f64::from(a[2]) * f64::from(b[2]))
        / (la * lb);
    dot.clamp(-1.0, 1.0).acos().to_degrees()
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
