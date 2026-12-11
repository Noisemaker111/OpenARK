//! Structured per-capture telemetry contract (`RenderParityAudit` v1 + `StrictParityAudit` v2).
//!
//! Emitted by `ark-renderer-host` / `prove-renderer.ts` on every capture so `ark-render-lint`
//! can catch every silent fallback, degraded Nanite cluster, low-res VT mip, unmapped material
//! channel, synthetic weightmap, dropped clutter batch, hardcoded lighting parameter, post-shader
//! lighting clamp, Slate RT alpha fallback, missing evidence (`E009`), and shader/geometry
//! invariant violation deterministically in milliseconds.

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

fn default_omitted() -> EvidenceStatus {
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
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid `section_evidence` block: {e}"))
            })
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
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid `map_name_source`: {e}"))
            })
            .transpose()?;
        let engine_version = obj
            .get("engine_version")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(default_engine_version);
        let frame_index = obj
            .get("frame_index")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let resolution: [u32; 2] = obj
            .get("resolution")
            .filter(|v| !v.is_null())
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid `resolution` array: {e}"))
            })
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
        let materials_status =
            resolve_status("materials", explicit_evidence.as_ref().map(|e| &e.materials));
        let textures_status =
            resolve_status("textures", explicit_evidence.as_ref().map(|e| &e.textures));
        let landscape_status =
            resolve_status("landscape", explicit_evidence.as_ref().map(|e| &e.landscape));
        let lighting_status = resolve_status(
            "scene_lighting",
            explicit_evidence.as_ref().map(|e| &e.scene_lighting),
        );
        let cutover_status =
            resolve_status("cutover", explicit_evidence.as_ref().map(|e| &e.cutover));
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
            Some(v) => serde_json::from_value(v)
                .map_err(|e| format!("invalid `meshes` section: {e}"))?,
            None => Vec::new(),
        };
        let materials: Vec<StrictMaterialAuditEntry> = match parse_vec("materials")? {
            Some(v) => serde_json::from_value(v)
                .map_err(|e| format!("invalid `materials` section: {e}"))?,
            None => Vec::new(),
        };
        let textures: Vec<StrictTextureAuditEntry> = match parse_vec("textures")? {
            Some(v) => serde_json::from_value(v)
                .map_err(|e| format!("invalid `textures` section: {e}"))?,
            None => Vec::new(),
        };
        let landscape: Vec<StrictLandscapeTileAuditEntry> = match parse_vec("landscape")? {
            Some(v) => serde_json::from_value(v)
                .map_err(|e| format!("invalid `landscape` section: {e}"))?,
            None => Vec::new(),
        };
        let scene_lighting: Option<StrictSceneLightingAudit> = match parse_vec("scene_lighting")? {
            Some(v) => Some(
                serde_json::from_value(v)
                    .map_err(|e| format!("invalid `scene_lighting` section: {e}"))?,
            ),
            None => None,
        };
        let cutover: Option<StrictCutoverAudit> = match parse_vec("cutover")? {
            Some(v) => Some(
                serde_json::from_value(v)
                    .map_err(|e| format!("invalid `cutover` section: {e}"))?,
            ),
            None => None,
        };
        let shader_invariants: Option<StrictShaderInvariantsAudit> =
            match parse_vec("shader_invariants")? {
                Some(v) => Some(
                    serde_json::from_value(v)
                        .map_err(|e| format!("invalid `shader_invariants` section: {e}"))?,
                ),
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
        let raw = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "failed to read real-shader receipts file `{}`: {e}",
                path.display()
            )
        })?;
        Self::from_json_str(&raw)
    }

    /// Parses a `pass_receipts.json` payload and validates its schema version.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|e| format!("failed to parse real-shader receipts JSON: {e}"))?;
        if parsed.schema_version != REAL_SHADER_RECEIPT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported pass_receipts.json schema_version {} (expected {})",
                parsed.schema_version, REAL_SHADER_RECEIPT_SCHEMA_VERSION
            ));
        }
        Ok(parsed)
    }
}
