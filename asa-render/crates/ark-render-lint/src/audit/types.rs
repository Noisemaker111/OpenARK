//! Legacy v1 audit types, strict evidence/provenance enums, and lighting-presence flags.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Legacy v1 JSON schema version for `RenderParityAudit` (kept for host crate compatibility).
pub const AUDIT_SCHEMA_VERSION: u32 = 1;

/// Strict v2 JSON schema version with typed provenance, `EvidenceStatus`, presence flags,
/// same-frame composition receipts, and shader verification metadata.
pub const STRICT_AUDIT_SCHEMA_VERSION: u32 = 2;

/// Bitflags matching `ark-ue-bridge/src/host_abi.rs::SCENE_LIGHTING_HAS_*`.
pub const SCENE_LIGHTING_HAS_SUN: u32 = 1 << 0;
pub const SCENE_LIGHTING_HAS_SKY_LIGHT: u32 = 1 << 1;
pub const SCENE_LIGHTING_HAS_SKY_ATMOSPHERE: u32 = 1 << 2;
pub const SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD: u32 = 1 << 3;
pub const SCENE_LIGHTING_HAS_HEIGHT_FOG: u32 = 1 << 4;
pub const SCENE_LIGHTING_HAS_POST_PROCESS: u32 = 1 << 5;
pub const SCENE_LIGHTING_HAS_WATER_LEVEL: u32 = 1 << 6;
pub const SCENE_LIGHTING_HAS_FOG_ORIGIN_Z: u32 = 1 << 7;

/// Minimum required UE5 lighting/environment subsystem extraction flags for an outdoor map.
pub const REQUIRED_LIGHTING_PRESENT_FLAGS: u32 = SCENE_LIGHTING_HAS_SUN
    | SCENE_LIGHTING_HAS_SKY_LIGHT
    | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
    | SCENE_LIGHTING_HAS_HEIGHT_FOG
    | SCENE_LIGHTING_HAS_POST_PROCESS
    | SCENE_LIGHTING_HAS_WATER_LEVEL;

// =============================================================================
// Legacy v1 structs (stable Rust field layout for external producer crates)
// =============================================================================

/// Top-level structured parity audit emitted on every capture (v1 wire layout).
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

pub(super) fn default_engine_version() -> String {
    "UE 5.8.3 (ARK 98.15)".to_string()
}

pub(super) fn default_one_u32() -> u32 {
    1
}

pub(super) fn default_true() -> bool {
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
        let audit: Self = serde_json::from_str(raw).map_err(|e| format!("failed to parse audit JSON: {e}"))?;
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

/// Per-asset Nanite / mesh geometry parity entry (v1 wire layout).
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

/// Per-material black-box translation audit entry (v1 wire layout).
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

pub(super) fn default_channel_not_used() -> ChannelStatus {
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

/// Per-texture mip, virtual texture, and color-space audit entry (v1 wire layout).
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

/// Per-tile `ALandscape` weightmap and grass/foliage clutter audit entry (v1 wire layout).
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

/// D3D12/D3D11 <-> Vulkan swapchain cutover and Slate HUD audit entry (v1 wire layout).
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

/// Shader color-space, normal-axis, numeric hygiene, and skinning invariants (v1 wire layout).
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

// =============================================================================
// Strict v2 Evidence & Provenance Contract (closes P2 #1-#8 fake-PASS loopholes)
// =============================================================================

/// Explicit evidence presence state for every audit section (`E009`).
///
/// Omitted JSON sections are never silently deserialized into empty vectors and marked `PASS`;
/// a section may only be empty or absent when explicitly marked `ProvenAbsent` with a non-empty reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// Section was emitted and populated from live capture data.
    Present,
    /// Producer explicitly proved this section is absent in the scene with a non-empty reason.
    ProvenAbsent { reason: String },
    /// Section key was omitted or null in the JSON payload.
    Omitted,
}

impl EvidenceStatus {
    #[must_use]
    pub fn is_valid_proven_absent(&self) -> bool {
        matches!(self, Self::ProvenAbsent { reason } if !reason.trim().is_empty())
    }
}

/// Per-section evidence tracking table (`E009`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionEvidence {
    #[serde(default = "default_omitted")]
    pub meshes: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub materials: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub textures: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub landscape: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub scene_lighting: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub cutover: EvidenceStatus,
    #[serde(default = "default_omitted")]
    pub shader_invariants: EvidenceStatus,
}

pub(super) fn default_omitted() -> EvidenceStatus {
    EvidenceStatus::Omitted
}

impl SectionEvidence {
    #[must_use]
    pub fn all_present() -> Self {
        Self {
            meshes: EvidenceStatus::Present,
            materials: EvidenceStatus::Present,
            textures: EvidenceStatus::Present,
            landscape: EvidenceStatus::Present,
            scene_lighting: EvidenceStatus::Present,
            cutover: EvidenceStatus::Present,
            shader_invariants: EvidenceStatus::Present,
        }
    }

    #[must_use]
    pub fn all_omitted() -> Self {
        Self {
            meshes: EvidenceStatus::Omitted,
            materials: EvidenceStatus::Omitted,
            textures: EvidenceStatus::Omitted,
            landscape: EvidenceStatus::Omitted,
            scene_lighting: EvidenceStatus::Omitted,
            cutover: EvidenceStatus::Omitted,
            shader_invariants: EvidenceStatus::Omitted,
        }
    }
}

/// Provenance of `map_name` metadata (catches hardcoded `TheIsland_WP` fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MapNameSource {
    LiveWorld,
    CliOrEnvOverride,
    DefaultFallback,
    Unverified,
}

/// Provenance of vertex tangent availability (`E008`, closes `size_of::<LiveVertex>()` loophole).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TangentProvenance {
    /// Verified per-vertex tangent stream uploaded from UE5 mesh buffers or MikkTSpace.
    VerifiedPerVertexStream,
    /// Inferred solely from `size_of::<LiveVertex>() >= 48` without checking vertex contents.
    InferredFromStructSize,
    /// Tangent stream absent.
    Missing,
    /// Omitted / unverified legacy metadata.
    Unverified,
}

/// Provenance of material channel binding claims (`E002`, closes tint/obelisk/neutral-view loopholes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaterialBindingProvenance {
    /// Verified against real GPU draw bindings / resolved shader permutation SRVs.
    VerifiedDrawBindings,
    /// `Mapped` was inferred from scalar tint, name heuristic, or obelisk exemption.
    HeuristicOrTintExemption,
    /// Bind group substituted a 1x1 neutral view while keeping `Mapped` flags.
    NeutralViewSubstituted,
    /// Omitted / unverified legacy metadata.
    Unverified,
}

/// Provenance of texture source vs decoded dimensions (`E003`, closes albedo-floor & copy-from-decoded loopholes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureDimsProvenance {
    /// Source dimensions read directly from UE5 `UTexture2D`/VT metadata and GPU view dims verified.
    VerifiedSourceAndGpuView,
    /// Normal/ORM dimensions inferred from albedo dimensions or a 256px floor.
    InferredFromAlbedoOrFloor,
    /// Non-VT source dimensions copied from decoded dimensions (hides mip degradation).
    SourceCopiedFromDecoded,
    /// Omitted / unverified legacy metadata.
    Unverified,
}

/// Source of landscape clutter ground-truth instance counts (`E005`, closes circular host-scatter reference).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClutterReferenceSource {
    /// Real UE5 Landscape Grass / HISM `PerInstanceSMData` published buffers.
    UePublishedInstanceBuffers,
    /// Host's own capped synthetic scatter output (circular self-reference).
    HostSyntheticScatter,
    /// Omitted / unverified legacy metadata.
    Unverified,
}

/// Typed DXGI/Vulkan Slate render-target format (`E007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypedSlateFormat {
    R8G8B8A8Unorm,
    B8G8R8A8Unorm,
    R10G10B10A2Unorm,
    Unknown,
}

impl TypedSlateFormat {
    #[must_use]
    pub const fn has_full_8bit_alpha(self) -> bool {
        matches!(self, Self::R8G8B8A8Unorm | Self::B8G8R8A8Unorm)
    }
}

/// Same-frame swapchain present outcome (`E007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresentOutcome {
    /// Vulkan 3D scene + Slate UI composited and presented on this exact `frame_index`.
    CompositedPresented,
    /// Fell back to native UE5 swapchain present on this frame.
    NativeFallback,
    /// Present failed, skipped, or timed out.
    Failed,
}

/// Same-frame composition receipt proving Slate cutover succeeded on THIS exact frame (`E007`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCompositionReceipt {
    /// Frame index of the composited present; MUST match `StrictParityAudit::frame_index`.
    pub frame_index: u64,
    /// Typed Slate RT format observed on this frame.
    pub typed_slate_format: TypedSlateFormat,
    /// Slate draws redirected on THIS frame only (not a cumulative historical counter).
    pub frame_slate_draws: u32,
    /// Observed swapchain present outcome on this frame.
    pub present_outcome: PresentOutcome,
    /// True only when emitted by live client cutover telemetry (not host-invented).
    pub from_client_telemetry: bool,
}

/// Provenance of shader invariant verification (`E008`, closes comment-check & hardcoded `true` loopholes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShaderCheckProvenance {
    /// Verified from comment-stripped executable WGSL/SPIR-V or actual GPU `VkImageView` formats.
    VerifiedFromExecutableOrGpuState,
    /// Checked via naive substring search (vulnerable to WGSL comments).
    CommentOrSubstringHeuristic,
    /// Hardcoded constant boolean in host code.
    HardcodedConstant,
    /// Omitted / unverified legacy metadata.
    Unverified,
}
