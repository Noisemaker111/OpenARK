//! Structured per-capture telemetry contract (`RenderParityAudit`, `schema_version: 1`).
//!
//! Emitted by `ark-renderer-host` / `prove-renderer.ts` on every capture so `ark-render-lint`
//! can catch every silent fallback, degraded Nanite cluster, low-res VT mip, unmapped material
//! channel, synthetic weightmap, dropped clutter batch, hardcoded lighting parameter, Slate RT
//! alpha fallback, and shader/geometry invariant violation deterministically in milliseconds.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Current JSON schema version for `RenderParityAudit`.
pub const AUDIT_SCHEMA_VERSION: u32 = 1;

/// Top-level structured parity audit emitted on every capture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderParityAudit {
    pub schema_version: u32,
    #[serde(default)]
    pub capture_id: String,
    #[serde(default)]
    pub map_name: String,
    #[serde(default = "default_engine_version")]
    pub engine_version: String,
    #[serde(default)]
    pub frame_index: u64,
    #[serde(default)]
    pub resolution: [u32; 2],
    #[serde(default)]
    pub meshes: Vec<MeshAuditEntry>,
    #[serde(default)]
    pub materials: Vec<MaterialAuditEntry>,
    #[serde(default)]
    pub textures: Vec<TextureAuditEntry>,
    #[serde(default)]
    pub landscape: Vec<LandscapeTileAuditEntry>,
    pub scene_lighting: SceneLightingAudit,
    pub cutover: CutoverAudit,
    pub shader_invariants: ShaderInvariantsAudit,
}

fn default_engine_version() -> String {
    "UE 5.8.3 (ARK 98.15)".to_string()
}

fn default_one_u32() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

impl RenderParityAudit {
    /// Loads and validates a `RenderParityAudit` JSON file from disk.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read audit file `{}`: {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    /// Parses a `RenderParityAudit` from a JSON string and checks schema version compatibility.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let audit: Self =
            serde_json::from_str(raw).map_err(|e| format!("failed to parse audit JSON: {e}"))?;
        if audit.schema_version != AUDIT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported audit schema_version {} (expected {})",
                audit.schema_version, AUDIT_SCHEMA_VERSION
            ));
        }
        Ok(audit)
    }
}

/// Geometry decode provenance for a static/Nanite mesh asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeshGeometrySource {
    /// Full high-detail UE5 Nanite leaf cluster pages decoded from `FNaniteResources`.
    NaniteLeafPages,
    /// Only coarse `RootData` clusters decoded (missing streamed leaf pages -> blocky silhouette).
    NaniteRootOnly,
    /// Fell back to low-poly coarse LOD0 / proxy mesh instead of Nanite clusters.
    Lod0Fallback,
    /// Mesh geometry failed to decode or bind completely.
    Missing,
}

/// Per-asset Nanite / mesh geometry parity entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshAuditEntry {
    pub asset_name: String,
    pub has_nanite_resources: bool,
    pub nanite_input_tris: u64,
    pub decoded_tris: u64,
    pub source: MeshGeometrySource,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    pub instance_count: u32,
    pub has_tangents: bool,
    /// Whether this mesh binds a normal-mapped material (defaults to `true` when omitted).
    #[serde(default = "default_true")]
    pub uses_normal_map: bool,
    /// Optional estimated screen-space coverage percentage `[0.0..100.0]` for severity ranking.
    #[serde(default)]
    pub screen_coverage_pct: Option<f32>,
}

/// Translation status for an individual PBR/material channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelStatus {
    /// Channel faithfully bound to a UE5 texture or evaluated expression graph.
    Mapped,
    /// Channel silently fell back to a flat constant scalar/color.
    FallbackConstant,
    /// Expected channel failed to resolve or bind.
    Missing,
    /// Channel is legitimately unused by this material's shading model / blend mode.
    NotUsed,
}

impl ChannelStatus {
    #[must_use]
    pub const fn is_degraded(self) -> bool {
        matches!(self, Self::FallbackConstant | Self::Missing)
    }
}

/// Per-material black-box translation audit entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialAuditEntry {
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
}

fn default_channel_not_used() -> ChannelStatus {
    ChannelStatus::NotUsed
}

/// Texture streaming, mip resolution, and readback status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureAuditStatus {
    /// Decoded at target high-resolution mip level.
    FullRes,
    /// Decoded at a lower mip level than the UE5 source texture.
    MipDegraded,
    /// Replaced with a synthetic 1x1 neutral fallback texture.
    Neutral1x1Fallback,
    /// Texture exists only in GPU-private memory / unreadable VT physical pool.
    GpuOnlyUnreadable,
}

/// Per-texture mip, virtual texture, and color-space audit entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextureAuditEntry {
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
}

/// Source of landscape splat/weightmap data for a terrain tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeightmapSource {
    /// Real UE5 `ULandscapeComponent::WeightmapTextures` decoded and bound.
    RealUeWeightmap,
    /// Synthetic height/slope procedural approximation (causes smooth PS2 beach/cliff bands).
    SyntheticSlopeFallback,
    /// Weightmap failed to load or bind.
    Missing,
}

/// Per-tile `ALandscape` weightmap and grass/foliage clutter audit entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandscapeTileAuditEntry {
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
}

/// Snapshot of physical lighting, atmosphere, cloud, fog, exposure, and water parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightingState {
    pub sun_dir: [f32; 3],
    pub sun_intensity: f32,
    pub sun_color: [f32; 3],
    pub sky_intensity: f32,
    pub fog_density: f32,
    pub fog_height_falloff: f32,
    pub cloud_bottom_km: f32,
    pub cloud_height_km: f32,
    pub exposure_ev100: f32,
    pub water_level_z: f32,
}

/// Side-by-side comparison of UE5 live `UWorld` ground truth vs Rust Vulkan `FrameUniforms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneLightingAudit {
    pub ue_truth: LightingState,
    pub vulkan_uniforms: LightingState,
}

/// Mode used to capture and composite UE5 Slate HUD/menus over the Vulkan 3D swapchain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlateRtMode {
    /// Dedicated `R8G8B8A8_UNORM` offscreen Slate RT with full 8-bit translucent alpha.
    DedicatedRgba8Redirect,
    /// Fallback copy from the HDR `R10G10B10A2_UNORM` backbuffer (quantizes alpha to 2 bits!).
    BackbufferCopyFallback,
    /// Slate compositing is missing or inactive.
    Missing,
}

/// D3D12/D3D11 <-> Vulkan swapchain cutover and Slate HUD audit entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CutoverAudit {
    pub slate_format: String,
    pub slate_rt_mode: SlateRtMode,
    pub slate_draws_redirected: u32,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub interop_errors: u32,
}

/// Tangent-space normal-map Y-axis convention applied in the fragment shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NormalYConvention {
    /// DirectX / Unreal Engine `-Y` convention (green channel flipped for right-handed tangent frame).
    DirectXMinusY,
    /// OpenGL `+Y` convention (causes inverted normal lighting on UE5 assets!).
    OpenGLPlusY,
}

/// Shader color-space, normal-axis, numeric hygiene, and skinning invariants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShaderInvariantsAudit {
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
}
