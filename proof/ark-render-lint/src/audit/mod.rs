//! Structured per-capture telemetry contract (`RenderParityAudit` v1 + `StrictParityAudit` v2).
//!
//! Emitted by `prove-renderer.ts` on every capture so `ark-render-lint`
//! can catch every silent fallback, degraded Nanite cluster, low-res VT mip, unmapped material
//! channel, synthetic weightmap, dropped clutter batch, hardcoded lighting parameter, post-shader
//! lighting clamp, Slate RT alpha fallback, missing evidence (`E009`), and shader/geometry
//! invariant violation deterministically in milliseconds.

mod types;

pub use self::types::*;

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Strict mesh audit entry with Nanite page-decode, triangle-cap, and tangent provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictMeshAuditEntry {
    pub asset_name: String,
    pub has_nanite_resources: bool,
    pub nanite_input_tris: u64,
    pub decoded_tris: u64,
    pub source: MeshGeometrySource,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    pub instance_count: u32,
    pub has_tangents: bool,
    #[serde(default = "default_true")]
    pub uses_normal_map: bool,
    #[serde(default)]
    pub screen_coverage_pct: Option<f32>,
    #[serde(default)]
    pub nanite_streamable_pages_decoded: Option<u32>,
    #[serde(default)]
    pub nanite_total_streamable_pages: Option<u32>,
    #[serde(default)]
    pub static_triangle_cap_applied: Option<bool>,
    #[serde(default)]
    pub triangle_cap_limit: Option<u64>,
    #[serde(default)]
    pub tangent_provenance: Option<TangentProvenance>,
}

impl From<&MeshAuditEntry> for StrictMeshAuditEntry {
    fn from(m: &MeshAuditEntry) -> Self {
        Self {
            asset_name: m.asset_name.clone(),
            has_nanite_resources: m.has_nanite_resources,
            nanite_input_tris: m.nanite_input_tris,
            decoded_tris: m.decoded_tris,
            source: m.source,
            fallback_reason: m.fallback_reason.clone(),
            instance_count: m.instance_count,
            has_tangents: m.has_tangents,
            uses_normal_map: m.uses_normal_map,
            screen_coverage_pct: m.screen_coverage_pct,
            nanite_streamable_pages_decoded: None,
            nanite_total_streamable_pages: None,
            static_triangle_cap_applied: None,
            triangle_cap_limit: None,
            tangent_provenance: None,
        }
    }
}

/// Strict material audit entry requiring verified draw-time binding provenance (`E002`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictMaterialAuditEntry {
    pub material_name: String,
    #[serde(default)]
    pub parent_name: Option<String>,
    pub shading_model: String,
    pub blend_mode: String,
    pub albedo_status: ChannelStatus,
    pub normal_status: ChannelStatus,
    pub orm_status: ChannelStatus,
    pub emissive_status: ChannelStatus,
    pub subsurface_status: ChannelStatus,
    #[serde(default = "default_channel_not_used")]
    pub opacity_status: ChannelStatus,
    #[serde(default)]
    pub unmapped_params: Vec<String>,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default = "default_one_u32")]
    pub instance_count: u32,
    #[serde(default)]
    pub binding_provenance: Option<MaterialBindingProvenance>,
    #[serde(default)]
    pub neutral_view_substituted: Option<bool>,
    #[serde(default)]
    pub obelisk_or_name_exemption: Option<bool>,
}

impl From<&MaterialAuditEntry> for StrictMaterialAuditEntry {
    fn from(m: &MaterialAuditEntry) -> Self {
        Self {
            material_name: m.material_name.clone(),
            parent_name: m.parent_name.clone(),
            shading_model: m.shading_model.clone(),
            blend_mode: m.blend_mode.clone(),
            albedo_status: m.albedo_status,
            normal_status: m.normal_status,
            orm_status: m.orm_status,
            emissive_status: m.emissive_status,
            subsurface_status: m.subsurface_status,
            opacity_status: m.opacity_status,
            unmapped_params: m.unmapped_params.clone(),
            fallback_reason: m.fallback_reason.clone(),
            instance_count: m.instance_count,
            binding_provenance: None,
            neutral_view_substituted: None,
            obelisk_or_name_exemption: None,
        }
    }
}

/// Strict texture audit entry requiring verified dim provenance and neutral-view honesty (`E003`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictTextureAuditEntry {
    pub texture_name: String,
    pub pixel_format: String,
    pub is_virtual_texture: bool,
    pub source_dim: [u32; 2],
    pub decoded_dim: [u32; 2],
    pub is_srgb_gpu: bool,
    pub is_normal_map: bool,
    pub status: TextureAuditStatus,
    #[serde(default = "default_one_u32")]
    pub usage_count: u32,
    #[serde(default)]
    pub dims_provenance: Option<TextureDimsProvenance>,
    #[serde(default)]
    pub neutral_view_bound: Option<bool>,
}

impl From<&TextureAuditEntry> for StrictTextureAuditEntry {
    fn from(t: &TextureAuditEntry) -> Self {
        Self {
            texture_name: t.texture_name.clone(),
            pixel_format: t.pixel_format.clone(),
            is_virtual_texture: t.is_virtual_texture,
            source_dim: t.source_dim,
            decoded_dim: t.decoded_dim,
            is_srgb_gpu: t.is_srgb_gpu,
            is_normal_map: t.is_normal_map,
            status: t.status,
            usage_count: t.usage_count,
            dims_provenance: None,
            neutral_view_bound: None,
        }
    }
}

/// Strict landscape tile entry catching fallback weights and circular synthetic scatter (`E004`/`E005`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictLandscapeTileAuditEntry {
    pub tile_key: String,
    pub weightmap_source: WeightmapSource,
    #[serde(default)]
    pub layer_names: Vec<String>,
    #[serde(default)]
    pub missing_layer_textures: Vec<String>,
    pub ue_grass_varieties: u32,
    pub ue_foliage_instances: u32,
    pub drawn_clutter_instances: u32,
    pub culled_by_proj_ratio: f32,
    #[serde(default)]
    pub used_fallback_weights: Option<bool>,
    #[serde(default)]
    pub weightmap_truncated_layers: Option<u32>,
    #[serde(default)]
    pub clutter_reference_source: Option<ClutterReferenceSource>,
    #[serde(default)]
    pub host_scatter_capped: Option<bool>,
}

impl From<&LandscapeTileAuditEntry> for StrictLandscapeTileAuditEntry {
    fn from(l: &LandscapeTileAuditEntry) -> Self {
        Self {
            tile_key: l.tile_key.clone(),
            weightmap_source: l.weightmap_source,
            layer_names: l.layer_names.clone(),
            missing_layer_textures: l.missing_layer_textures.clone(),
            ue_grass_varieties: l.ue_grass_varieties,
            ue_foliage_instances: l.ue_foliage_instances,
            drawn_clutter_instances: l.drawn_clutter_instances,
            culled_by_proj_ratio: l.culled_by_proj_ratio,
            used_fallback_weights: None,
            weightmap_truncated_layers: None,
            clutter_reference_source: None,
            host_scatter_capped: None,
        }
    }
}

/// Strict lighting audit requiring UE5 subsystem presence flags and rejecting post-shader clamps (`E006`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictSceneLightingAudit {
    pub ue_truth: LightingState,
    pub vulkan_uniforms: LightingState,
    #[serde(default)]
    pub ue_present_flags: Option<u32>,
    #[serde(default)]
    pub ue_truth_overwritten_from_fallback: Option<bool>,
    #[serde(default)]
    pub post_shader_clamps: Vec<String>,
    #[serde(default)]
    pub post_shader_clamps_verified_none: Option<bool>,
    #[serde(default)]
    pub scene_epoch_matched: Option<bool>,
}

impl From<&SceneLightingAudit> for StrictSceneLightingAudit {
    fn from(s: &SceneLightingAudit) -> Self {
        Self {
            ue_truth: s.ue_truth.clone(),
            vulkan_uniforms: s.vulkan_uniforms.clone(),
            ue_present_flags: None,
            ue_truth_overwritten_from_fallback: None,
            post_shader_clamps: Vec::new(),
            post_shader_clamps_verified_none: None,
            scene_epoch_matched: None,
        }
    }
}

/// Strict Slate cutover audit requiring a same-frame composition receipt (`E007`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictCutoverAudit {
    pub slate_format: String,
    pub slate_rt_mode: SlateRtMode,
    pub slate_draws_redirected: u32,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub interop_errors: u32,
    #[serde(default)]
    pub composition_receipt: Option<FrameCompositionReceipt>,
}

impl From<&CutoverAudit> for StrictCutoverAudit {
    fn from(c: &CutoverAudit) -> Self {
        Self {
            slate_format: c.slate_format.clone(),
            slate_rt_mode: c.slate_rt_mode,
            slate_draws_redirected: c.slate_draws_redirected,
            fallback_reason: c.fallback_reason.clone(),
            interop_errors: c.interop_errors,
            composition_receipt: None,
        }
    }
}

/// Strict shader invariant audit rejecting comment-based normal checks and hardcoded sRGB flags (`E008`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictShaderInvariantsAudit {
    pub normal_y_convention: NormalYConvention,
    pub srgb_albedo_decoded_linear: bool,
    pub linear_orm_no_srgb: bool,
    #[serde(default)]
    pub nan_uniform_count: u32,
    #[serde(default)]
    pub inf_uniform_count: u32,
    #[serde(default)]
    pub unskinned_skeletal_draws: u32,
    #[serde(default)]
    pub total_skeletal_draws: u32,
    #[serde(default)]
    pub normal_y_provenance: Option<ShaderCheckProvenance>,
    #[serde(default)]
    pub srgb_albedo_provenance: Option<ShaderCheckProvenance>,
    #[serde(default)]
    pub linear_orm_provenance: Option<ShaderCheckProvenance>,
    #[serde(default)]
    pub wgsl_source_excerpt: Option<String>,
}

impl From<&ShaderInvariantsAudit> for StrictShaderInvariantsAudit {
    fn from(i: &ShaderInvariantsAudit) -> Self {
        Self {
            normal_y_convention: i.normal_y_convention,
            srgb_albedo_decoded_linear: i.srgb_albedo_decoded_linear,
            linear_orm_no_srgb: i.linear_orm_no_srgb,
            nan_uniform_count: i.nan_uniform_count,
            inf_uniform_count: i.inf_uniform_count,
            unskinned_skeletal_draws: i.unskinned_skeletal_draws,
            total_skeletal_draws: i.total_skeletal_draws,
            normal_y_provenance: None,
            srgb_albedo_provenance: None,
            linear_orm_provenance: None,
            wgsl_source_excerpt: None,
        }
    }
}

/// Complete evidence-aware parity audit parsed by `ark-render-lint check` (supports schema v1 & v2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrictParityAudit {
    pub schema_version: u32,
    pub capture_id: String,
    pub map_name: String,
    #[serde(default)]
    pub map_name_source: Option<MapNameSource>,
    pub engine_version: String,
    pub frame_index: u64,
    pub resolution: [u32; 2],
    pub section_evidence: SectionEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_audit_file: Option<String>,
    pub meshes: Vec<StrictMeshAuditEntry>,
    pub materials: Vec<StrictMaterialAuditEntry>,
    pub textures: Vec<StrictTextureAuditEntry>,
    pub landscape: Vec<StrictLandscapeTileAuditEntry>,
    pub scene_lighting: Option<StrictSceneLightingAudit>,
    pub cutover: Option<StrictCutoverAudit>,
    pub shader_invariants: Option<StrictShaderInvariantsAudit>,
}

impl StrictParityAudit {
    /// Loads and strictly parses a `parity-audit.json` file (schema v1 or v2) without silently
    /// filling omitted sections with empty `PASS` vectors.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read audit file `{}`: {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    /// Creates a missing-evidence shell when `parity-audit.json` is absent on disk so `E009`
    /// and `E010` (pixel diff) can both report deterministically in one `--strict` run.
    #[must_use]
    pub fn missing_audit_file(path_label: impl Into<String>, capture_id: impl Into<String>) -> Self {
        Self {
            schema_version: STRICT_AUDIT_SCHEMA_VERSION,
            capture_id: capture_id.into(),
            map_name: String::new(),
            map_name_source: Some(MapNameSource::Unverified),
            engine_version: default_engine_version(),
            frame_index: 0,
            resolution: [0, 0],
            section_evidence: SectionEvidence::all_omitted(),
            missing_audit_file: Some(path_label.into()),
            meshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
            landscape: Vec::new(),
            scene_lighting: None,
            cutover: None,
            shader_invariants: None,
        }
    }

    /// Converts a legacy v1 in-memory `RenderParityAudit` into a `StrictParityAudit`.
    /// Note that legacy v1 structs lack provenance fields, so strict provenance checks will flag them.
    #[must_use]
    pub fn from_legacy(audit: &RenderParityAudit) -> Self {
        Self {
            schema_version: audit.schema_version,
            capture_id: audit.capture_id.clone(),
            map_name: audit.map_name.clone(),
            map_name_source: None,
            engine_version: audit.engine_version.clone(),
            frame_index: audit.frame_index,
            resolution: audit.resolution,
            section_evidence: SectionEvidence::all_present(),
            missing_audit_file: None,
            meshes: audit.meshes.iter().map(StrictMeshAuditEntry::from).collect(),
            materials: audit.materials.iter().map(StrictMaterialAuditEntry::from).collect(),
            textures: audit.textures.iter().map(StrictTextureAuditEntry::from).collect(),
            landscape: audit
                .landscape
                .iter()
                .map(StrictLandscapeTileAuditEntry::from)
                .collect(),
            scene_lighting: Some(StrictSceneLightingAudit::from(&audit.scene_lighting)),
            cutover: Some(StrictCutoverAudit::from(&audit.cutover)),
            shader_invariants: Some(StrictShaderInvariantsAudit::from(&audit.shader_invariants)),
        }
    }

    /// Parses JSON (schema v1 or v2), explicitly tracking which sections were present vs omitted.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let root: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| format!("failed to parse audit JSON: {e}"))?;
        let obj = root
            .as_object()
            .ok_or_else(|| "audit JSON root must be a JSON object".to_string())?;

        let schema_version = obj
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "missing or invalid `schema_version` field in audit JSON".to_string())?
            as u32;
        if schema_version != AUDIT_SCHEMA_VERSION && schema_version != STRICT_AUDIT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported audit schema_version {schema_version} (expected {AUDIT_SCHEMA_VERSION} or {STRICT_AUDIT_SCHEMA_VERSION})"
            ));
        }

        let explicit_evidence: Option<SectionEvidence> = obj
            .get("section_evidence")
            .or_else(|| obj.get("evidence"))
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()).map_err(|e| format!("invalid `section_evidence` block: {e}")))
            .transpose()?;

        let capture_id = obj
            .get("capture_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let map_name = obj
            .get("map_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let map_name_source: Option<MapNameSource> = obj
            .get("map_name_source")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()).map_err(|e| format!("invalid `map_name_source`: {e}")))
            .transpose()?;
        let engine_version = obj
            .get("engine_version")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(default_engine_version);
        let frame_index = obj.get("frame_index").and_then(serde_json::Value::as_u64).unwrap_or(0);
        let resolution: [u32; 2] = obj
            .get("resolution")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()).map_err(|e| format!("invalid `resolution` array: {e}")))
            .transpose()?
            .unwrap_or([0, 0]);
        let missing_audit_file = obj
            .get("missing_audit_file")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);

        let resolve_status = |key: &str, explicit: Option<&EvidenceStatus>| -> EvidenceStatus {
            let key_present = obj.get(key).is_some_and(|v| !v.is_null());
            if let Some(ev @ EvidenceStatus::ProvenAbsent { .. }) = explicit {
                return ev.clone();
            }
            if key_present {
                EvidenceStatus::Present
            } else {
                EvidenceStatus::Omitted
            }
        };

        let meshes_status = resolve_status("meshes", explicit_evidence.as_ref().map(|e| &e.meshes));
        let materials_status = resolve_status("materials", explicit_evidence.as_ref().map(|e| &e.materials));
        let textures_status = resolve_status("textures", explicit_evidence.as_ref().map(|e| &e.textures));
        let landscape_status = resolve_status("landscape", explicit_evidence.as_ref().map(|e| &e.landscape));
        let lighting_status = resolve_status("scene_lighting", explicit_evidence.as_ref().map(|e| &e.scene_lighting));
        let cutover_status = resolve_status("cutover", explicit_evidence.as_ref().map(|e| &e.cutover));
        let shader_status = resolve_status(
            "shader_invariants",
            explicit_evidence.as_ref().map(|e| &e.shader_invariants),
        );

        let parse_vec = |key: &str| -> Result<Option<serde_json::Value>, String> {
            match obj.get(key) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => Ok(Some(v.clone())),
            }
        };

        let meshes: Vec<StrictMeshAuditEntry> = match parse_vec("meshes")? {
            Some(v) => serde_json::from_value(v).map_err(|e| format!("invalid `meshes` section: {e}"))?,
            None => Vec::new(),
        };
        let materials: Vec<StrictMaterialAuditEntry> = match parse_vec("materials")? {
            Some(v) => serde_json::from_value(v).map_err(|e| format!("invalid `materials` section: {e}"))?,
            None => Vec::new(),
        };
        let textures: Vec<StrictTextureAuditEntry> = match parse_vec("textures")? {
            Some(v) => serde_json::from_value(v).map_err(|e| format!("invalid `textures` section: {e}"))?,
            None => Vec::new(),
        };
        let landscape: Vec<StrictLandscapeTileAuditEntry> = match parse_vec("landscape")? {
            Some(v) => serde_json::from_value(v).map_err(|e| format!("invalid `landscape` section: {e}"))?,
            None => Vec::new(),
        };
        let scene_lighting: Option<StrictSceneLightingAudit> = match parse_vec("scene_lighting")? {
            Some(v) => Some(serde_json::from_value(v).map_err(|e| format!("invalid `scene_lighting` section: {e}"))?),
            None => None,
        };
        let cutover: Option<StrictCutoverAudit> = match parse_vec("cutover")? {
            Some(v) => Some(serde_json::from_value(v).map_err(|e| format!("invalid `cutover` section: {e}"))?),
            None => None,
        };
        let shader_invariants: Option<StrictShaderInvariantsAudit> = match parse_vec("shader_invariants")? {
            Some(v) => {
                Some(serde_json::from_value(v).map_err(|e| format!("invalid `shader_invariants` section: {e}"))?)
            }
            None => None,
        };

        Ok(Self {
            schema_version,
            capture_id,
            map_name,
            map_name_source,
            engine_version,
            frame_index,
            resolution,
            section_evidence: SectionEvidence {
                meshes: meshes_status,
                materials: materials_status,
                textures: textures_status,
                landscape: landscape_status,
                scene_lighting: lighting_status,
                cutover: cutover_status,
                shader_invariants: shader_status,
            },
            missing_audit_file,
            meshes,
            materials,
            textures,
            landscape,
            scene_lighting,
            cutover,
            shader_invariants,
        })
    }
}

// =============================================================================
// Comment-stripping WGSL Normal-Y Verifier (closes P2 #5 comment-spoof loophole)
// =============================================================================

/// Strips WGSL line (`// ...`) and nested block (`/* ... */`) comments so shader invariant
/// verification can never be fooled by comment text like `// DirectX -Y` or `/* n.y = -n.y */`.
#[must_use]
pub fn strip_wgsl_comments(wgsl: &str) -> String {
    let bytes = wgsl.as_bytes();
    let mut out = String::with_capacity(wgsl.len());
    let mut i = 0usize;
    let mut block_depth = 0usize;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                out.push(' ');
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }

        // Preserve UTF-8 character safely.
        let ch = wgsl[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Verifies tangent-space DirectX `-Y` normal decoding strictly from executable (comment-stripped)
/// WGSL code, never from comments or identifier names like `DirectXMinusY`.
#[must_use]
pub fn verify_wgsl_normal_y_code(wgsl: &str) -> NormalYConvention {
    let stripped = strip_wgsl_comments(wgsl);
    // Normalize whitespace for robust executable statement detection.
    let compact: String = stripped.chars().filter(|c| !c.is_whitespace()).collect();

    let has_exec_y_flip = compact.contains("xy.y=-xy.y")
        || compact.contains("ny=-ny")
        || compact.contains("n.y=-n.y")
        || compact.contains("normal.y=-normal.y")
        || compact.contains("ts_n.y=-ts_n.y")
        || compact.contains(",-xy.y")
        || compact.contains(",-n.y")
        || compact.contains(",-ny")
        || compact.contains("1.0-n.y")
        || compact.contains("1.0-sample.g")
        || compact.contains("1.0-sampled.g")
        || compact.contains("-(sample.g*2.0-1.0)")
        || compact.contains("-(sampled.g*2.0-1.0)")
        || compact.contains("-(n_tex.g*2.0-1.0)");

    if has_exec_y_flip {
        NormalYConvention::DirectXMinusY
    } else {
        NormalYConvention::OpenGLPlusY
    }
}

// =============================================================================
// Real-Shader Vulkan 1.3 Pass Execution Receipts (`pass_receipts.json`)
// =============================================================================

/// Schema version for live `pass_receipts.json` emitted by `asa-client-prof` real-shader cutover.
pub const REAL_SHADER_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Cumulative telemetry block inside `pass_receipts.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealShaderCutoverTelemetry {
    pub active: bool,
    pub registered_psos: usize,
    #[serde(default)]
    pub skipped_mesh_psos: u64,
    pub cutover_passes: u64,
    pub shadow_passes: u64,
    pub native_fallback_passes: u64,
    pub total_vulkan_gpu_ms: f64,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Per-pass execution receipt entry inside `pass_receipts.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealShaderPassReceipt {
    pub frame_index: u64,
    pub pass_name: String,
    pub pass_signature: String,
    pub pso_hash: String,
    #[serde(default)]
    pub spirv_hash: String,
    #[serde(default)]
    pub e010_receipt_hash: Option<String>,
    pub decision: String,
    pub fallback_reason: String,
    pub executed_on_vulkan: bool,
    pub replaced_native: bool,
    pub vulkan_gpu_ms: f64,
    #[serde(default)]
    pub acquire_fence_value: u64,
    #[serde(default)]
    pub signal_fence_value: u64,
    #[serde(default)]
    pub imported_resource_count: usize,
}

/// Complete real-shader Vulkan 1.3 pass receipts evidence file (`pass_receipts.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealShaderReceiptsFile {
    pub schema_version: u32,
    pub telemetry: RealShaderCutoverTelemetry,
    #[serde(default)]
    pub imported_resources_active: usize,
    #[serde(default)]
    pub timeline_fence: u64,
    pub receipts: Vec<RealShaderPassReceipt>,
}

impl RealShaderReceiptsFile {
    /// Loads and validates a real-shader `pass_receipts.json` file from disk.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read real-shader receipts file `{}`: {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    /// Parses a `pass_receipts.json` payload and validates its schema version.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: Self =
            serde_json::from_str(raw).map_err(|e| format!("failed to parse real-shader receipts JSON: {e}"))?;
        if parsed.schema_version != REAL_SHADER_RECEIPT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported pass_receipts.json schema_version {} (expected {})",
                parsed.schema_version, REAL_SHADER_RECEIPT_SCHEMA_VERSION
            ));
        }
        Ok(parsed)
    }
}
