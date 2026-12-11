//! C-ABI wire contracts and dynamic loaders for `ark_renderer_host.dll` (`'ARKH'` ABI 3)
//! and `ark_swapchain_interop.dll` (`'ARKI'` ABI 1).
//!
//! Every struct layout, alignment, constant, and status code maintains byte-for-byte parity
//! with `asa-render/crates/ark-ue-bridge` and `asa-render/crates/ark-swapchain-interop`.

use core::ffi::{CStr, c_void};
use std::fmt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ---------------------------------------------------------------------------
// 1. `'ARKH'` ABI-3 wire constants & POD structs (ark_renderer_host.dll)
// ---------------------------------------------------------------------------

pub const HOST_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKH");
pub const HOST_ABI_VERSION: u32 = 3;
pub const HOST_STANDALONE_MODE: u32 = 0;
pub const HOST_LIVE_INGRESS: u32 = 1;
pub const ASA_ENGINE_FLAVOR: u32 = 1;
pub const ASE_ENGINE_FLAVOR: u32 = 2;

/// Bitflags in [`LiveSceneLightingPod::present_flags`] indicating which live world
/// lighting/atmosphere/cloud/fog/post-process/water components were observed in `UWorld`.
pub const SCENE_LIGHTING_HAS_SUN: u32 = 1 << 0;
pub const SCENE_LIGHTING_HAS_SKY_LIGHT: u32 = 1 << 1;
pub const SCENE_LIGHTING_HAS_SKY_ATMOSPHERE: u32 = 1 << 2;
pub const SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD: u32 = 1 << 3;
pub const SCENE_LIGHTING_HAS_HEIGHT_FOG: u32 = 1 << 4;
pub const SCENE_LIGHTING_HAS_POST_PROCESS: u32 = 1 << 5;
pub const SCENE_LIGHTING_HAS_WATER_LEVEL: u32 = 1 << 6;
/// Bitflags packed into [`SkeletalMeshPod::_pad`] matching `ark_ue_bridge::extract::SKEL_FLAG_*`.
pub const SKEL_FLAG_OWNER_NO_SEE: u8 = 1 << 0;
pub const SKEL_FLAG_ONLY_OWNER_SEE: u8 = 1 << 1;

/// FourCC magic `'ARKP'` & version identifying ASE UE 4.5 visual-parity extension payloads
/// (materials, resident texture mips, landscape surfaces/layers, skeletal LOD0 & bone matrices)
/// that accompany the byte-exact 648-byte ABI-3 [`LiveWorldSubmission`].
pub const ASE_PARITY_MAGIC: u32 = u32::from_le_bytes(*b"ARKP");
pub const ASE_PARITY_VERSION: u32 = 1;

/// Bitflags in [`AseMaterialPbrPod::param_flags`] reporting which PBR overrides were resolved
/// from `UMaterialInstance` / `UMaterial` parent chains.
pub const ASE_MAT_IS_INSTANCE: u32 = 1 << 0;
pub const ASE_MAT_OVERRIDES_BASE_PROPERTIES: u32 = 1 << 1;
pub const ASE_MAT_HAS_BASE_COLOR_TINT: u32 = 1 << 2;
pub const ASE_MAT_HAS_EMISSIVE_COLOR: u32 = 1 << 3;
pub const ASE_MAT_HAS_SUBSURFACE_COLOR: u32 = 1 << 4;
pub const ASE_MAT_HAS_ROUGHNESS_SCALAR: u32 = 1 << 5;
pub const ASE_MAT_HAS_METALLIC_SCALAR: u32 = 1 << 6;
pub const ASE_MAT_HAS_EMISSIVE_INTENSITY: u32 = 1 << 7;
pub const ASE_MAT_HAS_NORMAL_STRENGTH: u32 = 1 << 8;

/// Source of live skeletal skinning matrices in [`AseSkeletalSkinningPod::source_kind`].
pub const ASE_SKEL_BONE_SRC_NONE: u8 = 0;
pub const ASE_SKEL_BONE_SRC_SPACE_BASES: u8 = 1;
pub const ASE_SKEL_BONE_SRC_CACHED_SPACE_BASES: u8 = 2;
pub const ASE_SKEL_BONE_SRC_MASTER_POSE: u8 = 3;
pub const ASE_SKEL_BONE_SRC_GPU_SKIN_REF_TO_LOCAL: u8 = 4;

pub const SCENE_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKR");
pub const SCENE_ABI_VERSION: u32 = 1;
pub const DEFAULT_STANDALONE_MAX_STATICS: u32 = 65_536;
pub const DEFAULT_STANDALONE_MAX_SKELETAL: u32 = 4_096;
pub const DEFAULT_STANDALONE_BONES_PER_SKELETON: u32 = 64;
pub const DEFAULT_STANDALONE_MAX_LIGHTS: u32 = 512;

pub const ARK_HOST_OK: i32 = 0;
pub const ARK_HOST_ERR_NULL_PTR: i32 = -1;
pub const ARK_HOST_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_HOST_ERR_INVALID_ARG: i32 = -3;
pub const ARK_HOST_ERR_GPU_INIT: i32 = -4;
pub const ARK_HOST_ERR_GPU_RENDER: i32 = -5;
pub const HOST_ERR_PRESENT_UNAVAILABLE: i32 = -6;
pub const ARK_HOST_ERR_PANIC: i32 = -99;

/// Engine flavor discriminant matching `ark_vk_renderer::scene_abi::EngineFlavor`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineFlavor {
    AsaUe58 = ASA_ENGINE_FLAVOR,
    AseUe45 = ASE_ENGINE_FLAVOR,
}

impl From<EngineFlavor> for u32 {
    #[inline]
    fn from(flavor: EngineFlavor) -> Self {
        flavor as Self
    }
}

/// Exact-Parity Layer 4 subsystem identifiers matching `ark_ue_bridge::SubsystemId`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubsystemId {
    Renderer3D = 0,
    SlateUi = 1,
    SceneExtraction = 2,
    AnimationRigVm = 3,
    PhysicsMovement = 4,
    NetworkReplication = 5,
    NiagaraFoliageAudio = 6,
}

impl SubsystemId {
    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }
}

/// Opaque host handle owned across the `ark_renderer_host.dll` C-ABI boundary.
#[repr(C)]
pub struct ArkHostHandle {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkHostConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub max_static_instances: u32,
    pub max_skeletal_instances: u32,
    pub bones_per_skeleton: u32,
    pub max_lights: u32,
    pub enable_gpu: u32,
    pub initial_subsystem_mask: u32,
    pub mode: u32,
}

impl ArkHostConfigC {
    pub const fn new_ase_live(width: u32, height: u32, enable_gpu: bool, subsystem_mask: u32) -> Self {
        Self {
            magic: HOST_ABI_MAGIC,
            abi_version: HOST_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            width,
            height,
            max_static_instances: 0,
            max_skeletal_instances: 0,
            bones_per_skeleton: 0,
            max_lights: 0,
            enable_gpu: if enable_gpu { 1 } else { 0 },
            initial_subsystem_mask: subsystem_mask,
            mode: HOST_LIVE_INGRESS,
        }
    }

    pub const fn new_ase_standalone(
        width: u32,
        height: u32,
        enable_gpu: bool,
        subsystem_mask: u32,
        max_static_instances: u32,
        max_skeletal_instances: u32,
        bones_per_skeleton: u32,
        max_lights: u32,
    ) -> Self {
        Self {
            magic: HOST_ABI_MAGIC,
            abi_version: HOST_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            width,
            height,
            max_static_instances,
            max_skeletal_instances,
            bones_per_skeleton,
            max_lights,
            enable_gpu: if enable_gpu { 1 } else { 0 },
            initial_subsystem_mask: subsystem_mask,
            mode: HOST_STANDALONE_MODE,
        }
    }
}

/// Decoded UE4 `TArray<T>` header (`Data: u64`, `Num: i32`, `Max: i32`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TArrayHeader {
    pub data: u64,
    pub num: u32,
    pub max: u32,
}

/// Flat POD representation of an LWC double-precision transform (`80` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TransformPod {
    pub rotation_xyzw: [f64; 4],
    pub translation_xyz: [f64; 3],
    pub scale_xyz: [f64; 3],
}

impl TransformPod {
    /// Promotes UE 4.5 single-precision `FTransform` (`Rotation`, `Translation`, `Scale3D`)
    /// into ABI 2 double-precision `TransformPod`.
    #[inline]
    pub const fn from_ue45_f32(rot_xyzw: [f32; 4], trans_xyz: [f32; 3], scale_xyz: [f32; 3]) -> Self {
        Self {
            rotation_xyzw: [
                rot_xyzw[0] as f64,
                rot_xyzw[1] as f64,
                rot_xyzw[2] as f64,
                rot_xyzw[3] as f64,
            ],
            translation_xyz: [trans_xyz[0] as f64, trans_xyz[1] as f64, trans_xyz[2] as f64],
            scale_xyz: [scale_xyz[0] as f64, scale_xyz[1] as f64, scale_xyz[2] as f64],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WorldSnapshotHeader {
    pub world_ptr: u64,
    pub persistent_level_ptr: u64,
    pub levels_data_ptr: u64,
    pub level_count: u32,
    pub _pad0: u32,
    pub scene_ptr: u64,
    pub physics_scene_ptr: u64,
    pub net_driver_ptr: u64,
    pub time_seconds: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraSnapshot {
    pub origin: [f64; 3],
    pub projection: [f64; 16],
    pub view: [f64; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LiveSlice<T> {
    pub data: *const T,
    pub len: usize,
}

impl<T> From<&[T]> for LiveSlice<T> {
    #[inline]
    fn from(slice: &[T]) -> Self {
        Self {
            data: slice.as_ptr(),
            len: slice.len(),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StaticMeshInstancePod {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub transform: TransformPod,
    pub bounds_scale: f32,
    pub visibility_id: i32,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: [u8; 6],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SkeletalMeshPod {
    pub component_ptr: u64,
    pub skinned_asset_ptr: u64,
    pub anim_instance_ptr: u64,
    pub transform: TransformPod,
    pub bone_buffer_ptr: u64,
    pub bone_count: u32,
    pub read_buffer_index: u32,
    pub global_anim_rate_scale: f32,
    pub vis_based_anim_tick_opt: u8,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InstancedStaticMeshBatchPod {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub transform: TransformPod,
    pub instance_data_ptr: u64,
    pub instance_count: u32,
    pub custom_data_floats: u32,
    pub custom_data_ptr: u64,
    pub custom_data_len: u32,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: [u8; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LightPod {
    pub component_ptr: u64,
    pub transform: TransformPod,
    pub intensity: f32,
    pub color_bgra: [u8; 4],
    pub color_linear: [f32; 4],
    pub temperature: f32,
    pub attenuation_radius: f32,
    pub inner_cone_angle: f32,
    pub outer_cone_angle: f32,
    pub light_source_angle: f32,
    pub cast_shadows: u8,
    pub use_temperature: u8,
    pub visible: u8,
    pub _pad: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LandscapeTilePod {
    pub component_ptr: u64,
    pub heightmap_texture_ptr: u64,
    pub transform: TransformPod,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub component_size_quads: i32,
    pub subsection_size_quads: i32,
    pub num_subsections: i32,
    pub _pad0: i32,
    pub heightmap_scale_bias: [f64; 4],
    pub weightmap_scale_bias: [f64; 4],
}

/// Byte-exact 192-byte (16-byte size-aligned) mirror of `ark_ue_bridge::host_abi::LiveSceneLightingPod`
/// carrying live scene lighting, sky, atmosphere, fog, cloud, exposure, and water ground truth
/// across the `'ARKH'` ABI-3 boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveSceneLightingPod {
    /// Bitmask of `SCENE_LIGHTING_HAS_*` flags denoting live-extracted scene components.
    pub present_flags: u32,
    /// Directional sun atmosphere index (`0` = primary sun, `1` = moon).
    pub sun_atmosphere_index: i32,
    /// Unit vector pointing toward the active directional sun (`-ComponentToWorld.XAxis`).
    pub sun_dir: [f32; 3],
    /// Effective directional sun intensity.
    pub sun_intensity: f32,
    /// Linear RGB sun color.
    pub sun_color: [f32; 3],
    /// `UDirectionalLightComponent::LightSourceAngle` (degrees).
    pub sun_source_angle_deg: f32,

    /// `USkyLightComponent` effective intensity.
    pub sky_intensity: f32,
    /// `USkyLightComponent` linear RGB sky tint color.
    pub sky_color: [f32; 3],
    /// `USkyLightComponent` lower hemisphere linear RGB color.
    pub sky_lower_hemisphere_color: [f32; 3],
    /// Atmosphere planet bottom radius (km).
    pub atmosphere_bottom_radius_km: f32,
    /// Atmosphere height (km).
    pub atmosphere_height_km: f32,
    /// Rayleigh scattering scale.
    pub rayleigh_scattering_scale: f32,
    /// Mie scattering scale.
    pub mie_scattering_scale: f32,
    /// Mie phase anisotropy `g in [-1, 1]`.
    pub mie_anisotropy: f32,
    /// Sky luminance factor (linear RGB).
    pub sky_luminance_factor: [f32; 3],
    /// Aerial perspective view distance scale.
    pub aerial_perspective_scale: f32,

    /// `UExponentialHeightFogComponent::FogDensity`.
    pub fog_density: f32,
    /// `UExponentialHeightFogComponent::FogHeightFalloff`.
    pub fog_height_falloff: f32,
    /// `UExponentialHeightFogComponent::FogMaxOpacity`.
    pub fog_max_opacity: f32,
    /// `UExponentialHeightFogComponent::StartDistance` (cm).
    pub fog_start_distance: f32,
    /// `UExponentialHeightFogComponent::FogInscatteringColor` (linear RGB).
    pub fog_color: [f32; 3],
    /// Volumetric fog enabled flag (`0 | 1`).
    pub volumetric_fog_enabled: u32,

    /// Volumetric cloud bottom altitude (km).
    pub cloud_bottom_km: f32,
    /// Volumetric cloud layer height (km).
    pub cloud_height_km: f32,
    /// Volumetric cloud tracing max distance (km).
    pub cloud_tracing_max_dist_km: f32,
    /// Volumetric cloud planet radius (km).
    pub cloud_planet_radius_km: f32,

    /// Effective EV100 exposure bias.
    pub exposure_ev100: f32,
    /// Auto exposure min brightness.
    pub exposure_min_brightness: f32,
    /// Auto exposure max brightness.
    pub exposure_max_brightness: f32,
    /// Active post-process volume priority.
    pub post_process_priority: f32,

    /// World-space water surface elevation in cm.
    pub water_level_z: f32,
    /// Post-process bloom intensity.
    pub bloom_intensity: f32,
    /// Filmic tonemapper slope.
    pub film_slope: f32,
    /// Explicit padding to keep struct size a multiple of 16 bytes (192 bytes).
    pub _pad: [u32; 3],
}

impl LiveSceneLightingPod {
    #[inline]
    pub const fn has_flag(&self, flag: u32) -> bool {
        (self.present_flags & flag) != 0
    }
}

#[repr(C)]
pub struct LiveWorldSubmission {
    pub abi_version: u32,
    pub _pad: u32,
    pub world: WorldSnapshotHeader,
    pub camera: CameraSnapshot,
    pub statics: LiveSlice<StaticMeshInstancePod>,
    pub ism: LiveSlice<InstancedStaticMeshBatchPod>,
    pub skeletal: LiveSlice<SkeletalMeshPod>,
    pub lights: LiveSlice<LightPod>,
    pub landscapes: LiveSlice<LandscapeTilePod>,
    pub exe_base: u64,
    pub water_level_z: f64,
    pub has_water_level: u32,
    pub _pad2: u32,
    pub scene_lighting: LiveSceneLightingPod,
}

/// Resolved ASE UE 4.5 PBR material parameter snapshot extracted from a `UMaterialInstance` /
/// `UMaterial` parent chain (`152` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AseMaterialPbrPod {
    pub material_ptr: u64,
    pub parent_material_ptr: u64,
    pub root_material_ptr: u64,
    pub albedo_texture_ptr: u64,
    pub normal_texture_ptr: u64,
    pub orm_texture_ptr: u64,
    pub emissive_texture_ptr: u64,
    pub subsurface_texture_ptr: u64,
    pub base_color_tint: [f32; 4],
    pub emissive_color: [f32; 4],
    pub subsurface_color: [f32; 4],
    pub roughness_scalar: f32,
    pub metallic_scalar: f32,
    pub emissive_intensity: f32,
    pub normal_strength: f32,
    pub opacity_mask_clip_value: f32,
    pub material_domain: u8,
    pub blend_mode: u8,
    pub shading_model: u8,
    pub two_sided: u8,
    pub scalar_param_count: u32,
    pub vector_param_count: u32,
    pub texture_param_count: u32,
    pub param_flags: u32,
}

impl Default for AseMaterialPbrPod {
    fn default() -> Self {
        Self {
            material_ptr: 0,
            parent_material_ptr: 0,
            root_material_ptr: 0,
            albedo_texture_ptr: 0,
            normal_texture_ptr: 0,
            orm_texture_ptr: 0,
            emissive_texture_ptr: 0,
            subsurface_texture_ptr: 0,
            base_color_tint: [1.0, 1.0, 1.0, 1.0],
            emissive_color: [0.0, 0.0, 0.0, 1.0],
            subsurface_color: [0.0, 0.0, 0.0, 1.0],
            roughness_scalar: 0.5,
            metallic_scalar: 0.0,
            emissive_intensity: 0.0,
            normal_strength: 1.0,
            opacity_mask_clip_value: 0.3333,
            material_domain: 0,
            blend_mode: 0,
            shading_model: 1,
            two_sided: 0,
            scalar_param_count: 0,
            vector_param_count: 0,
            texture_param_count: 0,
            param_flags: 0,
        }
    }
}

/// Resident ASE UE 4.5 `UTexture2D` mip descriptor indexing into `LiveWorldParitySubmission::texture_bytes`
/// (`72` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AseTextureMipPod {
    pub texture_ptr: u64,
    pub mip_bulk_data_ptr: u64,
    pub byte_offset: u64,
    pub byte_len: u32,
    pub size_x: u32,
    pub size_y: u32,
    pub mip_size_x: u32,
    pub mip_size_y: u32,
    pub pixel_format: u32,
    pub mip_index: u32,
    pub mip_count: u32,
    pub resident_mips: u32,
    pub bulk_data_flags: u32,
    pub srgb: u8,
    pub compression_settings: u8,
    pub filter: u8,
    pub lod_group: u8,
    pub _pad: u32,
}

/// ASE UE 4.5 landscape tile surface descriptor binding `ULandscapeComponent` + owning
/// `ALandscapeProxy` heightmap, weightmap textures, and layer allocations (`208` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AseLandscapeSurfacePod {
    pub component_ptr: u64,
    pub proxy_ptr: u64,
    pub material_ptr: u64,
    pub heightmap_texture_ptr: u64,
    pub xy_offsetmap_texture_ptr: u64,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub component_size_quads: i32,
    pub subsection_size_quads: i32,
    pub num_subsections: i32,
    pub forced_lod: i32,
    pub weightmap_subsection_offset: f32,
    pub layer_offset: u32,
    pub layer_count: u32,
    pub weightmap_texture_count: u32,
    pub weightmap_texture_ptrs: [u64; 8],
    pub heightmap_scale_bias: [f64; 4],
    pub weightmap_scale_bias: [f64; 4],
}

/// Per-layer weightmap channel allocation extracted from `FWeightmapLayerAllocationInfo` +
/// `ULandscapeLayerInfoObject` (`48` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AseLandscapeLayerPod {
    pub layer_info_ptr: u64,
    pub weightmap_texture_ptr: u64,
    pub layer_name_hash: u64,
    pub debug_color: [f32; 4],
    pub hardness: f32,
    pub texture_index: u8,
    pub texture_channel: u8,
    pub no_weight_blend: u8,
    pub _pad: u8,
}

/// 3x4 column-vector affine skeletal skinning matrix (`48` bytes, matching `LiveBoneMatrix`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AseBoneMatrixPod {
    pub rows: [[f32; 4]; 3],
}

impl Default for AseBoneMatrixPod {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl AseBoneMatrixPod {
    pub const IDENTITY: Self = Self {
        rows: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
    };
}

/// Per-component live skeletal skinning slice into `LiveWorldParitySubmission::skeletal_bones`
/// (`40` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AseSkeletalSkinningPod {
    pub component_ptr: u64,
    pub skeletal_mesh_ptr: u64,
    pub master_pose_component_ptr: u64,
    pub bone_matrix_offset: u32,
    pub bone_matrix_count: u32,
    pub source_kind: u8,
    pub has_inv_bind_matrices: u8,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: u32,
}

/// Extracted UE 4.5 `USkeletalMesh` -> `FSkeletalMeshResource` -> `FStaticLODModel` LOD0 vertex,
/// index, weight, section, and chunk descriptor (`120` bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AseSkeletalLod0Pod {
    pub skeletal_mesh_ptr: u64,
    pub resource_ptr: u64,
    pub lod0_ptr: u64,
    pub vertex_data_ptr: u64,
    pub index_data_ptr: u64,
    pub vertex_stride: u32,
    pub num_vertices: u32,
    pub num_tex_coords: u32,
    pub index_count: u32,
    pub index_stride: u32,
    pub section_count: u32,
    pub chunk_count: u32,
    pub ref_bone_count: u32,
    pub inv_bind_count: u32,
    pub material_count: u32,
    pub active_bone_count: u32,
    pub max_bone_influences: u32,
    pub extra_bone_influences: u8,
    pub full_precision_uvs: u8,
    pub needs_cpu_access: u8,
    pub _pad: u8,
    pub mesh_origin: [f32; 3],
    pub mesh_extension: [f32; 3],
    pub _pad2: u32,
}

/// Zero-copy ASE visual-parity submission bundle: embeds the byte-exact 648-byte ABI-3
/// [`LiveWorldSubmission`] at offset `0` followed by `'ARKP'` v1 slices for UE 4.5 PBR materials,
/// resident texture mips, landscape heightmap/weightmap surfaces & layers, skeletal LOD0 buffers,
/// and live animated skeletal skinning matrices (`784` bytes, 8-byte aligned).
#[repr(C)]
pub struct LiveWorldParitySubmission {
    pub base: LiveWorldSubmission,
    pub parity_magic: u32,
    pub parity_version: u32,
    pub materials: LiveSlice<AseMaterialPbrPod>,
    pub textures: LiveSlice<AseTextureMipPod>,
    pub texture_bytes: LiveSlice<u8>,
    pub landscape_surfaces: LiveSlice<AseLandscapeSurfacePod>,
    pub landscape_layers: LiveSlice<AseLandscapeLayerPod>,
    pub skeletal_skins: LiveSlice<AseSkeletalSkinningPod>,
    pub skeletal_bones: LiveSlice<AseBoneMatrixPod>,
    pub skeletal_lods: LiveSlice<AseSkeletalLod0Pod>,
}

/// Byte-exact parity with `ark_vk_renderer::scene_abi::SceneFrameHeader` (560 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneFrameHeader {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub flags: u32,
    pub frame_index: u64,
    pub timestamp_sec: f64,
    pub delta_time_sec: f32,
    pub exposure: f32,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub point_light_count: u32,
    pub terrain_chunk_count: u32,
    pub camera_pos_near: [f32; 4],
    pub camera_forward_far: [f32; 4],
    pub view_matrix: [[f32; 4]; 4],
    pub proj_matrix: [[f32; 4]; 4],
    pub view_proj_matrix: [[f32; 4]; 4],
    pub prev_view_proj_matrix: [[f32; 4]; 4],
    pub sun_view_proj_matrix: [[f32; 4]; 4],
    pub sun_direction: [f32; 4],
    pub sun_color_intensity: [f32; 4],
    pub sky_zenith_color: [f32; 4],
    pub sky_horizon_color: [f32; 4],
    pub fog_params: [f32; 4],
    pub fog_color: [f32; 4],
    pub water_params: [f32; 4],
    pub gravity_zero_g: [f32; 4],
    pub jitter_prev_jitter: [f32; 4],
}

impl SceneFrameHeader {
    pub fn from_ase_camera(camera: &CameraSnapshot, time_seconds: f64, width: u32, height: u32) -> Self {
        let to_mat4 = |m: &[f64; 16]| -> [[f32; 4]; 4] {
            [
                [m[0] as f32, m[1] as f32, m[2] as f32, m[3] as f32],
                [m[4] as f32, m[5] as f32, m[6] as f32, m[7] as f32],
                [m[8] as f32, m[9] as f32, m[10] as f32, m[11] as f32],
                [m[12] as f32, m[13] as f32, m[14] as f32, m[15] as f32],
            ]
        };
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let view = to_mat4(&camera.view);
        let proj = to_mat4(&camera.projection);
        let mut vp = [[0.0f32; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                vp[c][r] = proj[0][r] * view[c][0]
                    + proj[1][r] * view[c][1]
                    + proj[2][r] * view[c][2]
                    + proj[3][r] * view[c][3];
            }
        }
        let w = width.max(1);
        let h = height.max(1);
        Self {
            magic: SCENE_ABI_MAGIC,
            abi_version: SCENE_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            flags: (1 << 0) | (1 << 1) | (1 << 2),
            frame_index: 0,
            timestamp_sec: time_seconds,
            delta_time_sec: 1.0 / 120.0,
            exposure: 1.0,
            viewport_width: w,
            viewport_height: h,
            render_width: w,
            render_height: h,
            point_light_count: 0,
            terrain_chunk_count: 0,
            camera_pos_near: [
                camera.origin[0] as f32,
                camera.origin[1] as f32,
                camera.origin[2] as f32,
                10.0,
            ],
            camera_forward_far: [view[0][2], view[1][2], view[2][2], 200_000.0],
            view_matrix: view,
            proj_matrix: proj,
            view_proj_matrix: vp,
            prev_view_proj_matrix: vp,
            sun_view_proj_matrix: identity,
            sun_direction: [0.45, 0.72, 0.52, 0.0093],
            sun_color_intensity: [1.0, 0.94, 0.84, 3.2],
            sky_zenith_color: [0.10, 0.30, 0.74, 2.0],
            sky_horizon_color: [0.64, 0.80, 0.96, 1.0],
            fog_params: [0.0032, 0.04, 18.0, 0.78],
            fog_color: [0.62, 0.76, 0.90, 0.72],
            water_params: [-1.5, 0.18, 0.65, 0.4],
            gravity_zero_g: [0.0, 0.0, -980.0, 0.0],
            jitter_prev_jitter: [0.0; 4],
        }
    }

    /// Applies live-extracted ABI-3 [`LiveSceneLightingPod`] values onto this standalone
    /// [`SceneFrameHeader`] so both `LiveIngress` and `StandaloneGpu` receive live sun/sky/fog truth.
    pub fn apply_scene_lighting(&mut self, lighting: &LiveSceneLightingPod) {
        if lighting.has_flag(SCENE_LIGHTING_HAS_SUN) {
            let angular_rad = if lighting.sun_source_angle_deg.is_finite() && lighting.sun_source_angle_deg > 0.0 {
                lighting.sun_source_angle_deg.to_radians()
            } else {
                self.sun_direction[3]
            };
            self.sun_direction = [
                lighting.sun_dir[0],
                lighting.sun_dir[1],
                lighting.sun_dir[2],
                angular_rad,
            ];
            self.sun_color_intensity = [
                lighting.sun_color[0],
                lighting.sun_color[1],
                lighting.sun_color[2],
                lighting.sun_intensity,
            ];
        }
        if lighting.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT) {
            self.sky_horizon_color = [
                lighting.sky_color[0],
                lighting.sky_color[1],
                lighting.sky_color[2],
                lighting.sky_intensity,
            ];
            self.sky_zenith_color = [
                lighting.sky_color[0] * 0.35,
                lighting.sky_color[1] * 0.55,
                lighting.sky_color[2] * 0.85,
                lighting.sky_intensity.max(0.01),
            ];
        }
        if lighting.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG) {
            self.fog_params = [
                lighting.fog_density,
                lighting.fog_height_falloff,
                lighting.fog_start_distance,
                lighting.fog_max_opacity,
            ];
            self.fog_color = [
                lighting.fog_color[0],
                lighting.fog_color[1],
                lighting.fog_color[2],
                self.fog_color[3],
            ];
        }
        if lighting.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS) && lighting.exposure_ev100.is_finite() {
            self.exposure = 2.0_f32.powf(lighting.exposure_ev100.clamp(-8.0, 8.0));
        }
        if lighting.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && lighting.water_level_z.is_finite() {
            self.water_params[0] = lighting.water_level_z;
        }
    }
}

/// Byte-exact parity with `ark_vk_renderer::scene_abi::SlateCompositeDesc` (56 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlateCompositeDesc {
    pub shared_handle_raw: u64,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub blend_mode: u32,
    pub scissor_rect: [u32; 4],
    pub ui_opacity: f32,
    pub hdr_paper_white_nits: f32,
    pub flags: u32,
    pub reserved: u32,
}

/// Byte-exact parity with `ark_renderer_host::cabi::ArkWorldSubmissionC` (832 bytes)
/// used when `ark_renderer_host.dll` operates in `mode = 0` (`HostState::Standalone`) for ASE.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkWorldSubmissionC {
    pub abi_version: u32,
    pub _pad0: u32,
    pub world_header: WorldSnapshotHeader,
    pub frame_header: SceneFrameHeader,
    pub camera_origin_lwc: [f64; 3],
    pub static_instances: *const StaticMeshInstancePod,
    pub static_instance_count: u32,
    pub _pad1: u32,
    pub static_mesh_handles: *const u32,
    pub static_material_handles: *const u32,
    pub static_half_extents: *const [f32; 3],
    pub skeletal_instances: *const SkeletalMeshPod,
    pub skeletal_instance_count: u32,
    pub skeletal_mesh_handle: u32,
    pub skeletal_material_handles: *const u32,
    pub skeletal_half_extents: [f32; 3],
    pub delta_time_sec: f32,
    pub lights: *const LightPod,
    pub light_count: u32,
    pub use_anim_time_override: u32,
    pub anim_time_override: f32,
    pub has_slate_desc: u32,
    pub slate_desc: SlateCompositeDesc,
    pub slate_rgba: *const u8,
    pub slate_rgba_len: u32,
    pub _pad2: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSessionMode {
    LiveIngress,
    StandaloneGpu {
        max_statics: usize,
        max_skeletal: usize,
        max_lights: usize,
    },
}

impl HostSessionMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::LiveIngress => "live_ingress",
            Self::StandaloneGpu { .. } => "standalone_gpu",
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostTelemetry {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub frame_index: u64,
    pub active_subsystem_mask: u32,
    pub avx2_fma_active: u32,
    pub gpu_enabled: u32,
    pub gpu_discrete: u32,
    pub input_static_instances: u32,
    pub visible_static_instances: u32,
    pub bvh_visible_actors: u32,
    pub input_skeletal_instances: u32,
    pub visible_skeletal_instances: u32,
    pub evaluated_skeletal_instances: u32,
    pub skipped_hidden_skeletal: u32,
    pub woke_instant_skeletal: u32,
    pub evaluated_bones: u32,
    pub active_lights: u32,
    pub indirect_draws: u32,
    pub verified_bridge_hooks: u32,
    pub extract_us: f64,
    pub avx2_cull_and_bvh_us: f64,
    pub avx2_bones_us: f64,
    pub packet_build_us: f64,
    pub cpu_prep_total_us: f64,
    pub gpu_render_ms: f64,
    pub total_frame_ms: f64,
    pub equivalent_fps: f64,
    pub pixel_hash_fnv1a: u64,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub input_ism_batches: u32,
    pub input_ism_instances: u32,
    pub upload_ms: f64,
    pub cached_meshes: u32,
    pub cached_textures: u32,
    pub landscape_components: u32,
    pub drawn_landscape_components: u32,
    pub total_input_instances: u32,
    pub total_drawn_instances: u32,
    pub vt_textures_decoded: u32,
    pub skinned_skeletal_draws: u32,
}

// ---------------------------------------------------------------------------
// 2. Dynamic loader for `ark_renderer_host.dll` (fail-closed ABI 3 handshake)
// ---------------------------------------------------------------------------

pub type FnAbiVersion = unsafe extern "C" fn() -> u32;
pub type FnCreate = unsafe extern "C" fn(*const ArkHostConfigC, *mut *mut ArkHostHandle) -> i32;
pub type FnSubmitWorld = unsafe extern "C" fn(*mut ArkHostHandle, *const c_void) -> i32;
pub type FnRenderFrame = unsafe extern "C" fn(*mut ArkHostHandle, *mut HostTelemetry) -> i32;
pub type FnToggleSubsystem = unsafe extern "C" fn(*mut ArkHostHandle, u8, u8) -> i32;
pub type FnGetTelemetry = unsafe extern "C" fn(*const ArkHostHandle, *mut HostTelemetry) -> i32;
pub type FnDestroy = unsafe extern "C" fn(*mut ArkHostHandle) -> i32;
pub type FnDumpParityAudit = unsafe extern "C" fn(*mut ArkHostHandle, *const u8, usize) -> i32;
pub type FnSubmitAseParity = unsafe extern "C" fn(*mut ArkHostHandle, *const LiveWorldParitySubmission) -> i32;

/// Function-pointer dispatch table for `ark_renderer_host.dll`.
#[derive(Clone, Copy)]
pub struct HostVtable {
    pub abi_version: FnAbiVersion,
    pub create: FnCreate,
    pub submit_world: FnSubmitWorld,
    pub render_frame: FnRenderFrame,
    pub toggle_subsystem: FnToggleSubsystem,
    pub get_telemetry: FnGetTelemetry,
    pub destroy: FnDestroy,
    /// Optional ABI-3 parity audit exporter (`ark_host_dump_parity_audit`).
    pub dump_parity_audit: Option<FnDumpParityAudit>,
    /// Optional ASE UE 4.5 visual-parity stream ingress (`ark_host_submit_ase_parity`).
    pub submit_ase_parity: Option<FnSubmitAseParity>,
}

/// Explicit capability summary negotiated from a loaded `ark_renderer_host.dll`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseHostCapabilities {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub session_mode: HostSessionMode,
    pub has_ase_parity_export: bool,
    pub expected_parity_magic: u32,
    pub expected_parity_version: u32,
    pub has_parity_audit_export: bool,
}

/// Non-silent `'ARKP'` capability/contract error surfaced instead of silently downgrading to
/// legacy `ark_host_submit_world`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArkpCapabilityError {
    /// Loaded `ark_renderer_host.dll` does not export `ark_host_submit_ase_parity`.
    MissingExport {
        symbol: &'static str,
        expected_magic: u32,
        expected_version: u32,
    },
    /// Base `'ARKH'` submission header version mismatch.
    BaseAbiMismatch {
        expected: u32,
        found: u32,
    },
    /// `'ARKP'` extension magic/version mismatch.
    HeaderMismatch {
        expected_magic: u32,
        found_magic: u32,
        expected_version: u32,
        found_version: u32,
    },
    /// Host DLL rejected the `'ARKP'` submission with a non-zero C-ABI status code.
    HostRejected {
        status: i32,
    },
}

impl fmt::Display for ArkpCapabilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingExport {
                symbol,
                expected_magic,
                expected_version,
            } => write!(
                f,
                "ARKP capability mismatch: ark_renderer_host.dll missing required export `{symbol}` (expected magic={expected_magic:#010x} v{expected_version}); refusing silent downgrade"
            ),
            Self::BaseAbiMismatch { expected, found } => write!(
                f,
                "ARKP capability mismatch: base LiveWorldSubmission ABI version mismatch (expected {expected}, found {found})"
            ),
            Self::HeaderMismatch {
                expected_magic,
                found_magic,
                expected_version,
                found_version,
            } => write!(
                f,
                "ARKP capability mismatch: header mismatch (expected magic={expected_magic:#010x} v{expected_version}, found magic={found_magic:#010x} v{found_version})"
            ),
            Self::HostRejected { status } => write!(
                f,
                "ARKP capability mismatch: ark_host_submit_ase_parity rejected payload with status {status}"
            ),
        }
    }
}

impl std::error::Error for ArkpCapabilityError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostLoadError {
    DllNotFound(PathBuf),
    LoadFailed { path: PathBuf, os_error: u32 },
    MissingSymbol(&'static str),
    AbiMismatch { expected: u32, found: u32 },
    CreateFailed(i32),
}

impl fmt::Display for HostLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DllNotFound(p) => write!(f, "ark_renderer_host.dll not found at {}", p.display()),
            Self::LoadFailed { path, os_error } => {
                write!(f, "LoadLibraryW({}) failed (win32 error {os_error})", path.display())
            }
            Self::MissingSymbol(sym) => write!(f, "ark_renderer_host.dll missing required export {sym}"),
            Self::AbiMismatch { expected, found } => {
                write!(f, "ark_renderer_host.dll ABI mismatch: expected {expected}, found {found}")
            }
            Self::CreateFailed(rc) => write!(f, "ark_host_create failed with status {rc}"),
        }
    }
}

/// Owns a dynamically loaded `ark_renderer_host.dll` module (`LoadLibraryW`).
/// Once a live session has been created (`pin_resident`), the module stays mapped for process
/// lifetime after `ark_host_destroy` so global Rayon/Vulkan worker threads inside the cdylib
/// never execute unmapped code pages during process teardown (`0xC0000005`).
pub struct HostLibrary {
    module: HMODULE,
    vtable: HostVtable,
    path: PathBuf,
    keep_resident: bool,
}

// SAFETY: `HMODULE` and C-ABI function pointers are immutable process-wide handles.
unsafe impl Send for HostLibrary {}
unsafe impl Sync for HostLibrary {}

impl HostLibrary {
    /// Dynamically loads `ark_renderer_host.dll`, resolves all 7 C-ABI exports, and enforces
    /// `ark_host_abi_version() == HOST_ABI_VERSION` (fail-closed).
    pub fn load(path: &Path) -> Result<Self, HostLoadError> {
        if !path.is_file() {
            return Err(HostLoadError::DllNotFound(path.to_path_buf()));
        }
        let wide_path = crate::ue::wide(&path.to_string_lossy());
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(HostLoadError::LoadFailed {
                path: path.to_path_buf(),
                os_error: err,
            });
        }
        let vtable = match unsafe { Self::resolve_exports(module) } {
            Ok(vt) => vt,
            Err(e) => {
                unsafe { FreeLibrary(module) };
                return Err(e);
            }
        };
        let found = unsafe { (vtable.abi_version)() };
        if found != HOST_ABI_VERSION {
            unsafe { FreeLibrary(module) };
            return Err(HostLoadError::AbiMismatch {
                expected: HOST_ABI_VERSION,
                found,
            });
        }
        Ok(Self {
            module,
            vtable,
            path: path.to_path_buf(),
            keep_resident: false,
        })
    }

    unsafe fn resolve_exports(module: HMODULE) -> Result<HostVtable, HostLoadError> {
        unsafe fn proc_addr(module: HMODULE, name: &'static CStr, label: &'static str) -> Result<usize, HostLoadError> {
            let p = unsafe { GetProcAddress(module, name.as_ptr().cast::<u8>()) };
            match p {
                Some(f) => Ok(f as usize),
                None => Err(HostLoadError::MissingSymbol(label)),
            }
        }
        unsafe {
            Ok(HostVtable {
                abi_version: core::mem::transmute::<usize, FnAbiVersion>(proc_addr(
                    module,
                    c"ark_host_abi_version",
                    "ark_host_abi_version",
                )?),
                create: core::mem::transmute::<usize, FnCreate>(proc_addr(
                    module,
                    c"ark_host_create",
                    "ark_host_create",
                )?),
                submit_world: core::mem::transmute::<usize, FnSubmitWorld>(proc_addr(
                    module,
                    c"ark_host_submit_world",
                    "ark_host_submit_world",
                )?),
                render_frame: core::mem::transmute::<usize, FnRenderFrame>(proc_addr(
                    module,
                    c"ark_host_render_frame",
                    "ark_host_render_frame",
                )?),
                toggle_subsystem: core::mem::transmute::<usize, FnToggleSubsystem>(proc_addr(
                    module,
                    c"ark_host_toggle_subsystem",
                    "ark_host_toggle_subsystem",
                )?),
                get_telemetry: core::mem::transmute::<usize, FnGetTelemetry>(proc_addr(
                    module,
                    c"ark_host_get_telemetry",
                    "ark_host_get_telemetry",
                )?),
                destroy: core::mem::transmute::<usize, FnDestroy>(proc_addr(
                    module,
                    c"ark_host_destroy",
                    "ark_host_destroy",
                )?),
                dump_parity_audit: GetProcAddress(module, c"ark_host_dump_parity_audit".as_ptr().cast::<u8>())
                    .map(|f| core::mem::transmute::<usize, FnDumpParityAudit>(f as usize)),
                submit_ase_parity: GetProcAddress(module, c"ark_host_submit_ase_parity".as_ptr().cast::<u8>())
                    .map(|f| core::mem::transmute::<usize, FnSubmitAseParity>(f as usize)),
            })
        }
    }

    #[inline]
    pub fn vtable(&self) -> HostVtable {
        self.vtable
    }

    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[inline]
    pub fn pin_resident(&mut self) {
        self.keep_resident = true;
    }
}

impl Drop for HostLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            if !self.keep_resident {
                unsafe { FreeLibrary(self.module) };
            }
            self.module = core::ptr::null_mut();
        }
    }
}

/// Live C-ABI session backed either by a dynamically loaded [`HostLibrary`] or an injected
/// [`HostVtable`] (for deterministic offline unit tests).
pub struct HostSession {
    _library: Option<HostLibrary>,
    vtable: HostVtable,
    handle: *mut ArkHostHandle,
    mode: HostSessionMode,
}

// SAFETY: `HostSession` is always synchronized behind a `Mutex` when shared across threads.
unsafe impl Send for HostSession {}

impl HostSession {
    /// Creates a session from a verified [`HostVtable`] with an explicit ABI-2 handshake check.
    pub fn from_vtable(
        vtable: HostVtable,
        mut library: Option<HostLibrary>,
        config: ArkHostConfigC,
    ) -> Result<Self, HostLoadError> {
        let found = unsafe { (vtable.abi_version)() };
        if found != HOST_ABI_VERSION {
            return Err(HostLoadError::AbiMismatch {
                expected: HOST_ABI_VERSION,
                found,
            });
        }
        let mut handle: *mut ArkHostHandle = core::ptr::null_mut();
        let rc = unsafe { (vtable.create)(&config, &mut handle) };
        if rc != ARK_HOST_OK || handle.is_null() {
            return Err(HostLoadError::CreateFailed(rc));
        }
        if let Some(ref mut lib) = library {
            lib.pin_resident();
        }
        let mode = if config.mode == HOST_LIVE_INGRESS {
            HostSessionMode::LiveIngress
        } else {
            HostSessionMode::StandaloneGpu {
                max_statics: if config.max_static_instances > 0 {
                    config.max_static_instances as usize
                } else {
                    32_768
                },
                max_skeletal: if config.max_skeletal_instances > 0 {
                    config.max_skeletal_instances as usize
                } else {
                    1_024
                },
                max_lights: if config.max_lights > 0 {
                    config.max_lights as usize
                } else {
                    256
                },
            }
        };
        Ok(Self {
            _library: library,
            vtable,
            handle,
            mode,
        })
    }

    /// Negotiates ASE host mode on a verified [`HostVtable`]: attempts `HOST_LIVE_INGRESS` (`mode = 1`)
    /// first, and if `ark_host_create` returns `HOST_ERR_PRESENT_UNAVAILABLE` (`-6`) (e.g. a host DLL
    /// whose live-ingress reader is currently ASA UE 5.8-only), cleanly falls back to `mode = 0`
    /// (`EngineFlavor::AseUe45 = 2`, full Vulkan GPU backend via `ArkWorldSubmissionC`).
    pub fn from_vtable_ase_negotiated(
        vtable: HostVtable,
        mut library: Option<HostLibrary>,
        width: u32,
        height: u32,
        enable_gpu: bool,
        subsystem_mask: u32,
    ) -> Result<(Self, bool), HostLoadError> {
        let found = unsafe { (vtable.abi_version)() };
        if found != HOST_ABI_VERSION {
            return Err(HostLoadError::AbiMismatch {
                expected: HOST_ABI_VERSION,
                found,
            });
        }
        let live_cfg = ArkHostConfigC::new_ase_live(width, height, enable_gpu, subsystem_mask);
        let mut handle: *mut ArkHostHandle = core::ptr::null_mut();
        let rc = unsafe { (vtable.create)(&live_cfg, &mut handle) };
        if rc == ARK_HOST_OK && !handle.is_null() {
            if let Some(ref mut lib) = library {
                lib.pin_resident();
            }
            return Ok((
                Self {
                    _library: library,
                    vtable,
                    handle,
                    mode: HostSessionMode::LiveIngress,
                },
                false,
            ));
        }
        if rc != HOST_ERR_PRESENT_UNAVAILABLE {
            return Err(HostLoadError::CreateFailed(rc));
        }
        let standalone_cfg = ArkHostConfigC::new_ase_standalone(
            width,
            height,
            enable_gpu,
            subsystem_mask,
            DEFAULT_STANDALONE_MAX_STATICS,
            DEFAULT_STANDALONE_MAX_SKELETAL,
            DEFAULT_STANDALONE_BONES_PER_SKELETON,
            DEFAULT_STANDALONE_MAX_LIGHTS,
        );
        let sess = Self::from_vtable(vtable, library, standalone_cfg)?;
        Ok((sess, true))
    }

    /// Loads `ark_renderer_host.dll` from `path` and creates an ASE (`EngineFlavor::AseUe45 = 2`) session.
    pub fn load_and_create(path: &Path, config: ArkHostConfigC) -> Result<Self, HostLoadError> {
        let lib = HostLibrary::load(path)?;
        let vt = lib.vtable();
        Self::from_vtable(vt, Some(lib), config)
    }

    /// Loads `ark_renderer_host.dll` and negotiates ASE `HOST_LIVE_INGRESS` with automatic fallback
    /// to `EngineFlavor::AseUe45` `StandaloneGpu` (`mode = 0`) when live ingress returns `-6`.
    pub fn load_and_create_ase_negotiated(
        path: &Path,
        width: u32,
        height: u32,
        enable_gpu: bool,
        subsystem_mask: u32,
    ) -> Result<(Self, bool), HostLoadError> {
        let lib = HostLibrary::load(path)?;
        let vt = lib.vtable();
        Self::from_vtable_ase_negotiated(vt, Some(lib), width, height, enable_gpu, subsystem_mask)
    }

    #[inline]
    pub const fn mode(&self) -> HostSessionMode {
        self.mode
    }

    pub fn submit_live_world(&mut self, submission: &LiveWorldSubmission) -> i32 {
        unsafe { (self.vtable.submit_world)(self.handle, core::ptr::from_ref(submission).cast()) }
    }

    pub fn submit_standalone_world(&mut self, submission: &ArkWorldSubmissionC) -> i32 {
        unsafe { (self.vtable.submit_world)(self.handle, core::ptr::from_ref(submission).cast()) }
    }

    /// Submits a live extracted ASE world in whichever mode was negotiated (`LiveIngress` or `StandaloneGpu`).
    pub fn submit_ase_world(&mut self, submission: &LiveWorldSubmission, width: u32, height: u32) -> i32 {
        match self.mode {
            HostSessionMode::LiveIngress => self.submit_live_world(submission),
            HostSessionMode::StandaloneGpu {
                max_statics,
                max_skeletal,
                max_lights,
            } => {
                let static_count = submission.statics.len.min(max_statics) as u32;
                let skel_count = submission.skeletal.len.min(max_skeletal) as u32;
                let light_count = submission.lights.len.min(max_lights) as u32;
                let mut frame_header = SceneFrameHeader::from_ase_camera(
                    &submission.camera,
                    submission.world.time_seconds,
                    width,
                    height,
                );
                frame_header.apply_scene_lighting(&submission.scene_lighting);
                let sub_c = ArkWorldSubmissionC {
                    abi_version: HOST_ABI_VERSION,
                    _pad0: 0,
                    world_header: submission.world,
                    frame_header,
                    camera_origin_lwc: submission.camera.origin,
                    static_instances: if static_count > 0 {
                        submission.statics.data
                    } else {
                        core::ptr::null()
                    },
                    static_instance_count: static_count,
                    _pad1: 0,
                    static_mesh_handles: core::ptr::null(),
                    static_material_handles: core::ptr::null(),
                    static_half_extents: core::ptr::null(),
                    skeletal_instances: if skel_count > 0 {
                        submission.skeletal.data
                    } else {
                        core::ptr::null()
                    },
                    skeletal_instance_count: skel_count,
                    skeletal_mesh_handle: 0,
                    skeletal_material_handles: core::ptr::null(),
                    skeletal_half_extents: [1.0, 1.0, 1.0],
                    delta_time_sec: 1.0 / 120.0,
                    lights: if light_count > 0 {
                        submission.lights.data
                    } else {
                        core::ptr::null()
                    },
                    light_count,
                    use_anim_time_override: 0,
                    anim_time_override: 0.0,
                    has_slate_desc: 0,
                    slate_desc: SlateCompositeDesc::default(),
                    slate_rgba: core::ptr::null(),
                    slate_rgba_len: 0,
                    _pad2: 0,
                };
                self.submit_standalone_world(&sub_c)
            }
        }
    }

    pub fn render_frame(&mut self) -> (i32, HostTelemetry) {
        let mut tel = HostTelemetry::default();
        let rc = unsafe { (self.vtable.render_frame)(self.handle, &mut tel) };
        (rc, tel)
    }

    pub fn toggle_subsystem(&mut self, id: SubsystemId, enabled: bool) -> i32 {
        unsafe { (self.vtable.toggle_subsystem)(self.handle, id as u8, u8::from(enabled)) }
    }

    pub fn telemetry(&self) -> (i32, HostTelemetry) {
        let mut tel = HostTelemetry::default();
        let rc = unsafe { (self.vtable.get_telemetry)(self.handle, &mut tel) };
        (rc, tel)
    }

    #[inline]
    pub const fn has_parity_audit_export(&self) -> bool {
        self.vtable.dump_parity_audit.is_some()
    }

    #[inline]
    pub const fn has_ase_parity_export(&self) -> bool {
        self.vtable.submit_ase_parity.is_some()
    }

    /// Returns the explicit capability profile negotiated for this host session.
    #[inline]
    pub const fn capabilities(&self) -> AseHostCapabilities {
        AseHostCapabilities {
            abi_version: HOST_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            session_mode: self.mode,
            has_ase_parity_export: self.vtable.submit_ase_parity.is_some(),
            expected_parity_magic: ASE_PARITY_MAGIC,
            expected_parity_version: ASE_PARITY_VERSION,
            has_parity_audit_export: self.vtable.dump_parity_audit.is_some(),
        }
    }

    /// Verifies that the loaded host exports `'ARKP'` (`ark_host_submit_ase_parity`) rather than
    /// silently downgrading to legacy `ark_host_submit_world`.
    pub fn require_ase_parity_capability(&self) -> Result<(), ArkpCapabilityError> {
        if self.vtable.submit_ase_parity.is_none() {
            return Err(ArkpCapabilityError::MissingExport {
                symbol: "ark_host_submit_ase_parity",
                expected_magic: ASE_PARITY_MAGIC,
                expected_version: ASE_PARITY_VERSION,
            });
        }
        Ok(())
    }

    /// Invokes ASE `'ARKP'` v1 stream ingress (`ark_host_submit_ase_parity`) with strict capability
    /// and header validation. Never silently downgrades when the export is missing or rejected.
    pub fn submit_ase_parity(&mut self, parity: &LiveWorldParitySubmission) -> Result<(), ArkpCapabilityError> {
        let f = self.vtable.submit_ase_parity.ok_or(ArkpCapabilityError::MissingExport {
            symbol: "ark_host_submit_ase_parity",
            expected_magic: ASE_PARITY_MAGIC,
            expected_version: ASE_PARITY_VERSION,
        })?;
        if parity.base.abi_version != HOST_ABI_VERSION {
            return Err(ArkpCapabilityError::BaseAbiMismatch {
                expected: HOST_ABI_VERSION,
                found: parity.base.abi_version,
            });
        }
        if parity.parity_magic != ASE_PARITY_MAGIC || parity.parity_version != ASE_PARITY_VERSION {
            return Err(ArkpCapabilityError::HeaderMismatch {
                expected_magic: ASE_PARITY_MAGIC,
                found_magic: parity.parity_magic,
                expected_version: ASE_PARITY_VERSION,
                found_version: parity.parity_version,
            });
        }
        let rc = unsafe { f(self.handle, core::ptr::from_ref(parity)) };
        if rc != ARK_HOST_OK {
            return Err(ArkpCapabilityError::HostRejected { status: rc });
        }
        Ok(())
    }

    /// Invokes optional ABI-3 `ark_host_dump_parity_audit` if exported by `ark_renderer_host.dll`.
    /// Returns `None` when the loaded host does not export `ark_host_dump_parity_audit`.
    pub fn dump_parity_audit(&mut self, out_path: Option<&Path>) -> Option<i32> {
        let f = self.vtable.dump_parity_audit?;
        let rc = match out_path {
            Some(p) => {
                let s = p.to_string_lossy();
                unsafe { f(self.handle, s.as_ptr(), s.len()) }
            }
            None => unsafe { f(self.handle, core::ptr::null(), 0) },
        };
        Some(rc)
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.vtable.destroy)(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// 3. `'ARKI'` Swapchain Interop C-ABI 1 wire contract (`ark-swapchain-interop`)
// ---------------------------------------------------------------------------

/// FourCC magic `'ARKI'` for `ark-swapchain-interop` C-ABI handshakes.
pub const INTEROP_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKI");
/// Monotonic C-ABI version matching `ark_swapchain_interop::INTEROP_ABI_VERSION`.
pub const INTEROP_ABI_VERSION: u32 = 1;

/// C-ABI status codes matching `ark_swapchain_interop::cabi::ARK_INTEROP_*`.
pub const ARK_INTEROP_OK: i32 = 0;
pub const ARK_INTEROP_ERR_NULL_PTR: i32 = -1;
pub const ARK_INTEROP_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_INTEROP_ERR_INVALID_ARG: i32 = -3;
pub const ARK_INTEROP_ERR_LUID_MISMATCH: i32 = -4;
pub const ARK_INTEROP_ERR_STALE_EPOCH: i32 = -5;
pub const ARK_INTEROP_ERR_DEVICE_REMOVED: i32 = -6;
pub const ARK_INTEROP_ERR_PANIC: i32 = -99;

/// `PresentOutcome` codes passed into `ark_interop_complete_present`.
pub const ARK_PRESENT_OUTCOME_OK: i32 = 0;
pub const ARK_PRESENT_OUTCOME_IMPORT_FAILED: i32 = -1;
pub const ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR: i32 = -2;
pub const ARK_PRESENT_OUTCOME_DEVICE_REMOVED: i32 = -3;

/// DXGI format constants matching `ark_swapchain_interop::dxgi_format`.
pub mod dxgi_format {
    pub const UNKNOWN: u32 = 0;
    pub const R16G16B16A16_FLOAT: u32 = 10;
    pub const R10G10B10A2_UNORM: u32 = 24;
    pub const R8G8B8A8_UNORM: u32 = 28;
    pub const R8G8B8A8_UNORM_SRGB: u32 = 29;
    pub const B8G8R8A8_UNORM: u32 = 87;
    pub const B8G8R8A8_UNORM_SRGB: u32 = 91;
}

/// 64-bit Windows adapter LUID (`LUID { LowPart: u32, HighPart: i32 }`) in canonical
/// little-endian 8-byte form matching `VkPhysicalDeviceIDProperties::deviceLUID` and
/// `ark_swapchain_interop::AdapterLuid`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AdapterLuid(pub [u8; 8]);

impl AdapterLuid {
    pub const ZERO: Self = Self([0; 8]);

    #[inline]
    pub const fn from_parts(low_part: u32, high_part: i32) -> Self {
        let lo = low_part.to_le_bytes();
        let hi = high_part.to_le_bytes();
        Self([lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]])
    }

    #[inline]
    pub const fn from_u64(raw: u64) -> Self {
        Self(raw.to_le_bytes())
    }

    #[inline]
    pub const fn to_parts(self) -> (u32, i32) {
        let lo = u32::from_le_bytes([self.0[0], self.0[1], self.0[2], self.0[3]]);
        let hi = i32::from_le_bytes([self.0[4], self.0[5], self.0[6], self.0[7]]);
        (lo, hi)
    }

    #[inline]
    pub const fn to_u64(self) -> u64 {
        u64::from_le_bytes(self.0)
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.to_u64() == 0
    }

    #[inline]
    pub const fn matches_strict(self, other: Self) -> bool {
        !self.is_zero() && !other.is_zero() && self.to_u64() == other.to_u64()
    }
}

impl fmt::Display for AdapterLuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (lo, hi) = self.to_parts();
        write!(f, "LUID({hi:#010x}:{lo:#010x})")
    }
}

/// Supported pixel formats for shared Slate overlays and swapchain backbuffers.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteropFormat {
    R8G8B8A8Unorm = dxgi_format::R8G8B8A8_UNORM,
    R8G8B8A8UnormSrgb = dxgi_format::R8G8B8A8_UNORM_SRGB,
    B8G8R8A8Unorm = dxgi_format::B8G8R8A8_UNORM,
    B8G8R8A8UnormSrgb = dxgi_format::B8G8R8A8_UNORM_SRGB,
    R10G10B10A2Unorm = dxgi_format::R10G10B10A2_UNORM,
    R16G16B16A16Float = dxgi_format::R16G16B16A16_FLOAT,
}

impl InteropFormat {
    #[inline]
    pub const fn from_dxgi(raw: u32) -> Option<Self> {
        match raw {
            dxgi_format::R8G8B8A8_UNORM => Some(Self::R8G8B8A8Unorm),
            dxgi_format::R8G8B8A8_UNORM_SRGB => Some(Self::R8G8B8A8UnormSrgb),
            dxgi_format::B8G8R8A8_UNORM => Some(Self::B8G8R8A8Unorm),
            dxgi_format::B8G8R8A8_UNORM_SRGB => Some(Self::B8G8R8A8UnormSrgb),
            dxgi_format::R10G10B10A2_UNORM => Some(Self::R10G10B10A2Unorm),
            dxgi_format::R16G16B16A16_FLOAT => Some(Self::R16G16B16A16Float),
            _ => None,
        }
    }

    /// Maps UE 4.5 `EPixelFormat` (`FD3D11Viewport::PixelFormat`) to a matching `InteropFormat`.
    #[inline]
    pub const fn from_ue45_pixel_format(epf: u32) -> Option<Self> {
        match epf {
            2 => Some(Self::B8G8R8A8Unorm),     // PF_B8G8R8A8
            10 => Some(Self::R16G16B16A16Float), // PF_FloatRGBA
            18 => Some(Self::R10G10B10A2Unorm),  // PF_A2B10G10R10
            37 => Some(Self::R8G8B8A8Unorm),     // PF_R8G8B8A8
            _ => None,
        }
    }

    #[inline]
    pub const fn as_dxgi(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::R16G16B16A16Float => 8,
            Self::R8G8B8A8Unorm
            | Self::R8G8B8A8UnormSrgb
            | Self::B8G8R8A8Unorm
            | Self::B8G8R8A8UnormSrgb
            | Self::R10G10B10A2Unorm => 4,
        }
    }
}

/// Originating Win32 NT handle type matching `ark_swapchain_interop::SharedHandleKind`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SharedHandleKind {
    D3d12Resource = 1,
    D3d11Texture = 2,
    D3d12Fence = 3,
}

/// Exact 56-byte binary-compatible mirror of `ark_swapchain_interop::SlateCompositeHandoff`
/// and `ark_vk_renderer::scene_abi::SlateCompositeDesc`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlateCompositeHandoff {
    pub shared_handle_raw: u64,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub blend_mode: u32,
    pub scissor_rect: [u32; 4],
    pub ui_opacity: f32,
    pub hdr_paper_white_nits: f32,
    pub flags: u32,
    pub reserved: u32,
}

impl SlateCompositeHandoff {
    pub const FLAG_ACTIVE: u32 = 1 << 0;
    pub const FLAG_D3D12_RESOURCE: u32 = 1 << 1;
    pub const FLAG_D3D11_KEYED_MUTEX: u32 = 1 << 2;

    pub const fn full_screen(
        width: u32,
        height: u32,
        format: InteropFormat,
        shared_handle_raw: u64,
        flags: u32,
    ) -> Self {
        Self {
            shared_handle_raw,
            width,
            height,
            dxgi_format: format.as_dxgi(),
            blend_mode: 0,
            scissor_rect: [0, 0, width, height],
            ui_opacity: 1.0,
            hdr_paper_white_nits: 200.0,
            flags: Self::FLAG_ACTIVE | flags,
            reserved: 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 16_384
            && self.height <= 16_384
            && InteropFormat::from_dxgi(self.dxgi_format).is_some()
            && self.shared_handle_raw != 0
            && self.ui_opacity.is_finite()
            && (0.0..=1.0).contains(&self.ui_opacity)
    }
}

/// Configuration struct matching `ark_swapchain_interop::cabi::ArkInteropConfigC` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkInteropConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub initial_mode: u32,
    pub d3d_adapter_luid: u64,
    pub vk_adapter_luid: u64,
}

impl ArkInteropConfigC {
    pub const fn new_ase_d3d11(
        width: u32,
        height: u32,
        buffer_count: u32,
        dxgi_format: u32,
    ) -> Self {
        Self {
            magic: INTEROP_ABI_MAGIC,
            abi_version: INTEROP_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            width,
            height,
            buffer_count,
            dxgi_format,
            initial_mode: 0,
            d3d_adapter_luid: 0,
            vk_adapter_luid: 0,
        }
    }
}

/// Present decision struct matching `ark_swapchain_interop::cabi::ArkPresentDecisionC` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkPresentDecisionC {
    pub action: u32,
    pub fallback_reason: u32,
    pub backbuffer_index: u32,
    pub skip_renderer_cleanup_armed: u32,
    pub resize_epoch: u64,
}

/// Telemetry struct matching `ark_swapchain_interop::cabi::ArkInteropStatsC` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkInteropStatsC {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub active_mode: u32,
    pub desired_mode: u32,
    pub last_fallback_reason: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub flags: u32,
    pub resize_epoch: u64,
    pub total_presents: u64,
    pub stock_bypasses: u64,
    pub shadow_frames: u64,
    pub cutover_frames: u64,
    pub fallback_events: u64,
    pub skip_cleanup_acks: u64,
}

impl ArkInteropStatsC {
    pub const FLAG_LUID_VERIFIED: u32 = 1 << 0;
    pub const FLAG_DEVICE_REMOVED: u32 = 1 << 1;
    pub const FLAG_RESIZE_IN_PROGRESS: u32 = 1 << 2;
    pub const FLAG_SKIP_CLEANUP_PENDING: u32 = 1 << 3;
}

/// Opaque interop handle owned across the `ark_swapchain_interop.dll` C-ABI boundary.
#[repr(C)]
pub struct ArkInteropHandle {
    _private: [u8; 0],
}

pub type FnInteropAbiVersion = unsafe extern "C" fn() -> u32;
pub type FnInteropCreate = unsafe extern "C" fn(*const ArkInteropConfigC, *mut *mut ArkInteropHandle) -> i32;
pub type FnInteropDestroy = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropVerifyLuid = unsafe extern "C" fn(*mut ArkInteropHandle, u64, u64) -> i32;
pub type FnInteropSetMode = unsafe extern "C" fn(*mut ArkInteropHandle, u32) -> i32;
pub type FnInteropGetMode = unsafe extern "C" fn(*const ArkInteropHandle) -> u32;
pub type FnInteropBeginPresent = unsafe extern "C" fn(*mut ArkInteropHandle, u32, *mut ArkPresentDecisionC) -> i32;
pub type FnInteropCompletePresent = unsafe extern "C" fn(*mut ArkInteropHandle, i32) -> i32;
pub type FnInteropBeginResize =
    unsafe extern "C" fn(*mut ArkInteropHandle, u32, u32, u32, u32, *mut u64) -> i32;
pub type FnInteropCompleteResize = unsafe extern "C" fn(*mut ArkInteropHandle, u64, u32, u32) -> i32;
pub type FnInteropSetSlateHandoff = unsafe extern "C" fn(*mut ArkInteropHandle, *const SlateCompositeHandoff) -> i32;
pub type FnInteropGetSlateHandoff = unsafe extern "C" fn(*const ArkInteropHandle, *mut SlateCompositeHandoff) -> i32;
pub type FnInteropTryArmSkipCleanup = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropAckSkipCleanup = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropReportDeviceRemoved = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropGetStats = unsafe extern "C" fn(*const ArkInteropHandle, *mut ArkInteropStatsC) -> i32;

/// Complete 16-symbol C-ABI vtable for `ark_swapchain_interop.dll` (`'ARKI'`).
#[derive(Clone, Copy)]
pub struct InteropVtable {
    pub abi_version: FnInteropAbiVersion,
    pub create: FnInteropCreate,
    pub destroy: FnInteropDestroy,
    pub verify_luid: FnInteropVerifyLuid,
    pub set_mode: FnInteropSetMode,
    pub get_mode: FnInteropGetMode,
    pub begin_present: FnInteropBeginPresent,
    pub complete_present: FnInteropCompletePresent,
    pub begin_resize: FnInteropBeginResize,
    pub complete_resize: FnInteropCompleteResize,
    pub set_slate_handoff: FnInteropSetSlateHandoff,
    pub get_slate_handoff: FnInteropGetSlateHandoff,
    pub try_arm_skip_cleanup: FnInteropTryArmSkipCleanup,
    pub ack_skip_cleanup: FnInteropAckSkipCleanup,
    pub report_device_removed: FnInteropReportDeviceRemoved,
    pub get_stats: FnInteropGetStats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteropLoadError {
    DllNotFound(PathBuf),
    LoadFailed { path: PathBuf, os_error: u32 },
    MissingSymbol(&'static str),
    AbiMismatch { expected: u32, found: u32 },
    CreateFailed(i32),
}

impl fmt::Display for InteropLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DllNotFound(p) => write!(f, "ark_swapchain_interop.dll not found at {}", p.display()),
            Self::LoadFailed { path, os_error } => {
                write!(f, "LoadLibraryW({}) failed (win32 error {os_error})", path.display())
            }
            Self::MissingSymbol(sym) => write!(f, "ark_swapchain_interop.dll missing required export {sym}"),
            Self::AbiMismatch { expected, found } => {
                write!(f, "ark_swapchain_interop.dll ABI mismatch: expected {expected}, found {found}")
            }
            Self::CreateFailed(rc) => write!(f, "ark_interop_create failed with status {rc}"),
        }
    }
}

/// Owns a dynamically loaded `ark_swapchain_interop.dll` module (`LoadLibraryW`).
pub struct InteropLibrary {
    module: HMODULE,
    vtable: InteropVtable,
    path: PathBuf,
    keep_resident: bool,
}

unsafe impl Send for InteropLibrary {}
unsafe impl Sync for InteropLibrary {}

impl InteropLibrary {
    pub fn load(path: &Path) -> Result<Self, InteropLoadError> {
        if !path.is_file() {
            return Err(InteropLoadError::DllNotFound(path.to_path_buf()));
        }
        let wide_path = crate::ue::wide(&path.to_string_lossy());
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(InteropLoadError::LoadFailed {
                path: path.to_path_buf(),
                os_error: err,
            });
        }
        let vtable = match unsafe { Self::resolve_exports(module) } {
            Ok(vt) => vt,
            Err(e) => {
                unsafe { FreeLibrary(module) };
                return Err(e);
            }
        };
        let found = unsafe { (vtable.abi_version)() };
        if found != INTEROP_ABI_VERSION {
            unsafe { FreeLibrary(module) };
            return Err(InteropLoadError::AbiMismatch {
                expected: INTEROP_ABI_VERSION,
                found,
            });
        }
        Ok(Self {
            module,
            vtable,
            path: path.to_path_buf(),
            keep_resident: false,
        })
    }

    unsafe fn resolve_exports(module: HMODULE) -> Result<InteropVtable, InteropLoadError> {
        unsafe fn proc_addr(module: HMODULE, name: &'static CStr, label: &'static str) -> Result<usize, InteropLoadError> {
            let p = unsafe { GetProcAddress(module, name.as_ptr().cast::<u8>()) };
            match p {
                Some(f) => Ok(f as usize),
                None => Err(InteropLoadError::MissingSymbol(label)),
            }
        }
        unsafe {
            Ok(InteropVtable {
                abi_version: core::mem::transmute::<usize, FnInteropAbiVersion>(proc_addr(
                    module,
                    c"ark_interop_abi_version",
                    "ark_interop_abi_version",
                )?),
                create: core::mem::transmute::<usize, FnInteropCreate>(proc_addr(
                    module,
                    c"ark_interop_create",
                    "ark_interop_create",
                )?),
                destroy: core::mem::transmute::<usize, FnInteropDestroy>(proc_addr(
                    module,
                    c"ark_interop_destroy",
                    "ark_interop_destroy",
                )?),
                verify_luid: core::mem::transmute::<usize, FnInteropVerifyLuid>(proc_addr(
                    module,
                    c"ark_interop_verify_luid",
                    "ark_interop_verify_luid",
                )?),
                set_mode: core::mem::transmute::<usize, FnInteropSetMode>(proc_addr(
                    module,
                    c"ark_interop_set_mode",
                    "ark_interop_set_mode",
                )?),
                get_mode: core::mem::transmute::<usize, FnInteropGetMode>(proc_addr(
                    module,
                    c"ark_interop_get_mode",
                    "ark_interop_get_mode",
                )?),
                begin_present: core::mem::transmute::<usize, FnInteropBeginPresent>(proc_addr(
                    module,
                    c"ark_interop_begin_present",
                    "ark_interop_begin_present",
                )?),
                complete_present: core::mem::transmute::<usize, FnInteropCompletePresent>(proc_addr(
                    module,
                    c"ark_interop_complete_present",
                    "ark_interop_complete_present",
                )?),
                begin_resize: core::mem::transmute::<usize, FnInteropBeginResize>(proc_addr(
                    module,
                    c"ark_interop_begin_resize",
                    "ark_interop_begin_resize",
                )?),
                complete_resize: core::mem::transmute::<usize, FnInteropCompleteResize>(proc_addr(
                    module,
                    c"ark_interop_complete_resize",
                    "ark_interop_complete_resize",
                )?),
                set_slate_handoff: core::mem::transmute::<usize, FnInteropSetSlateHandoff>(proc_addr(
                    module,
                    c"ark_interop_set_slate_handoff",
                    "ark_interop_set_slate_handoff",
                )?),
                get_slate_handoff: core::mem::transmute::<usize, FnInteropGetSlateHandoff>(proc_addr(
                    module,
                    c"ark_interop_get_slate_handoff",
                    "ark_interop_get_slate_handoff",
                )?),
                try_arm_skip_cleanup: core::mem::transmute::<usize, FnInteropTryArmSkipCleanup>(proc_addr(
                    module,
                    c"ark_interop_try_arm_skip_cleanup",
                    "ark_interop_try_arm_skip_cleanup",
                )?),
                ack_skip_cleanup: core::mem::transmute::<usize, FnInteropAckSkipCleanup>(proc_addr(
                    module,
                    c"ark_interop_ack_skip_cleanup",
                    "ark_interop_ack_skip_cleanup",
                )?),
                report_device_removed: core::mem::transmute::<usize, FnInteropReportDeviceRemoved>(proc_addr(
                    module,
                    c"ark_interop_report_device_removed",
                    "ark_interop_report_device_removed",
                )?),
                get_stats: core::mem::transmute::<usize, FnInteropGetStats>(proc_addr(
                    module,
                    c"ark_interop_get_stats",
                    "ark_interop_get_stats",
                )?),
            })
        }
    }

    #[inline]
    pub fn vtable(&self) -> InteropVtable {
        self.vtable
    }

    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[inline]
    pub fn pin_resident(&mut self) {
        self.keep_resident = true;
    }
}

impl Drop for InteropLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            if !self.keep_resident {
                unsafe { FreeLibrary(self.module) };
            }
            self.module = core::ptr::null_mut();
        }
    }
}

/// Live C-ABI session wrapping `ark_swapchain_interop.dll` (`'ARKI'`).
pub struct InteropSession {
    _library: Option<InteropLibrary>,
    vtable: InteropVtable,
    handle: *mut ArkInteropHandle,
}

unsafe impl Send for InteropSession {}

impl InteropSession {
    pub fn from_vtable(
        vtable: InteropVtable,
        mut library: Option<InteropLibrary>,
        config: ArkInteropConfigC,
    ) -> Result<Self, InteropLoadError> {
        let found = unsafe { (vtable.abi_version)() };
        if found != INTEROP_ABI_VERSION {
            return Err(InteropLoadError::AbiMismatch {
                expected: INTEROP_ABI_VERSION,
                found,
            });
        }
        let mut handle: *mut ArkInteropHandle = core::ptr::null_mut();
        let rc = unsafe { (vtable.create)(&config, &mut handle) };
        if rc != ARK_INTEROP_OK || handle.is_null() {
            return Err(InteropLoadError::CreateFailed(rc));
        }
        if let Some(ref mut lib) = library {
            lib.pin_resident();
        }
        Ok(Self {
            _library: library,
            vtable,
            handle,
        })
    }

    pub fn load_and_create(path: &Path, config: ArkInteropConfigC) -> Result<Self, InteropLoadError> {
        let lib = InteropLibrary::load(path)?;
        let vt = lib.vtable();
        Self::from_vtable(vt, Some(lib), config)
    }

    pub fn verify_luid(&mut self, d3d_luid: AdapterLuid, vk_luid: AdapterLuid) -> i32 {
        unsafe { (self.vtable.verify_luid)(self.handle, d3d_luid.to_u64(), vk_luid.to_u64()) }
    }

    pub fn set_mode(&mut self, mode: u32) -> i32 {
        unsafe { (self.vtable.set_mode)(self.handle, mode) }
    }

    pub fn get_mode(&self) -> u32 {
        unsafe { (self.vtable.get_mode)(self.handle) }
    }

    pub fn begin_present(&mut self, backbuffer_index: u32) -> (i32, ArkPresentDecisionC) {
        let mut dec = ArkPresentDecisionC::default();
        let rc = unsafe { (self.vtable.begin_present)(self.handle, backbuffer_index, &mut dec) };
        (rc, dec)
    }

    pub fn complete_present(&mut self, outcome_code: i32) -> i32 {
        unsafe { (self.vtable.complete_present)(self.handle, outcome_code) }
    }

    pub fn begin_resize(
        &mut self,
        width: u32,
        height: u32,
        buffer_count: u32,
        dxgi_format: u32,
    ) -> (i32, u64) {
        let mut epoch = 0u64;
        let rc = unsafe {
            (self.vtable.begin_resize)(self.handle, width, height, buffer_count, dxgi_format, &mut epoch)
        };
        (rc, epoch)
    }

    pub fn complete_resize(&mut self, epoch: u64, succeeded: bool, luid_ok: bool) -> i32 {
        unsafe { (self.vtable.complete_resize)(self.handle, epoch, u32::from(succeeded), u32::from(luid_ok)) }
    }

    pub fn set_slate_handoff(&mut self, desc: &SlateCompositeHandoff) -> i32 {
        unsafe { (self.vtable.set_slate_handoff)(self.handle, desc) }
    }

    pub fn get_slate_handoff(&self) -> (i32, SlateCompositeHandoff) {
        let mut desc = SlateCompositeHandoff::default();
        let rc = unsafe { (self.vtable.get_slate_handoff)(self.handle, &mut desc) };
        (rc, desc)
    }

    pub fn try_arm_skip_cleanup(&mut self) -> i32 {
        unsafe { (self.vtable.try_arm_skip_cleanup)(self.handle) }
    }

    pub fn ack_skip_cleanup(&mut self) -> i32 {
        unsafe { (self.vtable.ack_skip_cleanup)(self.handle) }
    }

    pub fn report_device_removed(&mut self) -> i32 {
        unsafe { (self.vtable.report_device_removed)(self.handle) }
    }

    pub fn stats(&self) -> (i32, ArkInteropStatsC) {
        let mut st = ArkInteropStatsC::default();
        let rc = unsafe { (self.vtable.get_stats)(self.handle, &mut st) };
        (rc, st)
    }
}

impl Drop for InteropSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.vtable.destroy)(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

    #[test]
    fn abi_struct_sizes_alignments_and_field_offsets_match_asa_host_byte_for_byte() {
        assert_eq!(HOST_ABI_MAGIC, u32::from_le_bytes(*b"ARKH"));
        assert_eq!(HOST_ABI_VERSION, 3);
        assert_eq!(HOST_LIVE_INGRESS, 1);
        assert_eq!(EngineFlavor::AsaUe58 as u32, 1);
        assert_eq!(EngineFlavor::AseUe45 as u32, 2);

        assert_eq!((size_of::<ArkHostConfigC>(), align_of::<ArkHostConfigC>()), (48, 4));
        assert_eq!(offset_of!(ArkHostConfigC, magic), 0);
        assert_eq!(offset_of!(ArkHostConfigC, abi_version), 4);
        assert_eq!(offset_of!(ArkHostConfigC, engine_flavor), 8);
        assert_eq!(offset_of!(ArkHostConfigC, width), 12);
        assert_eq!(offset_of!(ArkHostConfigC, height), 16);
        assert_eq!(offset_of!(ArkHostConfigC, enable_gpu), 36);
        assert_eq!(offset_of!(ArkHostConfigC, initial_subsystem_mask), 40);
        assert_eq!(offset_of!(ArkHostConfigC, mode), 44);

        assert_eq!((size_of::<TransformPod>(), align_of::<TransformPod>()), (80, 8));
        assert_eq!(offset_of!(TransformPod, rotation_xyzw), 0);
        assert_eq!(offset_of!(TransformPod, translation_xyz), 32);
        assert_eq!(offset_of!(TransformPod, scale_xyz), 56);

        assert_eq!((size_of::<WorldSnapshotHeader>(), align_of::<WorldSnapshotHeader>()), (64, 8));
        assert_eq!(offset_of!(WorldSnapshotHeader, world_ptr), 0);
        assert_eq!(offset_of!(WorldSnapshotHeader, persistent_level_ptr), 8);
        assert_eq!(offset_of!(WorldSnapshotHeader, levels_data_ptr), 16);
        assert_eq!(offset_of!(WorldSnapshotHeader, level_count), 24);
        assert_eq!(offset_of!(WorldSnapshotHeader, scene_ptr), 32);
        assert_eq!(offset_of!(WorldSnapshotHeader, physics_scene_ptr), 40);
        assert_eq!(offset_of!(WorldSnapshotHeader, net_driver_ptr), 48);
        assert_eq!(offset_of!(WorldSnapshotHeader, time_seconds), 56);

        assert_eq!((size_of::<CameraSnapshot>(), align_of::<CameraSnapshot>()), (280, 8));
        assert_eq!(offset_of!(CameraSnapshot, origin), 0);
        assert_eq!(offset_of!(CameraSnapshot, projection), 24);
        assert_eq!(offset_of!(CameraSnapshot, view), 152);

        assert_eq!((size_of::<LiveSlice<u8>>(), align_of::<LiveSlice<u8>>()), (16, 8));
        assert_eq!(offset_of!(LiveSlice<u8>, data), 0);
        assert_eq!(offset_of!(LiveSlice<u8>, len), 8);

        assert_eq!((size_of::<StaticMeshInstancePod>(), align_of::<StaticMeshInstancePod>()), (112, 8));
        assert_eq!(offset_of!(StaticMeshInstancePod, component_ptr), 0);
        assert_eq!(offset_of!(StaticMeshInstancePod, static_mesh_ptr), 8);
        assert_eq!(offset_of!(StaticMeshInstancePod, transform), 16);
        assert_eq!(offset_of!(StaticMeshInstancePod, bounds_scale), 96);
        assert_eq!(offset_of!(StaticMeshInstancePod, visibility_id), 100);
        assert_eq!(offset_of!(StaticMeshInstancePod, visible), 104);
        assert_eq!(offset_of!(StaticMeshInstancePod, hidden_in_game), 105);

        assert_eq!((size_of::<SkeletalMeshPod>(), align_of::<SkeletalMeshPod>()), (128, 8));
        assert_eq!(offset_of!(SkeletalMeshPod, component_ptr), 0);
        assert_eq!(offset_of!(SkeletalMeshPod, skinned_asset_ptr), 8);
        assert_eq!(offset_of!(SkeletalMeshPod, anim_instance_ptr), 16);
        assert_eq!(offset_of!(SkeletalMeshPod, transform), 24);
        assert_eq!(offset_of!(SkeletalMeshPod, bone_buffer_ptr), 104);
        assert_eq!(offset_of!(SkeletalMeshPod, bone_count), 112);
        assert_eq!(offset_of!(SkeletalMeshPod, read_buffer_index), 116);
        assert_eq!(offset_of!(SkeletalMeshPod, global_anim_rate_scale), 120);
        assert_eq!(offset_of!(SkeletalMeshPod, vis_based_anim_tick_opt), 124);
        assert_eq!(offset_of!(SkeletalMeshPod, visible), 125);
        assert_eq!(offset_of!(SkeletalMeshPod, hidden_in_game), 126);

        assert_eq!(
            (size_of::<InstancedStaticMeshBatchPod>(), align_of::<InstancedStaticMeshBatchPod>()),
            (128, 8)
        );
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, component_ptr), 0);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, static_mesh_ptr), 8);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, transform), 16);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, instance_data_ptr), 96);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, instance_count), 104);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_floats), 108);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_ptr), 112);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_len), 120);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, visible), 124);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, hidden_in_game), 125);

        assert_eq!((size_of::<LightPod>(), align_of::<LightPod>()), (136, 8));
        assert_eq!(offset_of!(LightPod, component_ptr), 0);
        assert_eq!(offset_of!(LightPod, transform), 8);
        assert_eq!(offset_of!(LightPod, intensity), 88);
        assert_eq!(offset_of!(LightPod, color_bgra), 92);
        assert_eq!(offset_of!(LightPod, color_linear), 96);
        assert_eq!(offset_of!(LightPod, temperature), 112);
        assert_eq!(offset_of!(LightPod, attenuation_radius), 116);
        assert_eq!(offset_of!(LightPod, inner_cone_angle), 120);
        assert_eq!(offset_of!(LightPod, outer_cone_angle), 124);
        assert_eq!(offset_of!(LightPod, light_source_angle), 128);
        assert_eq!(offset_of!(LightPod, cast_shadows), 132);
        assert_eq!(offset_of!(LightPod, use_temperature), 133);
        assert_eq!(offset_of!(LightPod, visible), 134);

        assert_eq!((size_of::<LandscapeTilePod>(), align_of::<LandscapeTilePod>()), (184, 8));
        assert_eq!(offset_of!(LandscapeTilePod, component_ptr), 0);
        assert_eq!(offset_of!(LandscapeTilePod, heightmap_texture_ptr), 8);
        assert_eq!(offset_of!(LandscapeTilePod, transform), 16);
        assert_eq!(offset_of!(LandscapeTilePod, section_base_x), 96);
        assert_eq!(offset_of!(LandscapeTilePod, section_base_y), 100);
        assert_eq!(offset_of!(LandscapeTilePod, component_size_quads), 104);
        assert_eq!(offset_of!(LandscapeTilePod, subsection_size_quads), 108);
        assert_eq!(offset_of!(LandscapeTilePod, num_subsections), 112);
        assert_eq!(offset_of!(LandscapeTilePod, heightmap_scale_bias), 120);
        assert_eq!(offset_of!(LandscapeTilePod, weightmap_scale_bias), 152);

        // LiveSceneLightingPod (192 B, align 4, size multiple of 16 B) — byte-exact parity with ASA ABI 3
        assert_eq!((size_of::<LiveSceneLightingPod>(), align_of::<LiveSceneLightingPod>()), (192, 4));
        assert_eq!(size_of::<LiveSceneLightingPod>() % 16, 0);
        assert_eq!(offset_of!(LiveSceneLightingPod, present_flags), 0);
        assert_eq!(offset_of!(LiveSceneLightingPod, sun_atmosphere_index), 4);
        assert_eq!(offset_of!(LiveSceneLightingPod, sun_dir), 8);
        assert_eq!(offset_of!(LiveSceneLightingPod, sun_intensity), 20);
        assert_eq!(offset_of!(LiveSceneLightingPod, sun_color), 24);
        assert_eq!(offset_of!(LiveSceneLightingPod, sun_source_angle_deg), 36);
        assert_eq!(offset_of!(LiveSceneLightingPod, sky_intensity), 40);
        assert_eq!(offset_of!(LiveSceneLightingPod, sky_color), 44);
        assert_eq!(offset_of!(LiveSceneLightingPod, sky_lower_hemisphere_color), 56);
        assert_eq!(offset_of!(LiveSceneLightingPod, atmosphere_bottom_radius_km), 68);
        assert_eq!(offset_of!(LiveSceneLightingPod, atmosphere_height_km), 72);
        assert_eq!(offset_of!(LiveSceneLightingPod, rayleigh_scattering_scale), 76);
        assert_eq!(offset_of!(LiveSceneLightingPod, mie_scattering_scale), 80);
        assert_eq!(offset_of!(LiveSceneLightingPod, mie_anisotropy), 84);
        assert_eq!(offset_of!(LiveSceneLightingPod, sky_luminance_factor), 88);
        assert_eq!(offset_of!(LiveSceneLightingPod, aerial_perspective_scale), 100);
        assert_eq!(offset_of!(LiveSceneLightingPod, fog_density), 104);
        assert_eq!(offset_of!(LiveSceneLightingPod, fog_height_falloff), 108);
        assert_eq!(offset_of!(LiveSceneLightingPod, fog_max_opacity), 112);
        assert_eq!(offset_of!(LiveSceneLightingPod, fog_start_distance), 116);
        assert_eq!(offset_of!(LiveSceneLightingPod, fog_color), 120);
        assert_eq!(offset_of!(LiveSceneLightingPod, volumetric_fog_enabled), 132);
        assert_eq!(offset_of!(LiveSceneLightingPod, cloud_bottom_km), 136);
        assert_eq!(offset_of!(LiveSceneLightingPod, cloud_height_km), 140);
        assert_eq!(offset_of!(LiveSceneLightingPod, cloud_tracing_max_dist_km), 144);
        assert_eq!(offset_of!(LiveSceneLightingPod, cloud_planet_radius_km), 148);
        assert_eq!(offset_of!(LiveSceneLightingPod, exposure_ev100), 152);
        assert_eq!(offset_of!(LiveSceneLightingPod, exposure_min_brightness), 156);
        assert_eq!(offset_of!(LiveSceneLightingPod, exposure_max_brightness), 160);
        assert_eq!(offset_of!(LiveSceneLightingPod, post_process_priority), 164);
        assert_eq!(offset_of!(LiveSceneLightingPod, water_level_z), 168);
        assert_eq!(offset_of!(LiveSceneLightingPod, bloom_intensity), 172);
        assert_eq!(offset_of!(LiveSceneLightingPod, film_slope), 176);
        assert_eq!(offset_of!(LiveSceneLightingPod, _pad), 180);

        assert_eq!((size_of::<LiveWorldSubmission>(), align_of::<LiveWorldSubmission>()), (648, 8));
        assert_eq!(offset_of!(LiveWorldSubmission, abi_version), 0);
        assert_eq!(offset_of!(LiveWorldSubmission, world), 8);
        assert_eq!(offset_of!(LiveWorldSubmission, camera), 72);
        assert_eq!(offset_of!(LiveWorldSubmission, statics), 352);
        assert_eq!(offset_of!(LiveWorldSubmission, ism), 368);
        assert_eq!(offset_of!(LiveWorldSubmission, skeletal), 384);
        assert_eq!(offset_of!(LiveWorldSubmission, lights), 400);
        assert_eq!(offset_of!(LiveWorldSubmission, landscapes), 416);
        assert_eq!(offset_of!(LiveWorldSubmission, exe_base), 432);
        assert_eq!(offset_of!(LiveWorldSubmission, water_level_z), 440);
        assert_eq!(offset_of!(LiveWorldSubmission, has_water_level), 448);
        assert_eq!(offset_of!(LiveWorldSubmission, _pad2), 452);
        assert_eq!(offset_of!(LiveWorldSubmission, scene_lighting), 456);

        // ASE UE 4.5 visual-parity extension PODs & LiveWorldParitySubmission
        assert_eq!(ASE_PARITY_MAGIC, u32::from_le_bytes(*b"ARKP"));
        assert_eq!(ASE_PARITY_VERSION, 1);
        assert_eq!((size_of::<AseMaterialPbrPod>(), align_of::<AseMaterialPbrPod>()), (152, 8));
        assert_eq!(offset_of!(AseMaterialPbrPod, material_ptr), 0);
        assert_eq!(offset_of!(AseMaterialPbrPod, albedo_texture_ptr), 24);
        assert_eq!(offset_of!(AseMaterialPbrPod, base_color_tint), 64);
        assert_eq!(offset_of!(AseMaterialPbrPod, param_flags), 148);

        assert_eq!((size_of::<AseTextureMipPod>(), align_of::<AseTextureMipPod>()), (72, 8));
        assert_eq!(offset_of!(AseTextureMipPod, texture_ptr), 0);
        assert_eq!(offset_of!(AseTextureMipPod, byte_offset), 16);
        assert_eq!(offset_of!(AseTextureMipPod, byte_len), 24);
        assert_eq!(offset_of!(AseTextureMipPod, srgb), 64);

        assert_eq!((size_of::<AseLandscapeSurfacePod>(), align_of::<AseLandscapeSurfacePod>()), (208, 8));
        assert_eq!(offset_of!(AseLandscapeSurfacePod, component_ptr), 0);
        assert_eq!(offset_of!(AseLandscapeSurfacePod, heightmap_texture_ptr), 24);
        assert_eq!(offset_of!(AseLandscapeSurfacePod, weightmap_texture_ptrs), 80);
        assert_eq!(offset_of!(AseLandscapeSurfacePod, heightmap_scale_bias), 144);
        assert_eq!(offset_of!(AseLandscapeSurfacePod, weightmap_scale_bias), 176);

        assert_eq!((size_of::<AseLandscapeLayerPod>(), align_of::<AseLandscapeLayerPod>()), (48, 8));
        assert_eq!(offset_of!(AseLandscapeLayerPod, layer_info_ptr), 0);
        assert_eq!(offset_of!(AseLandscapeLayerPod, debug_color), 24);
        assert_eq!(offset_of!(AseLandscapeLayerPod, texture_channel), 45);

        assert_eq!((size_of::<AseBoneMatrixPod>(), align_of::<AseBoneMatrixPod>()), (48, 4));
        assert_eq!((size_of::<AseSkeletalSkinningPod>(), align_of::<AseSkeletalSkinningPod>()), (40, 8));
        assert_eq!(offset_of!(AseSkeletalSkinningPod, bone_matrix_offset), 24);
        assert_eq!(offset_of!(AseSkeletalSkinningPod, source_kind), 32);

        assert_eq!((size_of::<AseSkeletalLod0Pod>(), align_of::<AseSkeletalLod0Pod>()), (120, 8));
        assert_eq!(offset_of!(AseSkeletalLod0Pod, skeletal_mesh_ptr), 0);
        assert_eq!(offset_of!(AseSkeletalLod0Pod, vertex_data_ptr), 24);
        assert_eq!(offset_of!(AseSkeletalLod0Pod, index_data_ptr), 32);
        assert_eq!(offset_of!(AseSkeletalLod0Pod, mesh_origin), 92);

        assert_eq!((size_of::<LiveWorldParitySubmission>(), align_of::<LiveWorldParitySubmission>()), (784, 8));
        assert_eq!(offset_of!(LiveWorldParitySubmission, base), 0);
        assert_eq!(offset_of!(LiveWorldParitySubmission, parity_magic), 648);
        assert_eq!(offset_of!(LiveWorldParitySubmission, parity_version), 652);
        assert_eq!(offset_of!(LiveWorldParitySubmission, materials), 656);
        assert_eq!(offset_of!(LiveWorldParitySubmission, textures), 672);
        assert_eq!(offset_of!(LiveWorldParitySubmission, texture_bytes), 688);
        assert_eq!(offset_of!(LiveWorldParitySubmission, landscape_surfaces), 704);
        assert_eq!(offset_of!(LiveWorldParitySubmission, landscape_layers), 720);
        assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_skins), 736);
        assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_bones), 752);
        assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_lods), 768);

        assert_eq!((size_of::<HostTelemetry>(), align_of::<HostTelemetry>()), (208, 8));
        assert_eq!(offset_of!(HostTelemetry, abi_version), 0);
        assert_eq!(offset_of!(HostTelemetry, engine_flavor), 4);
        assert_eq!(offset_of!(HostTelemetry, frame_index), 8);
        assert_eq!(offset_of!(HostTelemetry, active_subsystem_mask), 16);
        assert_eq!(offset_of!(HostTelemetry, verified_bridge_hooks), 76);
        assert_eq!(offset_of!(HostTelemetry, extract_us), 80);
        assert_eq!(offset_of!(HostTelemetry, pixel_hash_fnv1a), 144);
        assert_eq!(offset_of!(HostTelemetry, viewport_width), 152);
        assert_eq!(offset_of!(HostTelemetry, input_ism_batches), 160);
        assert_eq!(offset_of!(HostTelemetry, upload_ms), 168);
        assert_eq!(offset_of!(HostTelemetry, cached_meshes), 176);
        assert_eq!(offset_of!(HostTelemetry, total_drawn_instances), 196);
        assert_eq!(offset_of!(HostTelemetry, vt_textures_decoded), 200);
        assert_eq!(offset_of!(HostTelemetry, skinned_skeletal_draws), 204);

        assert_eq!((size_of::<SceneFrameHeader>(), align_of::<SceneFrameHeader>()), (560, 8));
        assert_eq!(offset_of!(SceneFrameHeader, magic), 0);
        assert_eq!(offset_of!(SceneFrameHeader, frame_index), 16);
        assert_eq!(offset_of!(SceneFrameHeader, camera_pos_near), 64);
        assert_eq!(offset_of!(SceneFrameHeader, view_matrix), 96);
        assert_eq!(offset_of!(SceneFrameHeader, sun_direction), 416);

        assert_eq!((size_of::<SlateCompositeDesc>(), align_of::<SlateCompositeDesc>()), (56, 8));
        assert_eq!(offset_of!(SlateCompositeDesc, shared_handle_raw), 0);
        assert_eq!(offset_of!(SlateCompositeDesc, scissor_rect), 24);
        assert_eq!(offset_of!(SlateCompositeDesc, reserved), 52);

        assert_eq!((size_of::<ArkWorldSubmissionC>(), align_of::<ArkWorldSubmissionC>()), (832, 8));
        assert_eq!(offset_of!(ArkWorldSubmissionC, abi_version), 0);
        assert_eq!(offset_of!(ArkWorldSubmissionC, _pad0), 4);
        assert_eq!(offset_of!(ArkWorldSubmissionC, world_header), 8);
        assert_eq!(offset_of!(ArkWorldSubmissionC, frame_header), 72);
        assert_eq!(offset_of!(ArkWorldSubmissionC, camera_origin_lwc), 632);
        assert_eq!(offset_of!(ArkWorldSubmissionC, static_instances), 656);
        assert_eq!(offset_of!(ArkWorldSubmissionC, static_instance_count), 664);
        assert_eq!(offset_of!(ArkWorldSubmissionC, _pad1), 668);
        assert_eq!(offset_of!(ArkWorldSubmissionC, static_mesh_handles), 672);
        assert_eq!(offset_of!(ArkWorldSubmissionC, static_material_handles), 680);
        assert_eq!(offset_of!(ArkWorldSubmissionC, static_half_extents), 688);
        assert_eq!(offset_of!(ArkWorldSubmissionC, skeletal_instances), 696);
        assert_eq!(offset_of!(ArkWorldSubmissionC, skeletal_instance_count), 704);
        assert_eq!(offset_of!(ArkWorldSubmissionC, skeletal_mesh_handle), 708);
        assert_eq!(offset_of!(ArkWorldSubmissionC, skeletal_material_handles), 712);
        assert_eq!(offset_of!(ArkWorldSubmissionC, skeletal_half_extents), 720);
        assert_eq!(offset_of!(ArkWorldSubmissionC, delta_time_sec), 732);
        assert_eq!(offset_of!(ArkWorldSubmissionC, lights), 736);
        assert_eq!(offset_of!(ArkWorldSubmissionC, light_count), 744);
        assert_eq!(offset_of!(ArkWorldSubmissionC, use_anim_time_override), 748);
        assert_eq!(offset_of!(ArkWorldSubmissionC, anim_time_override), 752);
        assert_eq!(offset_of!(ArkWorldSubmissionC, has_slate_desc), 756);
        assert_eq!(offset_of!(ArkWorldSubmissionC, slate_desc), 760);
        assert_eq!(offset_of!(ArkWorldSubmissionC, slate_rgba), 816);
        assert_eq!(offset_of!(ArkWorldSubmissionC, slate_rgba_len), 824);
        assert_eq!(offset_of!(ArkWorldSubmissionC, _pad2), 828);
    }

    #[test]
    fn arki_swapchain_interop_wire_contract_matches_asa_crate_byte_for_byte() {
        assert_eq!(INTEROP_ABI_MAGIC, u32::from_le_bytes(*b"ARKI"));
        assert_eq!(INTEROP_ABI_VERSION, 1);

        // Exact 56-byte SlateCompositeHandoff parity with ark-swapchain-interop & ark-vk-renderer.
        assert_eq!((size_of::<SlateCompositeHandoff>(), align_of::<SlateCompositeHandoff>()), (56, 8));
        assert_eq!(offset_of!(SlateCompositeHandoff, shared_handle_raw), 0);
        assert_eq!(offset_of!(SlateCompositeHandoff, width), 8);
        assert_eq!(offset_of!(SlateCompositeHandoff, height), 12);
        assert_eq!(offset_of!(SlateCompositeHandoff, dxgi_format), 16);
        assert_eq!(offset_of!(SlateCompositeHandoff, blend_mode), 20);
        assert_eq!(offset_of!(SlateCompositeHandoff, scissor_rect), 24);
        assert_eq!(offset_of!(SlateCompositeHandoff, ui_opacity), 40);
        assert_eq!(offset_of!(SlateCompositeHandoff, hdr_paper_white_nits), 44);
        assert_eq!(offset_of!(SlateCompositeHandoff, flags), 48);
        assert_eq!(offset_of!(SlateCompositeHandoff, reserved), 52);

        // ArkInteropConfigC (48 bytes, align 8)
        assert_eq!((size_of::<ArkInteropConfigC>(), align_of::<ArkInteropConfigC>()), (48, 8));
        assert_eq!(offset_of!(ArkInteropConfigC, magic), 0);
        assert_eq!(offset_of!(ArkInteropConfigC, abi_version), 4);
        assert_eq!(offset_of!(ArkInteropConfigC, engine_flavor), 8);
        assert_eq!(offset_of!(ArkInteropConfigC, width), 12);
        assert_eq!(offset_of!(ArkInteropConfigC, height), 16);
        assert_eq!(offset_of!(ArkInteropConfigC, buffer_count), 20);
        assert_eq!(offset_of!(ArkInteropConfigC, dxgi_format), 24);
        assert_eq!(offset_of!(ArkInteropConfigC, initial_mode), 28);
        assert_eq!(offset_of!(ArkInteropConfigC, d3d_adapter_luid), 32);
        assert_eq!(offset_of!(ArkInteropConfigC, vk_adapter_luid), 40);

        // ArkPresentDecisionC (24 bytes, align 8)
        assert_eq!((size_of::<ArkPresentDecisionC>(), align_of::<ArkPresentDecisionC>()), (24, 8));
        assert_eq!(offset_of!(ArkPresentDecisionC, action), 0);
        assert_eq!(offset_of!(ArkPresentDecisionC, fallback_reason), 4);
        assert_eq!(offset_of!(ArkPresentDecisionC, backbuffer_index), 8);
        assert_eq!(offset_of!(ArkPresentDecisionC, skip_renderer_cleanup_armed), 12);
        assert_eq!(offset_of!(ArkPresentDecisionC, resize_epoch), 16);

        // ArkInteropStatsC (96 bytes: 10*u32 = 40 + 7*u64 = 56 -> 96 bytes, align 8)
        assert_eq!((size_of::<ArkInteropStatsC>(), align_of::<ArkInteropStatsC>()), (96, 8));
        assert_eq!(offset_of!(ArkInteropStatsC, abi_version), 0);
        assert_eq!(offset_of!(ArkInteropStatsC, engine_flavor), 4);
        assert_eq!(offset_of!(ArkInteropStatsC, active_mode), 8);
        assert_eq!(offset_of!(ArkInteropStatsC, desired_mode), 12);
        assert_eq!(offset_of!(ArkInteropStatsC, last_fallback_reason), 16);
        assert_eq!(offset_of!(ArkInteropStatsC, width), 20);
        assert_eq!(offset_of!(ArkInteropStatsC, height), 24);
        assert_eq!(offset_of!(ArkInteropStatsC, buffer_count), 28);
        assert_eq!(offset_of!(ArkInteropStatsC, dxgi_format), 32);
        assert_eq!(offset_of!(ArkInteropStatsC, flags), 36);
        assert_eq!(offset_of!(ArkInteropStatsC, resize_epoch), 40);
        assert_eq!(offset_of!(ArkInteropStatsC, total_presents), 48);
        assert_eq!(offset_of!(ArkInteropStatsC, stock_bypasses), 56);
        assert_eq!(offset_of!(ArkInteropStatsC, shadow_frames), 64);
        assert_eq!(offset_of!(ArkInteropStatsC, cutover_frames), 72);
        assert_eq!(offset_of!(ArkInteropStatsC, fallback_events), 80);
        assert_eq!(offset_of!(ArkInteropStatsC, skip_cleanup_acks), 88);

        assert_eq!((size_of::<AdapterLuid>(), align_of::<AdapterLuid>()), (8, 1));
        let luid = AdapterLuid::from_parts(0x0001_2A4F, -3);
        assert_eq!(luid.to_parts(), (0x0001_2A4F, -3));
        assert_eq!(AdapterLuid::from_u64(luid.to_u64()), luid);
        assert!(luid.matches_strict(luid));
        assert!(!AdapterLuid::ZERO.matches_strict(AdapterLuid::ZERO));
    }

    #[test]
    fn loader_fails_closed_when_dll_absent_or_abi_mismatches() {
        let missing = PathBuf::from(r"Z:\nonexistent_dir_ark_bridge\ark_renderer_host.dll");
        let err = HostLibrary::load(&missing).err().expect("missing DLL must fail closed");
        assert_eq!(err, HostLoadError::DllNotFound(missing));

        let missing_interop = PathBuf::from(r"Z:\nonexistent_dir_ark_bridge\ark_swapchain_interop.dll");
        let ierr = InteropLibrary::load(&missing_interop)
            .err()
            .expect("missing interop DLL must fail closed");
        assert_eq!(ierr, InteropLoadError::DllNotFound(missing_interop));

        unsafe extern "C" fn bad_abi_version() -> u32 {
            2
        }
        unsafe extern "C" fn dummy_create(_: *const ArkHostConfigC, _: *mut *mut ArkHostHandle) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_submit(_: *mut ArkHostHandle, _: *const c_void) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_render(_: *mut ArkHostHandle, _: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_toggle(_: *mut ArkHostHandle, _: u8, _: u8) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_tel(_: *const ArkHostHandle, _: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_destroy(_: *mut ArkHostHandle) -> i32 {
            ARK_HOST_OK
        }
        let bad_vt = HostVtable {
            abi_version: bad_abi_version,
            create: dummy_create,
            submit_world: dummy_submit,
            render_frame: dummy_render,
            toggle_subsystem: dummy_toggle,
            get_telemetry: dummy_tel,
            destroy: dummy_destroy,
            dump_parity_audit: None,
            submit_ase_parity: None,
        };
        let cfg = ArkHostConfigC::new_ase_live(1920, 1080, true, SubsystemId::Renderer3D.bit());
        let err = HostSession::from_vtable(bad_vt, None, cfg)
            .err()
            .expect("ABI mismatch must fail closed");
        assert_eq!(err, HostLoadError::AbiMismatch { expected: 3, found: 2 });
    }

    #[test]
    fn mock_host_session_roundtrips_ase_flavor_and_destroys_cleanly() {
        static CREATED_FLAVOR: AtomicU32 = AtomicU32::new(0);
        static SUBMITTED_STATICS: AtomicU32 = AtomicU32::new(0);
        static SUBMITTED_ISM: AtomicU32 = AtomicU32::new(0);
        static DESTROY_COUNT: AtomicI32 = AtomicI32::new(0);

        struct MockHandle {
            mask: u32,
            frames: u64,
        }

        unsafe extern "C" fn mock_abi() -> u32 {
            HOST_ABI_VERSION
        }
        unsafe extern "C" fn mock_create(cfg: *const ArkHostConfigC, out: *mut *mut ArkHostHandle) -> i32 {
            let c = unsafe { &*cfg };
            if c.magic != HOST_ABI_MAGIC || c.abi_version != HOST_ABI_VERSION {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            CREATED_FLAVOR.store(c.engine_flavor, Ordering::SeqCst);
            let boxed = Box::new(MockHandle {
                mask: c.initial_subsystem_mask,
                frames: 0,
            });
            unsafe { *out = Box::into_raw(boxed).cast() };
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_submit(h: *mut ArkHostHandle, raw: *const c_void) -> i32 {
            let mh = unsafe { &mut *h.cast::<MockHandle>() };
            let sub = unsafe { &*raw.cast::<LiveWorldSubmission>() };
            if sub.abi_version != HOST_ABI_VERSION {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            mh.frames += 1;
            SUBMITTED_STATICS.store(sub.statics.len as u32, Ordering::SeqCst);
            SUBMITTED_ISM.store(sub.ism.len as u32, Ordering::SeqCst);
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_render(h: *mut ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            let mh = unsafe { &*h.cast::<MockHandle>() };
            if !out.is_null() {
                unsafe {
                    *out = HostTelemetry {
                        abi_version: HOST_ABI_VERSION,
                        engine_flavor: ASE_ENGINE_FLAVOR,
                        frame_index: mh.frames,
                        active_subsystem_mask: mh.mask,
                        input_static_instances: SUBMITTED_STATICS.load(Ordering::SeqCst),
                        input_ism_batches: SUBMITTED_ISM.load(Ordering::SeqCst),
                        ..Default::default()
                    };
                }
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_toggle(h: *mut ArkHostHandle, id: u8, on: u8) -> i32 {
            let mh = unsafe { &mut *h.cast::<MockHandle>() };
            let bit = 1u32 << (id as u32);
            if on != 0 {
                mh.mask |= bit;
            } else {
                mh.mask &= !bit;
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_tel(h: *const ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            unsafe { mock_render(h.cast_mut(), out) }
        }
        unsafe extern "C" fn mock_destroy(h: *mut ArkHostHandle) -> i32 {
            if !h.is_null() {
                drop(unsafe { Box::from_raw(h.cast::<MockHandle>()) });
                DESTROY_COUNT.fetch_add(1, Ordering::SeqCst);
            }
            ARK_HOST_OK
        }

        static AUDIT_PATH_LEN: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C" fn mock_dump_audit(_h: *mut ArkHostHandle, path: *const u8, len: usize) -> i32 {
            if !path.is_null() && len > 0 {
                AUDIT_PATH_LEN.store(len as u32, Ordering::SeqCst);
            }
            ARK_HOST_OK
        }

        static PARITY_MAT_COUNT: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C" fn mock_submit_parity(
            _h: *mut ArkHostHandle,
            p: *const LiveWorldParitySubmission,
        ) -> i32 {
            let p = unsafe { &*p };
            if p.base.abi_version != HOST_ABI_VERSION || p.parity_magic != ASE_PARITY_MAGIC {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            PARITY_MAT_COUNT.store(p.materials.len as u32, Ordering::SeqCst);
            ARK_HOST_OK
        }

        let vt = HostVtable {
            abi_version: mock_abi,
            create: mock_create,
            submit_world: mock_submit,
            render_frame: mock_render,
            toggle_subsystem: mock_toggle,
            get_telemetry: mock_tel,
            destroy: mock_destroy,
            dump_parity_audit: Some(mock_dump_audit),
            submit_ase_parity: Some(mock_submit_parity),
        };
        let before_destroys = DESTROY_COUNT.load(Ordering::SeqCst);
        {
            let cfg = ArkHostConfigC::new_ase_live(1920, 1080, false, SubsystemId::SceneExtraction.bit());
            let mut session = HostSession::from_vtable(vt, None, cfg).expect("create session");
            assert!(session.has_parity_audit_export());
            assert_eq!(CREATED_FLAVOR.load(Ordering::SeqCst), ASE_ENGINE_FLAVOR);
            assert_eq!(session.toggle_subsystem(SubsystemId::Renderer3D, true), ARK_HOST_OK);
            let statics = [StaticMeshInstancePod {
                component_ptr: 0x1111_0000,
                static_mesh_ptr: 0x2222_0000,
                visible: 1,
                ..Default::default()
            }];
            let sub = LiveWorldSubmission {
                abi_version: HOST_ABI_VERSION,
                _pad: 0,
                world: WorldSnapshotHeader {
                    world_ptr: 0x3333_0000,
                    scene_ptr: 0x4444_0000,
                    ..Default::default()
                },
                camera: CameraSnapshot::default(),
                statics: statics.as_slice().into(),
                ism: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0x14000_0000,
                water_level_z: -145.0,
                has_water_level: 1,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod {
                    present_flags: SCENE_LIGHTING_HAS_SUN | SCENE_LIGHTING_HAS_SKY_LIGHT | SCENE_LIGHTING_HAS_HEIGHT_FOG,
                    sun_dir: [0.4, -0.5, 0.768],
                    sun_intensity: 5.5,
                    sun_color: [1.0, 0.92, 0.80],
                    sky_intensity: 1.25,
                    sky_color: [0.6, 0.75, 1.0],
                    fog_density: 0.02,
                    fog_height_falloff: 0.2,
                    fog_color: [0.45, 0.64, 0.95],
                    ..Default::default()
                },
            };
            assert_eq!(session.submit_live_world(&sub), ARK_HOST_OK);
            assert!(session.has_ase_parity_export());
            let mats = [AseMaterialPbrPod {
                material_ptr: 0x5555_0000,
                param_flags: ASE_MAT_IS_INSTANCE | ASE_MAT_HAS_ROUGHNESS_SCALAR,
                roughness_scalar: 0.35,
                ..Default::default()
            }];
            let parity = LiveWorldParitySubmission {
                base: sub,
                parity_magic: ASE_PARITY_MAGIC,
                parity_version: ASE_PARITY_VERSION,
                materials: mats.as_slice().into(),
                textures: (&[][..]).into(),
                texture_bytes: (&[][..]).into(),
                landscape_surfaces: (&[][..]).into(),
                landscape_layers: (&[][..]).into(),
                skeletal_skins: (&[][..]).into(),
                skeletal_bones: (&[][..]).into(),
                skeletal_lods: (&[][..]).into(),
            };
            assert_eq!(session.submit_ase_parity(&parity), Ok(()));
            assert_eq!(PARITY_MAT_COUNT.load(Ordering::SeqCst), 1);
            assert_eq!(
                session.dump_parity_audit(Some(Path::new("parity-audit.json"))),
                Some(ARK_HOST_OK)
            );
            assert_eq!(AUDIT_PATH_LEN.load(Ordering::SeqCst), "parity-audit.json".len() as u32);
            let (rc, tel) = session.render_frame();
            assert_eq!(rc, ARK_HOST_OK);
            assert_eq!(tel.engine_flavor, ASE_ENGINE_FLAVOR);
            assert_eq!(tel.frame_index, 1);
            assert_eq!(tel.input_static_instances, 1);
            assert_eq!(
                tel.active_subsystem_mask,
                SubsystemId::SceneExtraction.bit() | SubsystemId::Renderer3D.bit()
            );
            let (trc, tel2) = session.telemetry();
            assert_eq!(trc, ARK_HOST_OK);
            assert_eq!(tel2, tel);
        }
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), before_destroys + 1);
    }

    #[test]
    fn ase_live_ingress_present_unavailable_negotiates_standalone_gpu_mode() {
        static LIVE_REJECTS: AtomicU32 = AtomicU32::new(0);
        static STANDALONE_CREATES: AtomicU32 = AtomicU32::new(0);
        static STANDALONE_STATICS: AtomicU32 = AtomicU32::new(0);
        static STANDALONE_MAGIC: AtomicU32 = AtomicU32::new(0);

        struct DummyHandle {
            frames: u64,
        }

        unsafe extern "C" fn mock_abi() -> u32 {
            HOST_ABI_VERSION
        }
        unsafe extern "C" fn mock_create(cfg: *const ArkHostConfigC, out: *mut *mut ArkHostHandle) -> i32 {
            let c = unsafe { &*cfg };
            if c.mode == HOST_LIVE_INGRESS && c.engine_flavor == ASE_ENGINE_FLAVOR {
                LIVE_REJECTS.fetch_add(1, Ordering::SeqCst);
                return HOST_ERR_PRESENT_UNAVAILABLE;
            }
            if c.mode == HOST_STANDALONE_MODE && c.engine_flavor == ASE_ENGINE_FLAVOR {
                STANDALONE_CREATES.fetch_add(1, Ordering::SeqCst);
                unsafe {
                    *out = Box::into_raw(Box::new(DummyHandle { frames: 0 })).cast();
                }
                return ARK_HOST_OK;
            }
            ARK_HOST_ERR_INVALID_ARG
        }
        unsafe extern "C" fn mock_submit(h: *mut ArkHostHandle, world: *const c_void) -> i32 {
            let dh = unsafe { &mut *h.cast::<DummyHandle>() };
            let sub = unsafe { &*world.cast::<ArkWorldSubmissionC>() };
            if sub.abi_version != HOST_ABI_VERSION {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            STANDALONE_MAGIC.store(sub.frame_header.magic, Ordering::SeqCst);
            STANDALONE_STATICS.store(sub.static_instance_count, Ordering::SeqCst);
            dh.frames += 1;
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_render(h: *mut ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            let dh = unsafe { &*h.cast::<DummyHandle>() };
            if !out.is_null() {
                unsafe {
                    *out = HostTelemetry {
                        abi_version: HOST_ABI_VERSION,
                        engine_flavor: ASE_ENGINE_FLAVOR,
                        frame_index: dh.frames,
                        gpu_enabled: 1,
                        input_static_instances: STANDALONE_STATICS.load(Ordering::SeqCst),
                        ..Default::default()
                    };
                }
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_toggle(_h: *mut ArkHostHandle, _id: u8, _on: u8) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_tel(h: *const ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            unsafe { mock_render(h.cast_mut(), out) }
        }
        unsafe extern "C" fn mock_destroy(h: *mut ArkHostHandle) -> i32 {
            if !h.is_null() {
                drop(unsafe { Box::from_raw(h.cast::<DummyHandle>()) });
            }
            ARK_HOST_OK
        }

        let vt = HostVtable {
            abi_version: mock_abi,
            create: mock_create,
            submit_world: mock_submit,
            render_frame: mock_render,
            toggle_subsystem: mock_toggle,
            get_telemetry: mock_tel,
            destroy: mock_destroy,
            dump_parity_audit: None,
            submit_ase_parity: None,
        };

        // Direct live-ingress create fails with -6 (the exact live bug observed against ark_renderer_host.dll).
        let live_cfg = ArkHostConfigC::new_ase_live(1920, 1080, true, SubsystemId::Renderer3D.bit());
        assert!(matches!(
            HostSession::from_vtable(vt, None, live_cfg),
            Err(HostLoadError::CreateFailed(HOST_ERR_PRESENT_UNAVAILABLE))
        ));

        // Negotiated create falls back cleanly to EngineFlavor::AseUe45 StandaloneGpu (mode = 0).
        let (mut sess, fell_back) = HostSession::from_vtable_ase_negotiated(
            vt,
            None,
            1920,
            1080,
            true,
            SubsystemId::SceneExtraction.bit() | SubsystemId::Renderer3D.bit(),
        )
        .expect("negotiated fallback should succeed");
        assert!(fell_back);
        assert!(!sess.has_parity_audit_export());
        assert_eq!(sess.dump_parity_audit(None), None);
        assert!(matches!(sess.mode(), HostSessionMode::StandaloneGpu { .. }));
        assert!(LIVE_REJECTS.load(Ordering::SeqCst) >= 2);
        assert_eq!(STANDALONE_CREATES.load(Ordering::SeqCst), 1);

        let statics = [StaticMeshInstancePod::default(); 3];
        let sub = LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world: WorldSnapshotHeader {
                world_ptr: 0x1000,
                scene_ptr: 0x2000,
                time_seconds: 12.5,
                ..Default::default()
            },
            camera: CameraSnapshot {
                origin: [1.0, 2.0, 3.0],
                projection: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
                view: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            },
            statics: statics.as_slice().into(),
            ism: (&[][..]).into(),
            skeletal: (&[][..]).into(),
            lights: (&[][..]).into(),
            landscapes: (&[][..]).into(),
            exe_base: 0x14000_0000,
            water_level_z: 0.0,
            has_water_level: 0,
            _pad2: 0,
            scene_lighting: LiveSceneLightingPod {
                present_flags: SCENE_LIGHTING_HAS_SUN | SCENE_LIGHTING_HAS_HEIGHT_FOG,
                sun_dir: [0.0, 0.0, 1.0],
                sun_intensity: 8.5,
                sun_color: [1.0, 0.95, 0.88],
                sun_source_angle_deg: 0.5357,
                fog_density: 0.025,
                fog_height_falloff: 0.15,
                fog_max_opacity: 0.9,
                fog_start_distance: 250.0,
                fog_color: [0.5, 0.7, 0.9],
                ..Default::default()
            },
        };
        assert_eq!(sess.submit_ase_world(&sub, 1920, 1080), ARK_HOST_OK);
        assert_eq!(STANDALONE_MAGIC.load(Ordering::SeqCst), SCENE_ABI_MAGIC);
        assert_eq!(STANDALONE_STATICS.load(Ordering::SeqCst), 3);

        let mut hdr = SceneFrameHeader::from_ase_camera(&sub.camera, 12.5, 1920, 1080);
        hdr.apply_scene_lighting(&sub.scene_lighting);
        assert_eq!(hdr.sun_color_intensity, [1.0, 0.95, 0.88, 8.5]);
        assert_eq!(hdr.fog_params, [0.025, 0.15, 250.0, 0.9]);
        assert_eq!([hdr.fog_color[0], hdr.fog_color[1], hdr.fog_color[2]], [0.5, 0.7, 0.9]);

        let (rc, tel) = sess.render_frame();
        assert_eq!(rc, ARK_HOST_OK);
        assert_eq!(tel.engine_flavor, ASE_ENGINE_FLAVOR);
        assert_eq!(tel.gpu_enabled, 1);
        assert_eq!(tel.frame_index, 1);
    }

    #[test]
    fn arkp_capability_mismatch_errors_loudly_without_silent_downgrade() {
        unsafe extern "C" fn mock_abi() -> u32 {
            HOST_ABI_VERSION
        }
        unsafe extern "C" fn mock_create(_cfg: *const ArkHostConfigC, out: *mut *mut ArkHostHandle) -> i32 {
            unsafe { *out = Box::into_raw(Box::new(0u64)).cast() };
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_submit(_h: *mut ArkHostHandle, _w: *const c_void) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_render(_h: *mut ArkHostHandle, _t: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_toggle(_h: *mut ArkHostHandle, _id: u8, _on: u8) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_tel(_h: *const ArkHostHandle, _t: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_destroy(h: *mut ArkHostHandle) -> i32 {
            if !h.is_null() {
                drop(unsafe { Box::from_raw(h.cast::<u64>()) });
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_reject_parity(
            _h: *mut ArkHostHandle,
            _p: *const LiveWorldParitySubmission,
        ) -> i32 {
            ARK_HOST_ERR_ABI_MISMATCH
        }

        let make_parity = |abi_ver: u32, magic: u32, version: u32| LiveWorldParitySubmission {
            base: LiveWorldSubmission {
                abi_version: abi_ver,
                _pad: 0,
                world: WorldSnapshotHeader::default(),
                camera: CameraSnapshot::default(),
                statics: (&[][..]).into(),
                ism: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0,
                water_level_z: 0.0,
                has_water_level: 0,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod::default(),
            },
            parity_magic: magic,
            parity_version: version,
            materials: (&[][..]).into(),
            textures: (&[][..]).into(),
            texture_bytes: (&[][..]).into(),
            landscape_surfaces: (&[][..]).into(),
            landscape_layers: (&[][..]).into(),
            skeletal_skins: (&[][..]).into(),
            skeletal_bones: (&[][..]).into(),
            skeletal_lods: (&[][..]).into(),
        };

        // Case 1: Host DLL omits `ark_host_submit_ase_parity` -> loud MissingExport error.
        let vt_missing = HostVtable {
            abi_version: mock_abi,
            create: mock_create,
            submit_world: mock_submit,
            render_frame: mock_render,
            toggle_subsystem: mock_toggle,
            get_telemetry: mock_tel,
            destroy: mock_destroy,
            dump_parity_audit: None,
            submit_ase_parity: None,
        };
        let cfg = ArkHostConfigC::new_ase_live(1920, 1080, false, SubsystemId::Renderer3D.bit());
        let mut sess_missing = HostSession::from_vtable(vt_missing, None, cfg).unwrap();
        let caps = sess_missing.capabilities();
        assert!(!caps.has_ase_parity_export);
        assert_eq!(caps.expected_parity_magic, ASE_PARITY_MAGIC);
        assert_eq!(caps.expected_parity_version, ASE_PARITY_VERSION);
        assert_eq!(
            sess_missing.require_ase_parity_capability(),
            Err(ArkpCapabilityError::MissingExport {
                symbol: "ark_host_submit_ase_parity",
                expected_magic: ASE_PARITY_MAGIC,
                expected_version: ASE_PARITY_VERSION,
            })
        );
        let valid_parity = make_parity(HOST_ABI_VERSION, ASE_PARITY_MAGIC, ASE_PARITY_VERSION);
        let err = sess_missing.submit_ase_parity(&valid_parity).unwrap_err();
        assert_eq!(
            err,
            ArkpCapabilityError::MissingExport {
                symbol: "ark_host_submit_ase_parity",
                expected_magic: ASE_PARITY_MAGIC,
                expected_version: ASE_PARITY_VERSION,
            }
        );
        assert!(err.to_string().contains("refusing silent downgrade"));

        // Case 2: Host exports `ark_host_submit_ase_parity`, validate header/base ABI & host reject.
        let vt_reject = HostVtable {
            submit_ase_parity: Some(mock_reject_parity),
            ..vt_missing
        };
        let mut sess_reject = HostSession::from_vtable(vt_reject, None, cfg).unwrap();
        assert!(sess_reject.require_ase_parity_capability().is_ok());
        assert_eq!(
            sess_reject.submit_ase_parity(&make_parity(99, ASE_PARITY_MAGIC, ASE_PARITY_VERSION)),
            Err(ArkpCapabilityError::BaseAbiMismatch {
                expected: HOST_ABI_VERSION,
                found: 99,
            })
        );
        assert_eq!(
            sess_reject.submit_ase_parity(&make_parity(HOST_ABI_VERSION, 0xDEAD_BEEF, ASE_PARITY_VERSION)),
            Err(ArkpCapabilityError::HeaderMismatch {
                expected_magic: ASE_PARITY_MAGIC,
                found_magic: 0xDEAD_BEEF,
                expected_version: ASE_PARITY_VERSION,
                found_version: ASE_PARITY_VERSION,
            })
        );
        assert_eq!(
            sess_reject.submit_ase_parity(&make_parity(HOST_ABI_VERSION, ASE_PARITY_MAGIC, 9)),
            Err(ArkpCapabilityError::HeaderMismatch {
                expected_magic: ASE_PARITY_MAGIC,
                found_magic: ASE_PARITY_MAGIC,
                expected_version: ASE_PARITY_VERSION,
                found_version: 9,
            })
        );
        assert_eq!(
            sess_reject.submit_ase_parity(&valid_parity),
            Err(ArkpCapabilityError::HostRejected {
                status: ARK_HOST_ERR_ABI_MISMATCH,
            })
        );
    }
}
