//! ASE (UE 4.5) `'ARKP'` v1 visual-parity ingestion (`ark_host_submit_ase_parity`).
//!
//! Defines byte-exact POD structs mirroring `ark-render/crates/ark-render/src/host_bridge/abi.rs`
//! and feeds ASE's PBR materials, resident `UTexture2D` mips, landscape heightmap/weightmap
//! surfaces & layers, skeletal LOD0 buffers, and live animated bone palettes directly into the
//! exact same `ark-material-bridge`, `LiveBackend` PBR texture cache, Landscape weightmap splat
//! pipeline, and GPU skeletal skinning path used by ASA (`EngineFlavor::AsaUe58`).

use std::collections::{HashMap, HashSet};

use ark_material_bridge::{
    translate_material, MaterialFeatureFlags, TextureCompression, TexturePixelFormat, TextureSlot,
    TranslatedMaterial, UeBlendMode, UeShadingModel,
};
use ark_render_lint::audit::WeightmapSource;
use ark_simd::frustum::FrustumPlanes6;
use ark_ue_bridge::extract::{
    MAX_SAFE_ARRAY_ELEMENTS, SKEL_FLAG_ONLY_OWNER_SEE, SKEL_FLAG_OWNER_NO_SEE,
};
use ark_ue_bridge::host_abi::{CameraSnapshot, LiveSlice, LiveWorldSubmission};
use ark_ue_bridge::live_mesh::landscape::{
    map_weightmap_subsection_texel, quantize_normalized_weights_u8, LandscapeLayerKind,
    MAX_WEIGHTMAP_LAYERS,
};
use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, summarize_emissive_mip, summarize_orm_mip,
    OrmChannelLayout, OrmChannelSummary, ShadingModelKind,
};
use ark_ue_bridge::live_mesh::{f16_to_f32, BlendModeKind, MeshSection, PixelFormatKind, TextureMipData};
use ark_ue_bridge::MemoryReader;
use ark_vk_renderer::live::{
    LiveBoneMatrix, LiveMaterialBinding, LiveSkinnedDraw, LiveSkinnedInstance, LiveSkinnedVertex,
    LiveTextureFormat, LiveTextureUpload, LiveVertex,
};

use crate::HOST_ABI_VERSION;

use super::cache_mesh::{CachedLandscapeTile, CachedMeshMeta, CachedSkeletalMeta};
use super::cache_tex::{
    build_instance_shading, channel_tex_key, map_albedo_pixel_format, material_bind_key,
    new_material_table_with_sentinel, CachedMaterialInfo, EMISSIVE_TEX_KEY_BIT,
    NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT,
};
use super::{
    contains_camera, transform_rows, world_aabb, LandscapeTileAuditMeta, LiveState,
    LANDSCAPE_KEY_BIT, SHADOW_CASCADE_DIST_SQ, SKELETAL_KEY_BIT, SKEL_SKIN_MAX_DIST_SQ,
    STATIC_MIN_PROJ_RATIO_SQ,
};

/// FourCC magic `'ARKP'` & version identifying ASE UE 4.5 visual-parity extension payloads
/// accompanying the byte-exact 648-byte ABI-3 [`LiveWorldSubmission`].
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

/// Hard fail-closed bounds enforced at the `'ARKP'` C-ABI ingress boundary.
pub const MAX_ASE_PARITY_MATERIALS: usize = 65_536;
pub const MAX_ASE_PARITY_TEXTURES: usize = 65_536;
pub const MAX_ASE_PARITY_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_ASE_PARITY_LANDSCAPE_SURFACES: usize = 16_384;
pub const MAX_ASE_PARITY_LANDSCAPE_LAYERS: usize = 65_536;
pub const MAX_ASE_PARITY_SKELETAL_SKINS: usize = 16_384;
pub const MAX_ASE_PARITY_SKELETAL_BONES: usize = MAX_SAFE_ARRAY_ELEMENTS;
pub const MAX_ASE_PARITY_SKELETAL_LODS: usize = 16_384;
pub const MAX_ASE_BONES_PER_COMPONENT: u32 = 1024;
pub const MAX_ASE_TEXTURE_DIM: u32 = 16_384;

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

/// 3x4 column-vector affine skeletal skinning matrix (`48` bytes, matching [`LiveBoneMatrix`]).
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

    #[inline]
    pub fn to_live_bone_matrix(self) -> LiveBoneMatrix {
        if self.rows.iter().flatten().all(|v| v.is_finite()) {
            LiveBoneMatrix {
                row0: self.rows[0],
                row1: self.rows[1],
                row2: self.rows[2],
            }
        } else {
            LiveBoneMatrix {
                row0: Self::IDENTITY.rows[0],
                row1: Self::IDENTITY.rows[1],
                row2: Self::IDENTITY.rows[2],
            }
        }
    }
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

// Compile-time byte-exact `'ARKP'` v1 ABI layout invariants matching
// `ark-render/crates/ark-render/src/host_bridge/abi.rs`.
const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    assert!(ASE_PARITY_MAGIC == u32::from_le_bytes(*b"ARKP"));
    assert!(ASE_PARITY_VERSION == 1);

    assert!(size_of::<AseMaterialPbrPod>() == 152);
    assert!(align_of::<AseMaterialPbrPod>() == 8);
    assert!(offset_of!(AseMaterialPbrPod, material_ptr) == 0);
    assert!(offset_of!(AseMaterialPbrPod, parent_material_ptr) == 8);
    assert!(offset_of!(AseMaterialPbrPod, root_material_ptr) == 16);
    assert!(offset_of!(AseMaterialPbrPod, albedo_texture_ptr) == 24);
    assert!(offset_of!(AseMaterialPbrPod, normal_texture_ptr) == 32);
    assert!(offset_of!(AseMaterialPbrPod, orm_texture_ptr) == 40);
    assert!(offset_of!(AseMaterialPbrPod, emissive_texture_ptr) == 48);
    assert!(offset_of!(AseMaterialPbrPod, subsurface_texture_ptr) == 56);
    assert!(offset_of!(AseMaterialPbrPod, base_color_tint) == 64);
    assert!(offset_of!(AseMaterialPbrPod, emissive_color) == 80);
    assert!(offset_of!(AseMaterialPbrPod, subsurface_color) == 96);
    assert!(offset_of!(AseMaterialPbrPod, roughness_scalar) == 112);
    assert!(offset_of!(AseMaterialPbrPod, metallic_scalar) == 116);
    assert!(offset_of!(AseMaterialPbrPod, emissive_intensity) == 120);
    assert!(offset_of!(AseMaterialPbrPod, normal_strength) == 124);
    assert!(offset_of!(AseMaterialPbrPod, opacity_mask_clip_value) == 128);
    assert!(offset_of!(AseMaterialPbrPod, material_domain) == 132);
    assert!(offset_of!(AseMaterialPbrPod, blend_mode) == 133);
    assert!(offset_of!(AseMaterialPbrPod, shading_model) == 134);
    assert!(offset_of!(AseMaterialPbrPod, two_sided) == 135);
    assert!(offset_of!(AseMaterialPbrPod, scalar_param_count) == 136);
    assert!(offset_of!(AseMaterialPbrPod, vector_param_count) == 140);
    assert!(offset_of!(AseMaterialPbrPod, texture_param_count) == 144);
    assert!(offset_of!(AseMaterialPbrPod, param_flags) == 148);

    assert!(size_of::<AseTextureMipPod>() == 72);
    assert!(align_of::<AseTextureMipPod>() == 8);
    assert!(offset_of!(AseTextureMipPod, texture_ptr) == 0);
    assert!(offset_of!(AseTextureMipPod, mip_bulk_data_ptr) == 8);
    assert!(offset_of!(AseTextureMipPod, byte_offset) == 16);
    assert!(offset_of!(AseTextureMipPod, byte_len) == 24);
    assert!(offset_of!(AseTextureMipPod, size_x) == 28);
    assert!(offset_of!(AseTextureMipPod, size_y) == 32);
    assert!(offset_of!(AseTextureMipPod, mip_size_x) == 36);
    assert!(offset_of!(AseTextureMipPod, mip_size_y) == 40);
    assert!(offset_of!(AseTextureMipPod, pixel_format) == 44);
    assert!(offset_of!(AseTextureMipPod, srgb) == 64);
    assert!(offset_of!(AseTextureMipPod, compression_settings) == 65);
    assert!(offset_of!(AseTextureMipPod, filter) == 66);
    assert!(offset_of!(AseTextureMipPod, lod_group) == 67);
    assert!(offset_of!(AseTextureMipPod, _pad) == 68);

    assert!(size_of::<AseLandscapeSurfacePod>() == 208);
    assert!(align_of::<AseLandscapeSurfacePod>() == 8);
    assert!(offset_of!(AseLandscapeSurfacePod, component_ptr) == 0);
    assert!(offset_of!(AseLandscapeSurfacePod, heightmap_texture_ptr) == 24);
    assert!(offset_of!(AseLandscapeSurfacePod, weightmap_subsection_offset) == 64);
    assert!(offset_of!(AseLandscapeSurfacePod, layer_offset) == 68);
    assert!(offset_of!(AseLandscapeSurfacePod, layer_count) == 72);
    assert!(offset_of!(AseLandscapeSurfacePod, weightmap_texture_count) == 76);
    assert!(offset_of!(AseLandscapeSurfacePod, weightmap_texture_ptrs) == 80);
    assert!(offset_of!(AseLandscapeSurfacePod, heightmap_scale_bias) == 144);
    assert!(offset_of!(AseLandscapeSurfacePod, weightmap_scale_bias) == 176);

    assert!(size_of::<AseLandscapeLayerPod>() == 48);
    assert!(align_of::<AseLandscapeLayerPod>() == 8);
    assert!(offset_of!(AseLandscapeLayerPod, layer_info_ptr) == 0);
    assert!(offset_of!(AseLandscapeLayerPod, weightmap_texture_ptr) == 8);
    assert!(offset_of!(AseLandscapeLayerPod, layer_name_hash) == 16);
    assert!(offset_of!(AseLandscapeLayerPod, debug_color) == 24);
    assert!(offset_of!(AseLandscapeLayerPod, hardness) == 40);
    assert!(offset_of!(AseLandscapeLayerPod, texture_index) == 44);
    assert!(offset_of!(AseLandscapeLayerPod, texture_channel) == 45);
    assert!(offset_of!(AseLandscapeLayerPod, no_weight_blend) == 46);
    assert!(offset_of!(AseLandscapeLayerPod, _pad) == 47);

    assert!(size_of::<AseBoneMatrixPod>() == 48);
    assert!(align_of::<AseBoneMatrixPod>() == 4);
    assert!(size_of::<AseBoneMatrixPod>() == size_of::<LiveBoneMatrix>());

    assert!(size_of::<AseSkeletalSkinningPod>() == 40);
    assert!(align_of::<AseSkeletalSkinningPod>() == 8);
    assert!(offset_of!(AseSkeletalSkinningPod, component_ptr) == 0);
    assert!(offset_of!(AseSkeletalSkinningPod, skeletal_mesh_ptr) == 8);
    assert!(offset_of!(AseSkeletalSkinningPod, master_pose_component_ptr) == 16);
    assert!(offset_of!(AseSkeletalSkinningPod, bone_matrix_offset) == 24);
    assert!(offset_of!(AseSkeletalSkinningPod, bone_matrix_count) == 28);
    assert!(offset_of!(AseSkeletalSkinningPod, source_kind) == 32);
    assert!(offset_of!(AseSkeletalSkinningPod, has_inv_bind_matrices) == 33);
    assert!(offset_of!(AseSkeletalSkinningPod, visible) == 34);
    assert!(offset_of!(AseSkeletalSkinningPod, hidden_in_game) == 35);

    assert!(size_of::<AseSkeletalLod0Pod>() == 120);
    assert!(align_of::<AseSkeletalLod0Pod>() == 8);
    assert!(offset_of!(AseSkeletalLod0Pod, skeletal_mesh_ptr) == 0);
    assert!(offset_of!(AseSkeletalLod0Pod, vertex_data_ptr) == 24);
    assert!(offset_of!(AseSkeletalLod0Pod, index_data_ptr) == 32);
    assert!(offset_of!(AseSkeletalLod0Pod, vertex_stride) == 40);
    assert!(offset_of!(AseSkeletalLod0Pod, extra_bone_influences) == 88);
    assert!(offset_of!(AseSkeletalLod0Pod, full_precision_uvs) == 89);
    assert!(offset_of!(AseSkeletalLod0Pod, mesh_origin) == 92);
    assert!(offset_of!(AseSkeletalLod0Pod, mesh_extension) == 104);

    assert!(size_of::<LiveWorldSubmission>() == 648);
    assert!(size_of::<LiveWorldParitySubmission>() == 784);
    assert!(align_of::<LiveWorldParitySubmission>() == 8);
    assert!(offset_of!(LiveWorldParitySubmission, base) == 0);
    assert!(offset_of!(LiveWorldParitySubmission, parity_magic) == 648);
    assert!(offset_of!(LiveWorldParitySubmission, parity_version) == 652);
    assert!(offset_of!(LiveWorldParitySubmission, materials) == 656);
    assert!(offset_of!(LiveWorldParitySubmission, textures) == 672);
    assert!(offset_of!(LiveWorldParitySubmission, texture_bytes) == 688);
    assert!(offset_of!(LiveWorldParitySubmission, landscape_surfaces) == 704);
    assert!(offset_of!(LiveWorldParitySubmission, landscape_layers) == 720);
    assert!(offset_of!(LiveWorldParitySubmission, skeletal_skins) == 736);
    assert!(offset_of!(LiveWorldParitySubmission, skeletal_bones) == 752);
    assert!(offset_of!(LiveWorldParitySubmission, skeletal_lods) == 768);
};

// ---------------------------------------------------------------------------
// 1. Fail-closed `'ARKP'` v1 validation & GameThread staging mailbox
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AseParityValidationError {
    AbiMismatch,
    InvalidArg,
}

pub(crate) struct ValidatedAseParitySlices<'a> {
    pub(crate) materials: &'a [AseMaterialPbrPod],
    pub(crate) textures: &'a [AseTextureMipPod],
    pub(crate) texture_bytes: &'a [u8],
    pub(crate) landscape_surfaces: &'a [AseLandscapeSurfacePod],
    pub(crate) landscape_layers: &'a [AseLandscapeLayerPod],
    pub(crate) skeletal_skins: &'a [AseSkeletalSkinningPod],
    pub(crate) skeletal_bones: &'a [AseBoneMatrixPod],
    pub(crate) skeletal_lods: &'a [AseSkeletalLod0Pod],
}

unsafe fn checked_live_slice<T>(raw: &LiveSlice<T>, max_len: usize) -> Option<&[T]> {
    if raw.len == 0 {
        return Some(&[]);
    }
    if raw.data.is_null() || !raw.data.is_aligned() || raw.len > max_len {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(raw.data, raw.len) })
}

/// Strictly validates `'ARKP'` v1 magic, version, slice pointers/alignments/caps, and every
/// internal slice index/byte range BEFORE copying anything into the host mailbox.
pub(crate) unsafe fn validate_ase_parity_submission<'a>(
    sub: &'a LiveWorldParitySubmission,
) -> Result<ValidatedAseParitySlices<'a>, AseParityValidationError> {
    if sub.base.abi_version != HOST_ABI_VERSION
        || sub.parity_magic != ASE_PARITY_MAGIC
        || sub.parity_version != ASE_PARITY_VERSION
    {
        return Err(AseParityValidationError::AbiMismatch);
    }

    let materials = unsafe { checked_live_slice(&sub.materials, MAX_ASE_PARITY_MATERIALS) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let textures = unsafe { checked_live_slice(&sub.textures, MAX_ASE_PARITY_TEXTURES) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let texture_bytes =
        unsafe { checked_live_slice(&sub.texture_bytes, MAX_ASE_PARITY_TEXTURE_BYTES) }
            .ok_or(AseParityValidationError::InvalidArg)?;
    let landscape_surfaces =
        unsafe { checked_live_slice(&sub.landscape_surfaces, MAX_ASE_PARITY_LANDSCAPE_SURFACES) }
            .ok_or(AseParityValidationError::InvalidArg)?;
    let landscape_layers =
        unsafe { checked_live_slice(&sub.landscape_layers, MAX_ASE_PARITY_LANDSCAPE_LAYERS) }
            .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_skins =
        unsafe { checked_live_slice(&sub.skeletal_skins, MAX_ASE_PARITY_SKELETAL_SKINS) }
            .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_bones =
        unsafe { checked_live_slice(&sub.skeletal_bones, MAX_ASE_PARITY_SKELETAL_BONES) }
            .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_lods =
        unsafe { checked_live_slice(&sub.skeletal_lods, MAX_ASE_PARITY_SKELETAL_LODS) }
            .ok_or(AseParityValidationError::InvalidArg)?;

    let total_tex_bytes = texture_bytes.len() as u64;
    for tex in textures {
        if tex.size_x > MAX_ASE_TEXTURE_DIM
            || tex.size_y > MAX_ASE_TEXTURE_DIM
            || tex.mip_size_x > MAX_ASE_TEXTURE_DIM
            || tex.mip_size_y > MAX_ASE_TEXTURE_DIM
        {
            return Err(AseParityValidationError::InvalidArg);
        }
        let Some(end) = tex.byte_offset.checked_add(u64::from(tex.byte_len)) else {
            return Err(AseParityValidationError::InvalidArg);
        };
        if end > total_tex_bytes {
            return Err(AseParityValidationError::InvalidArg);
        }
        if tex.byte_len > 0 && (tex.mip_size_x == 0 || tex.mip_size_y == 0) {
            return Err(AseParityValidationError::InvalidArg);
        }
    }

    let total_layers = landscape_layers.len() as u32;
    for surf in landscape_surfaces {
        if (surf.weightmap_texture_count as usize) > surf.weightmap_texture_ptrs.len() {
            return Err(AseParityValidationError::InvalidArg);
        }
        let Some(end) = surf.layer_offset.checked_add(surf.layer_count) else {
            return Err(AseParityValidationError::InvalidArg);
        };
        if end > total_layers {
            return Err(AseParityValidationError::InvalidArg);
        }
    }

    let total_bones = skeletal_bones.len() as u32;
    for skin in skeletal_skins {
        if skin.bone_matrix_count > MAX_ASE_BONES_PER_COMPONENT {
            return Err(AseParityValidationError::InvalidArg);
        }
        let Some(end) = skin.bone_matrix_offset.checked_add(skin.bone_matrix_count) else {
            return Err(AseParityValidationError::InvalidArg);
        };
        if end > total_bones {
            return Err(AseParityValidationError::InvalidArg);
        }
    }

    for lod in skeletal_lods {
        if lod.vertex_data_ptr != 0 && lod.num_vertices > 0 {
            if (lod.num_vertices as usize) > MAX_SAFE_ARRAY_ELEMENTS || lod.vertex_stride > 1024 {
                return Err(AseParityValidationError::InvalidArg);
            }
        }
        if lod.index_data_ptr != 0 && lod.index_count > 0 {
            if (lod.index_count as usize) > MAX_SAFE_ARRAY_ELEMENTS.saturating_mul(3)
                || !matches!(lod.index_stride, 2 | 4)
            {
                return Err(AseParityValidationError::InvalidArg);
            }
        }
    }

    Ok(ValidatedAseParitySlices {
        materials,
        textures,
        texture_bytes,
        landscape_surfaces,
        landscape_layers,
        skeletal_skins,
        skeletal_bones,
        skeletal_lods,
    })
}

/// Reusable staging buffers owned inside `cabi::PendingLiveUpdate` (zero steady-state reallocation).
#[derive(Default)]
pub(crate) struct PendingAseParityUpdate {
    pub(crate) has_parity: bool,
    pub(crate) materials: Vec<AseMaterialPbrPod>,
    pub(crate) textures: Vec<AseTextureMipPod>,
    pub(crate) texture_bytes: Vec<u8>,
    pub(crate) landscape_surfaces: Vec<AseLandscapeSurfacePod>,
    pub(crate) landscape_layers: Vec<AseLandscapeLayerPod>,
    pub(crate) skeletal_skins: Vec<AseSkeletalSkinningPod>,
    pub(crate) skeletal_bones: Vec<AseBoneMatrixPod>,
    pub(crate) skeletal_lods: Vec<AseSkeletalLod0Pod>,
}

impl PendingAseParityUpdate {
    pub(crate) fn copy_from(&mut self, valid: &ValidatedAseParitySlices<'_>) {
        self.materials.clear();
        self.materials.extend_from_slice(valid.materials);
        self.textures.clear();
        self.textures.extend_from_slice(valid.textures);
        self.texture_bytes.clear();
        self.texture_bytes.extend_from_slice(valid.texture_bytes);
        self.landscape_surfaces.clear();
        self.landscape_surfaces
            .extend_from_slice(valid.landscape_surfaces);
        self.landscape_layers.clear();
        self.landscape_layers
            .extend_from_slice(valid.landscape_layers);
        self.skeletal_skins.clear();
        self.skeletal_skins.extend_from_slice(valid.skeletal_skins);
        self.skeletal_bones.clear();
        self.skeletal_bones.extend_from_slice(valid.skeletal_bones);
        self.skeletal_lods.clear();
        self.skeletal_lods.extend_from_slice(valid.skeletal_lods);
        self.has_parity = true;
    }

    pub(crate) fn clear(&mut self) {
        self.has_parity = false;
        self.materials.clear();
        self.textures.clear();
        self.texture_bytes.clear();
        self.landscape_surfaces.clear();
        self.landscape_layers.clear();
        self.skeletal_skins.clear();
        self.skeletal_bones.clear();
        self.skeletal_lods.clear();
    }
}

// ---------------------------------------------------------------------------
// 2. Persistent ASE parity caches inside `LiveState`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct CachedAseTexture {
    pub(crate) pod: AseTextureMipPod,
    pub(crate) pixel_format: Option<PixelFormatKind>,
    pub(crate) bytes: Vec<u8>,
}

impl CachedAseTexture {
    fn as_mip_data(&self) -> Option<TextureMipData> {
        let format = self.pixel_format?;
        if self.pod.mip_size_x == 0 || self.pod.mip_size_y == 0 || self.bytes.is_empty() {
            return None;
        }
        Some(TextureMipData {
            width: self.pod.mip_size_x,
            height: self.pod.mip_size_y,
            format,
            bytes: self.bytes.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CachedAseWeightmapSplat {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) semantic_splat_rgba8: Vec<u8>,
    pub(crate) layer_names: Vec<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) readable_texture_count: u32,
    pub(crate) gpu_uploaded: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedAseSkeletalPalette {
    #[allow(dead_code)]
    pub(crate) skeletal_mesh_ptr: u64,
    #[allow(dead_code)]
    pub(crate) source_kind: u8,
    #[allow(dead_code)]
    pub(crate) has_inv_bind_matrices: bool,
    pub(crate) bones: Vec<LiveBoneMatrix>,
}

#[derive(Default)]
pub(crate) struct AseParityState {
    pub(crate) active: bool,
    pub(crate) raw_materials: HashMap<u64, AseMaterialPbrPod>,
    pub(crate) gpu_bound_materials: HashSet<u64>,
    pub(crate) textures: HashMap<u64, CachedAseTexture>,
    pub(crate) uploaded_tex_keys: HashSet<u64>,
    pub(crate) landscape_surfaces: HashMap<u64, AseLandscapeSurfacePod>,
    pub(crate) landscape_weightmaps: HashMap<u64, CachedAseWeightmapSplat>,
    pub(crate) skeletal_palettes: HashMap<u64, CachedAseSkeletalPalette>,
    pub(crate) skeletal_lods: HashMap<u64, AseSkeletalLod0Pod>,
    pub(crate) skeletal_lods_decoded: HashSet<u64>,
    pub(crate) gpu_sync_needed: bool,
}

impl AseParityState {
    pub(crate) fn clear(&mut self) {
        self.active = false;
        self.raw_materials.clear();
        self.gpu_bound_materials.clear();
        self.textures.clear();
        self.uploaded_tex_keys.clear();
        self.landscape_surfaces.clear();
        self.landscape_weightmaps.clear();
        self.skeletal_palettes.clear();
        self.skeletal_lods.clear();
        self.skeletal_lods_decoded.clear();
        self.gpu_sync_needed = false;
    }
}

// ---------------------------------------------------------------------------
// 3. UE 4.5 format & material translation (`ark_material_bridge::translate_material`)
// ---------------------------------------------------------------------------

/// Maps PDB-verified UE 4.5 `EPixelFormat` (`ShooterGame.pdb`) into `PixelFormatKind`.
///
/// Notable UE 4.5 vs UE 5.8 differences:
/// - `23` = `PF_BC5` (UE 5.8 uses `21`)
/// - `39` = `PF_BC4` (UE 5.8 uses `20`, and `39` in UE 5.8 is `PF_BC7`)
#[inline]
pub(crate) const fn map_ue45_pixel_format(epf: u32) -> Option<PixelFormatKind> {
    match epf {
        2 => Some(PixelFormatKind::Bgra8),  // PF_B8G8R8A8
        3 | 27 => Some(PixelFormatKind::G8), // PF_G8 / PF_A8
        4 => Some(PixelFormatKind::G16),    // PF_G16
        5 => Some(PixelFormatKind::Bc1),    // PF_DXT1
        6 => Some(PixelFormatKind::Bc2),    // PF_DXT3
        7 => Some(PixelFormatKind::Bc3),    // PF_DXT5
        23 => Some(PixelFormatKind::Bc5),   // PF_BC5
        37 => Some(PixelFormatKind::Rgba8), // PF_R8G8B8A8
        39 => Some(PixelFormatKind::Bc4),   // PF_BC4
        _ => None,
    }
}

#[inline]
const fn map_pixel_format_to_bridge(fmt: Option<PixelFormatKind>) -> TexturePixelFormat {
    match fmt {
        Some(PixelFormatKind::Bgra8) => TexturePixelFormat::Bgra8,
        Some(PixelFormatKind::Rgba8) => TexturePixelFormat::Rgba8,
        Some(PixelFormatKind::Bc1) => TexturePixelFormat::Bc1,
        Some(PixelFormatKind::Bc2) => TexturePixelFormat::Bc2,
        Some(PixelFormatKind::Bc3) => TexturePixelFormat::Bc3,
        Some(PixelFormatKind::Bc4) => TexturePixelFormat::Bc4,
        Some(PixelFormatKind::Bc5) => TexturePixelFormat::Bc5,
        Some(PixelFormatKind::Bc7) => TexturePixelFormat::Bc7,
        Some(PixelFormatKind::G8) => TexturePixelFormat::G8,
        Some(PixelFormatKind::G16) => TexturePixelFormat::G16,
        None => TexturePixelFormat::Unknown,
    }
}

#[inline]
const fn map_ue45_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

#[inline]
const fn map_ue45_shading_model(raw: u8) -> ShadingModelKind {
    match raw {
        0 => ShadingModelKind::Unlit,
        1 => ShadingModelKind::DefaultLit,
        2 | 3 | 5 => ShadingModelKind::Subsurface,
        4 => ShadingModelKind::ClearCoat,
        6 => ShadingModelKind::TwoSidedFoliage,
        other => ShadingModelKind::Other(other),
    }
}

#[inline]
fn finite_rgba(c: [f32; 4]) -> Option<[f32; 4]> {
    c.iter().all(|v| v.is_finite()).then_some(c)
}

#[inline]
fn sanitize_positive_f32(v: f32) -> Option<f32> {
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Converts an ASE UE 4.5 [`AseMaterialPbrPod`] + optional resident texture metadata through
/// [`ark_material_bridge::translate_material`] into a 144-byte [`UniversalMaterialGpu`] descriptor
/// and [`CachedMaterialInfo`] matching ASA's exact PBR pipeline.
#[allow(clippy::too_many_arguments)]
pub(super) fn translate_ase_material_pod(
    pod: &AseMaterialPbrPod,
    textures: &HashMap<u64, CachedAseTexture>,
    orm_summary: Option<OrmChannelSummary>,
    emissive_mean: Option<[f32; 3]>,
    has_albedo: bool,
    has_normal: bool,
    has_orm: bool,
    has_emissive: bool,
    universal_slot: u32,
    gpu_material_bind_key: u64,
) -> (TranslatedMaterial, CachedMaterialInfo) {
    let blend_mode = map_ue45_blend_mode(pod.blend_mode);
    let shading_model = map_ue45_shading_model(pod.shading_model);
    let is_foliage =
        shading_model == ShadingModelKind::TwoSidedFoliage || blend_mode == BlendModeKind::Masked;
    let skip_material = blend_mode == BlendModeKind::Translucent;
    let two_sided = pod.two_sided != 0 || is_foliage;
    let clip = if pod.opacity_mask_clip_value.is_finite() {
        pod.opacity_mask_clip_value.clamp(0.0, 1.0)
    } else {
        0.3333
    };

    let mut snap = ark_material_bridge::RawUeMaterialSnapshot::new(format!(
        "ASE_Mat_{:#x}",
        pod.material_ptr
    ))
    .with_id(pod.material_ptr)
    .with_blend_mode(UeBlendMode::from_ue_raw(pod.blend_mode))
    .with_shading_model(UeShadingModel::from_ue_raw(pod.shading_model))
    .with_two_sided(two_sided)
    .with_opacity_mask_clip(clip);

    let base_color = if (pod.param_flags & ASE_MAT_HAS_BASE_COLOR_TINT) != 0 {
        finite_rgba(pod.base_color_tint)
    } else {
        None
    };
    if let Some(c) = base_color {
        snap = snap.with_vector("BaseColor", c);
    }

    let subsurface_color = if (pod.param_flags & ASE_MAT_HAS_SUBSURFACE_COLOR) != 0 {
        finite_rgba(pod.subsurface_color)
    } else if is_foliage {
        Some([0.42, 0.62, 0.16, 1.0])
    } else {
        None
    };
    if let Some(c) = subsurface_color {
        snap = snap.with_vector("SubsurfaceColor", c);
    }

    let emissive_color = if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_COLOR) != 0 {
        finite_rgba(pod.emissive_color)
    } else {
        emissive_mean.map(|rgb| [rgb[0], rgb[1], rgb[2], 1.0])
    };
    if let Some(c) = emissive_color {
        snap = snap.with_vector("EmissiveColor", c);
    }

    let roughness_override = if (pod.param_flags & ASE_MAT_HAS_ROUGHNESS_SCALAR) != 0 {
        sanitize_positive_f32(pod.roughness_scalar).map(|v| v.clamp(0.0, 1.0))
    } else {
        None
    };
    if let Some(r) = roughness_override.or_else(|| orm_summary.map(|s| s.mean_roughness)) {
        snap = snap.with_scalar("Roughness", r);
    }

    let metallic_override = if (pod.param_flags & ASE_MAT_HAS_METALLIC_SCALAR) != 0 {
        sanitize_positive_f32(pod.metallic_scalar).map(|v| v.clamp(0.0, 1.0))
    } else {
        None
    };
    if let Some(m) = metallic_override.or_else(|| orm_summary.map(|s| s.mean_metallic)) {
        snap = snap.with_scalar("Metallic", m);
    }

    if let Some(sum) = orm_summary {
        snap = snap.with_scalar("AO", sum.mean_ao);
    }

    let emissive_intensity_override = if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_INTENSITY) != 0 {
        sanitize_positive_f32(pod.emissive_intensity)
    } else {
        None
    };
    if let Some(ei) = emissive_intensity_override {
        snap = snap.with_scalar("EmissiveIntensity", ei);
    }

    let normal_strength_override = if (pod.param_flags & ASE_MAT_HAS_NORMAL_STRENGTH) != 0 {
        sanitize_positive_f32(pod.normal_strength).map(|v| v.clamp(0.0, 4.0))
    } else {
        None
    };
    if let Some(ns) = normal_strength_override {
        snap = snap.with_scalar("NormalStrength", ns);
    }

    let tex_dims_and_fmt = |ptr: u64| -> ([u32; 2], TexturePixelFormat, TextureCompression) {
        if let Some(t) = textures.get(&ptr) {
            (
                [t.pod.mip_size_x.max(t.pod.size_x), t.pod.mip_size_y.max(t.pod.size_y)],
                map_pixel_format_to_bridge(t.pixel_format),
                TextureCompression::from_ue_raw(t.pod.compression_settings),
            )
        } else {
            ([0, 0], TexturePixelFormat::Unknown, TextureCompression::Default)
        }
    };

    let (albedo_dims, albedo_fmt, _) = tex_dims_and_fmt(pod.albedo_texture_ptr);
    if has_albedo && pod.albedo_texture_ptr != 0 {
        snap = snap.with_texture(TextureSlot::new(
            "BaseColor",
            format!("T_ASE_Albedo_{:#x}_D", pod.albedo_texture_ptr),
            pod.albedo_texture_ptr,
            albedo_fmt,
            Some(true),
            albedo_dims[0],
            albedo_dims[1],
        ));
    }

    if has_normal && pod.normal_texture_ptr != 0 {
        let (ndims, nfmt, _) = tex_dims_and_fmt(pod.normal_texture_ptr);
        let n_key = channel_tex_key(pod.normal_texture_ptr, NORMAL_TEX_KEY_BIT, 0);
        snap = snap.with_texture(
            TextureSlot::new(
                "Normal",
                format!("T_ASE_Normal_{:#x}_N", pod.normal_texture_ptr),
                n_key,
                nfmt,
                Some(false),
                ndims[0],
                ndims[1],
            )
            .with_compression(TextureCompression::Normalmap),
        );
    }

    if has_orm && pod.orm_texture_ptr != 0 {
        let (odims, ofmt, _) = tex_dims_and_fmt(pod.orm_texture_ptr);
        let o_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
        snap = snap.with_texture(
            TextureSlot::new(
                "ORM",
                format!("T_ASE_ORM_{:#x}_ORM", pod.orm_texture_ptr),
                o_key,
                ofmt,
                Some(false),
                odims[0],
                odims[1],
            )
            .with_compression(TextureCompression::Masks),
        );
    }

    if has_emissive && pod.emissive_texture_ptr != 0 {
        let (edims, efmt, _) = tex_dims_and_fmt(pod.emissive_texture_ptr);
        let e_key = channel_tex_key(pod.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
        snap = snap.with_texture(TextureSlot::new(
            "Emissive",
            format!("T_ASE_Emissive_{:#x}_E", pod.emissive_texture_ptr),
            e_key,
            efmt,
            Some(true),
            edims[0],
            edims[1],
        ));
    }

    if pod.subsurface_texture_ptr != 0 {
        let (sdims, sfmt, _) = tex_dims_and_fmt(pod.subsurface_texture_ptr);
        snap = snap.with_texture(TextureSlot::new(
            "Subsurface",
            format!("T_ASE_SSS_{:#x}", pod.subsurface_texture_ptr),
            pod.subsurface_texture_ptr,
            sfmt,
            Some(true),
            sdims[0],
            sdims[1],
        ));
    }

    let mut translated = translate_material(&snap);
    let mut flags = translated.feature_flags;
    if has_albedo && pod.albedo_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    }
    if has_normal && pod.normal_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_NORMAL_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_NORMAL_TEX);
    }
    if has_orm && pod.orm_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_ORM_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ORM_TEX);
    }
    if has_emissive && pod.emissive_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    }
    flags.remove(MaterialFeatureFlags::HAS_SUBSURFACE_TEX);
    flags.remove(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX);
    if is_foliage {
        flags.insert(MaterialFeatureFlags::TWO_SIDED_FOLIAGE);
        flags.insert(MaterialFeatureFlags::TWO_SIDED);
        flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
        if translated.gpu.subsurface_color_strength[3] <= 0.01 {
            translated.gpu.subsurface_color_strength = [0.42, 0.62, 0.16, 0.62];
        }
        if has_albedo {
            flags.insert(MaterialFeatureFlags::ALPHA_MASKED);
            flags.insert(MaterialFeatureFlags::ALPHA_TO_COVERAGE);
        }
    }
    translated.feature_flags = flags;
    translated.gpu.flags_and_swizzle[0] = flags.bits();
    translated.gpu.flags_and_swizzle[1] = translated.orm_swizzle.pack_u32();

    let default_roughness = if is_foliage { 0.58 } else { 0.84 };
    let roughness = roughness_override
        .or_else(|| orm_summary.map(|s| s.mean_roughness))
        .unwrap_or(default_roughness)
        .clamp(0.08, 0.98);
    let metallic = metallic_override
        .or_else(|| orm_summary.map(|s| s.mean_metallic))
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let ao = orm_summary.map(|s| s.mean_ao).unwrap_or(1.0);
    let subsurface = if is_foliage || shading_model == ShadingModelKind::TwoSidedFoliage {
        0.62
    } else if shading_model == ShadingModelKind::Subsurface || subsurface_color.is_some() {
        0.35
    } else {
        0.0
    };
    let emissive_intensity = emissive_intensity_override
        .unwrap_or(if has_emissive || emissive_color.is_some() {
            1.0
        } else {
            0.0
        });
    let normal_strength = normal_strength_override.unwrap_or(1.0);

    let info = CachedMaterialInfo {
        blend_mode,
        two_sided,
        opacity_mask_clip: clip,
        base_color,
        albedo_texture_ptr: pod.albedo_texture_ptr,
        has_gpu_texture: has_albedo,
        skip_material,
        is_foliage,
        is_obelisk: false,
        shading_model,
        normal_texture_ptr: pod.normal_texture_ptr,
        normal_vt_layer: None,
        orm_texture_ptr: pod.orm_texture_ptr,
        orm_vt_layer: None,
        orm_layout: OrmChannelLayout::Orm,
        emissive_texture_ptr: pod.emissive_texture_ptr,
        subsurface_texture_ptr: pod.subsurface_texture_ptr,
        has_normal_texture: has_normal,
        has_orm_texture: has_orm,
        has_emissive_texture: has_emissive,
        albedo_dims,
        albedo_is_vt: false,
        color_tint: base_color,
        foliage_tint: if is_foliage { base_color } else { None },
        subsurface_color,
        emissive_color,
        roughness,
        metallic,
        ao,
        subsurface,
        emissive_intensity,
        normal_strength,
        universal_slot,
        universal_flags: translated.feature_flags.bits(),
        orm_swizzle: translated.orm_swizzle,
        gpu_material_bind_key,
    };

    (translated, info)
}

// ---------------------------------------------------------------------------
// 4. Semantic Landscape Weightmap Splat & Heightmap Mesh Synthesis
// ---------------------------------------------------------------------------

#[inline]
const fn fnv1a_64_const(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
        i += 1;
    }
    h
}

/// Classifies an ASE [`AseLandscapeLayerPod`] into one of the 4 canonical semantic terrain
/// channels (`0=DrySand/Pebbles, 1=WetSand, 2=Grass/Dirt, 3=Rock/Cliff/Snow`) using well-known
/// ARK/UE4 FNV-1a layer name hashes first, then `LayerUsageDebugColor` heuristics, then a
/// deterministic slot fallback.
pub(crate) fn classify_ase_landscape_layer_channel(
    layer: &AseLandscapeLayerPod,
    layer_index: usize,
) -> (usize, String) {
    const KNOWN_LAYERS: &[(&str, LandscapeLayerKind)] = &[
        ("Sand", LandscapeLayerKind::DrySand),
        ("sand", LandscapeLayerKind::DrySand),
        ("DrySand", LandscapeLayerKind::DrySand),
        ("BeachSand", LandscapeLayerKind::DrySand),
        ("Beach", LandscapeLayerKind::DrySand),
        ("Pebbles", LandscapeLayerKind::Pebbles),
        ("BeachPebbles", LandscapeLayerKind::Pebbles),
        ("WetSand", LandscapeLayerKind::WetSand),
        ("wet_sand", LandscapeLayerKind::WetSand),
        ("Shoreline", LandscapeLayerKind::WetSand),
        ("Underwater", LandscapeLayerKind::WetSand),
        ("Grass", LandscapeLayerKind::Grass),
        ("grass", LandscapeLayerKind::Grass),
        ("Meadow", LandscapeLayerKind::Grass),
        ("Jungle", LandscapeLayerKind::Grass),
        ("Dirt", LandscapeLayerKind::Dirt),
        ("dirt", LandscapeLayerKind::Dirt),
        ("Mud", LandscapeLayerKind::Dirt),
        ("Soil", LandscapeLayerKind::Dirt),
        ("ForestFloor", LandscapeLayerKind::Dirt),
        ("Rock", LandscapeLayerKind::Rock),
        ("rock", LandscapeLayerKind::Rock),
        ("Cliff", LandscapeLayerKind::Rock),
        ("CliffRock", LandscapeLayerKind::Rock),
        ("Mountain", LandscapeLayerKind::Rock),
        ("Snow", LandscapeLayerKind::Snow),
        ("snow", LandscapeLayerKind::Snow),
    ];
    for &(name, kind) in KNOWN_LAYERS {
        if layer.layer_name_hash == fnv1a_64_const(name) {
            return (kind.semantic_rgba_channel(), name.to_string());
        }
    }

    // Use `ULandscapeLayerInfoObject::LayerUsageDebugColor` when authored to a non-neutral color.
    let [r, g, b, _] = layer.debug_color;
    let valid_color = r.is_finite() && g.is_finite() && b.is_finite();
    let is_neutral_white = (r - 1.0).abs() < 1e-3 && (g - 1.0).abs() < 1e-3 && (b - 1.0).abs() < 1e-3;
    let is_neutral_black = r <= 1e-3 && g <= 1e-3 && b <= 1e-3;
    if valid_color && !is_neutral_white && !is_neutral_black {
        let ch = if g > r * 1.15 && g > b * 1.15 {
            2 // Grass/foliage green
        } else if b > r * 1.15 && b >= g * 0.9 {
            1 // WetSand / shoreline blue-cyan
        } else if r > 0.6 && g > 0.45 && b < 0.45 {
            0 // DrySand warm tan/yellow
        } else {
            3 // Rock/cliff/snow neutral/cool
        };
        return (
            ch,
            format!("ASE_Layer_{layer_index}_{:#x}", layer.layer_name_hash),
        );
    }

    (
        layer_index % 4,
        format!("ASE_Layer_{layer_index}_{:#x}", layer.layer_name_hash),
    )
}

#[inline]
fn sample_rgba8_channel_clamped(
    rgba: &[u8],
    tex_w: usize,
    channel: usize,
    px: f64,
    py: f64,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
) -> f32 {
    let ch = channel.min(3);
    let x0 = (px.floor() as usize).clamp(min_x, max_x);
    let y0 = (py.floor() as usize).clamp(min_y, max_y);
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let fx = (px - x0 as f64).clamp(0.0, 1.0) as f32;
    let fy = (py - y0 as f64).clamp(0.0, 1.0) as f32;

    let at = |x: usize, y: usize| -> f32 {
        let off = (y * tex_w + x) * 4 + ch;
        rgba.get(off).copied().map(f32::from).unwrap_or(0.0) * (1.0 / 255.0)
    };
    let v00 = at(x0, y0);
    let v10 = at(x1, y0);
    let v01 = at(x0, y1);
    let v11 = at(x1, y1);

    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    top + (bot - top) * fy
}

/// Builds a normalized 4-channel semantic landscape weightmap splat (`R=DrySand/Pebbles,
/// G=WetSand, B=Grass/Dirt, A=Rock/Cliff`, `R+G+B+A == 255` at every texel) from an ASE
/// [`AseLandscapeSurfacePod`], its [`AseLandscapeLayerPod`] slice, and resident ASE textures.
pub(crate) fn build_ase_landscape_weightmap_splat(
    surface: &AseLandscapeSurfacePod,
    layers: &[AseLandscapeLayerPod],
    textures: &HashMap<u64, CachedAseTexture>,
) -> Option<CachedAseWeightmapSplat> {
    if layers.is_empty() {
        return None;
    }
    let active_layers = &layers[..layers.len().min(MAX_WEIGHTMAP_LAYERS)];

    // Decode each referenced weightmap texture once.
    let mut decoded_tex: HashMap<u64, (u32, u32, Vec<u8>)> = HashMap::new();
    let mut layer_entries: Vec<(u64, usize, usize, String)> = Vec::with_capacity(active_layers.len());
    for (idx, layer) in active_layers.iter().enumerate() {
        let tex_ptr = if layer.weightmap_texture_ptr != 0 {
            layer.weightmap_texture_ptr
        } else {
            surface
                .weightmap_texture_ptrs
                .get(layer.texture_index as usize)
                .copied()
                .unwrap_or(0)
        };
        let (sem_ch, name) = classify_ase_landscape_layer_channel(layer, idx);
        if tex_ptr != 0 && !decoded_tex.contains_key(&tex_ptr) {
            if let Some(cached) = textures.get(&tex_ptr) {
                if let Some(mip) = cached.as_mip_data() {
                    if let Some(rgba) = decode_mip_to_rgba8(&mip) {
                        decoded_tex.insert(tex_ptr, (mip.width, mip.height, rgba));
                    }
                }
            }
        }
        layer_entries.push((tex_ptr, usize::from(layer.texture_channel.min(3)), sem_ch, name));
    }

    let readable_texture_count = decoded_tex.len() as u32;
    if readable_texture_count == 0 {
        return None;
    }

    let first_dim = decoded_tex
        .values()
        .next()
        .map(|&(w, h, _)| w.max(h))
        .unwrap_or(64);
    let comp_quads = if surface.component_size_quads > 0 {
        surface.component_size_quads as u32
    } else {
        first_dim.saturating_sub(1).max(1)
    };
    let out_dim = (comp_quads + 1).clamp(2, 256);
    let num_sub = surface.num_subsections.max(1) as usize;
    let sub_quads = if surface.subsection_size_quads > 0 {
        surface.subsection_size_quads as usize
    } else {
        (comp_quads as usize / num_sub).max(1)
    };
    let has_valid_scale_bias = surface.weightmap_scale_bias.iter().all(|v| v.is_finite())
        && surface.weightmap_scale_bias[0] > 0.0
        && surface.weightmap_scale_bias[1] > 0.0;

    let mut semantic_splat_rgba8 = vec![0u8; (out_dim as usize) * (out_dim as usize) * 4];
    let inv_max = 1.0 / f64::from((out_dim - 1).max(1));
    for y in 0..out_dim {
        let v_norm = f64::from(y) * inv_max;
        let qy = v_norm * f64::from(comp_quads);
        for x in 0..out_dim {
            let u_norm = f64::from(x) * inv_max;
            let qx = u_norm * f64::from(comp_quads);
            let mut sem_w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            for &(tex_ptr, src_ch, sem_ch, _) in &layer_entries {
                let Some((tw, th, rgba)) = decoded_tex.get(&tex_ptr) else {
                    continue;
                };
                let (px, py, min_x, max_x, min_y, max_y) = if has_valid_scale_bias {
                    map_weightmap_subsection_texel(
                        qx,
                        qy,
                        sub_quads,
                        num_sub,
                        surface.weightmap_scale_bias,
                        surface.weightmap_subsection_offset,
                        *tw as usize,
                        *th as usize,
                    )
                } else {
                    let mx = (*tw as usize).saturating_sub(1);
                    let my = (*th as usize).saturating_sub(1);
                    (u_norm * mx as f64, v_norm * my as f64, 0, mx, 0, my)
                };
                let w = sample_rgba8_channel_clamped(
                    rgba,
                    *tw as usize,
                    src_ch,
                    px,
                    py,
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                );
                sem_w[sem_ch] += w;
            }
            let q = quantize_normalized_weights_u8(&sem_w, 4);
            let off = ((y as usize) * (out_dim as usize) + (x as usize)) * 4;
            semantic_splat_rgba8[off] = q[0];
            semantic_splat_rgba8[off + 1] = q[1];
            semantic_splat_rgba8[off + 2] = q[2];
            semantic_splat_rgba8[off + 3] = q[3];
        }
    }

    let layer_names = layer_entries.into_iter().map(|(_, _, _, n)| n).collect();
    Some(CachedAseWeightmapSplat {
        width: out_dim,
        height: out_dim,
        semantic_splat_rgba8,
        layer_names,
        readable_texture_count,
        gpu_uploaded: false,
    })
}

/// Builds a `LiveVertex` terrain mesh from a resident ASE heightmap texture (`BGRA8` / `RGBA8` / `G16`)
/// using UE4/UE5's identical 16-bit height encoding `(h16 - 32768) / 128`.
fn build_ase_landscape_heightmap_mesh(
    surface: &AseLandscapeSurfacePod,
    textures: &HashMap<u64, CachedAseTexture>,
) -> Option<(Vec<LiveVertex>, Vec<u32>, [f32; 3], [f32; 3])> {
    let cached = textures.get(&surface.heightmap_texture_ptr)?;
    let mip = cached.as_mip_data()?;
    if !matches!(
        mip.format,
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 | PixelFormatKind::G16
    ) {
        return None;
    }
    let w = mip.width as usize;
    let h = mip.height as usize;
    let bpp = if mip.format == PixelFormatKind::G16 { 2 } else { 4 };
    if w < 2 || h < 2 || mip.bytes.len() < w * h * bpp {
        return None;
    }

    let comp_quads = surface.component_size_quads.clamp(1, 255) as usize;
    let step = (comp_quads / 64).max(1);
    let mut coords: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *coords.last().unwrap_or(&0) != comp_quads {
        coords.push(comp_quads);
    }
    let n = coords.len();
    let has_sb = surface.heightmap_scale_bias.iter().all(|v| v.is_finite())
        && surface.heightmap_scale_bias[0] > 0.0
        && surface.heightmap_scale_bias[1] > 0.0;

    let sample_h = |qx: usize, qy: usize| -> f32 {
        let (tx, ty) = if has_sb {
            let u = (qx as f64) * surface.heightmap_scale_bias[0] + surface.heightmap_scale_bias[2];
            let v = (qy as f64) * surface.heightmap_scale_bias[1] + surface.heightmap_scale_bias[3];
            (
                ((u * w as f64).floor() as isize).clamp(0, (w - 1) as isize) as usize,
                ((v * h as f64).floor() as isize).clamp(0, (h - 1) as isize) as usize,
            )
        } else {
            (
                (qx * (w - 1)) / comp_quads,
                (qy * (h - 1)) / comp_quads,
            )
        };
        let h16 = match mip.format {
            PixelFormatKind::Bgra8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off + 2]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::Rgba8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::G16 => {
                let off = (ty * w + tx) * 2;
                u16::from_le_bytes([mip.bytes[off], mip.bytes[off + 1]])
            }
            _ => 32768,
        };
        (f32::from(h16) - 32768.0) * (1.0 / 128.0)
    };

    let mut positions = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &qy in &coords {
        for &qx in &coords {
            let z = sample_h(qx, qy);
            let p = [qx as f32, qy as f32, z];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (surface.section_base_x as f32 + qx as f32) * 0.25,
                (surface.section_base_y as f32 + qy as f32) * 0.25,
            ]);
        }
    }

    let mut verts = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(n - 1);
        let dy = (coords[y1] - coords[y0]).max(1) as f32;
        for ix in 0..n {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(n - 1);
            let dx = (coords[x1] - coords[x0]).max(1) as f32;
            let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / dx;
            let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / dy;
            let mut nrm = [-dz_dx, -dz_dy, 1.0f32];
            let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
            if len > 1e-6 {
                nrm[0] /= len;
                nrm[1] /= len;
                nrm[2] /= len;
            } else {
                nrm = [0.0, 0.0, 1.0];
            }
            verts.push(LiveVertex {
                pos: positions[iy * n + ix],
                normal: nrm,
                uv: uvs[iy * n + ix],
                tangent: ark_ue_bridge::live_mesh::orthonormal_tangent(nrm),
            });
        }
    }

    let mut indices = Vec::with_capacity((n - 1) * (n - 1) * 6);
    for iy in 0..(n - 1) {
        for ix in 0..(n - 1) {
            let i00 = (iy * n + ix) as u32;
            let i10 = i00 + 1;
            let i01 = ((iy + 1) * n + ix) as u32;
            let i11 = i01 + 1;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    let center = std::array::from_fn(|k| 0.5 * (min_local[k] + max_local[k]));
    let extent = std::array::from_fn(|k| 0.5 * (max_local[k] - min_local[k]));
    Some((verts, indices, center, extent))
}

// ---------------------------------------------------------------------------
// 5. UE 4.5 `AseSkeletalLod0Pod` GPU-Skin Vertex & Index Buffer Decoder
// ---------------------------------------------------------------------------

/// Decodes PDB-verified UE 4.5 `TGPUSkinVertexBase<0|1>` + `FMultiSizeIndexContainer` buffers
/// referenced by [`AseSkeletalLod0Pod`] into `LiveSkinnedVertex` + `u32` indices for GPU skinning.
pub(crate) fn decode_ase_skeletal_lod0<R: MemoryReader>(
    reader: &R,
    lod: &AseSkeletalLod0Pod,
) -> Option<(Vec<LiveSkinnedVertex>, Vec<u32>, [f32; 3], [f32; 3])> {
    if lod.vertex_data_ptr == 0
        || lod.index_data_ptr == 0
        || lod.num_vertices == 0
        || lod.index_count < 3
        || !matches!(lod.index_stride, 2 | 4)
    {
        return None;
    }
    let extra = lod.extra_bone_influences != 0;
    let pos_off: usize = if extra { 24 } else { 16 };
    let uv_off: usize = pos_off + 12;
    let uv_elem_bytes: usize = if lod.full_precision_uvs != 0 { 8 } else { 4 };
    let stride = lod.vertex_stride as usize;
    if stride < uv_off {
        return None;
    }

    let vcount = (lod.num_vertices as usize).min(65_536);
    let vb_bytes = vcount.checked_mul(stride)?;
    let mut raw_vb = vec![0u8; vb_bytes];
    if !reader.read_bytes(lod.vertex_data_ptr, &mut raw_vb) {
        return None;
    }

    let icount = ((lod.index_count as usize) / 3) * 3;
    let ib_bytes = icount.checked_mul(lod.index_stride as usize)?;
    let mut raw_ib = vec![0u8; ib_bytes];
    if !reader.read_bytes(lod.index_data_ptr, &mut raw_ib) {
        return None;
    }

    let mut indices = Vec::with_capacity(icount);
    if lod.index_stride == 2 {
        for chunk in raw_ib.chunks_exact(2) {
            let idx = u32::from(u16::from_le_bytes([chunk[0], chunk[1]]));
            if (idx as usize) >= vcount {
                return None;
            }
            indices.push(idx);
        }
    } else {
        for chunk in raw_ib.chunks_exact(4) {
            let idx = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if (idx as usize) >= vcount {
                return None;
            }
            indices.push(idx);
        }
    }

    let has_uv0 = lod.num_tex_coords > 0 && stride >= uv_off + uv_elem_bytes;
    let mut vertices = Vec::with_capacity(vcount);
    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];

    for v in 0..vcount {
        let base = v * stride;
        let sl = &raw_vb[base..base + stride];

        // UE 4.5 `FPackedNormal` (`TangentZ` at +0x04): uint8 bias-128 -> `[-1, 1]`.
        let mut nrm = [
            f32::from(sl[4]) * (1.0 / 127.5) - 1.0,
            f32::from(sl[5]) * (1.0 / 127.5) - 1.0,
            f32::from(sl[6]) * (1.0 / 127.5) - 1.0,
        ];
        let nlen = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
        if nlen > 1e-4 && nlen.is_finite() {
            nrm[0] /= nlen;
            nrm[1] /= nlen;
            nrm[2] /= nlen;
        } else {
            nrm = [0.0, 0.0, 1.0];
        }

        // Skinning influences: 4-bone (`+8..+12`, `+12..+16`) or 8-bone (`+8..+16`, `+16..+24`).
        let (joints, weights) = if !extra {
            let j = [
                u32::from(sl[8]),
                u32::from(sl[9]),
                u32::from(sl[10]),
                u32::from(sl[11]),
            ];
            let mut w = [
                f32::from(sl[12]) * (1.0 / 255.0),
                f32::from(sl[13]) * (1.0 / 255.0),
                f32::from(sl[14]) * (1.0 / 255.0),
                f32::from(sl[15]) * (1.0 / 255.0),
            ];
            let sum = w[0] + w[1] + w[2] + w[3];
            if sum > 1e-5 {
                let inv = 1.0 / sum;
                for x in &mut w {
                    *x *= inv;
                }
            } else {
                w = [1.0, 0.0, 0.0, 0.0];
            }
            (j, w)
        } else {
            // Select top-4 strongest weights from 8 influences and renormalize.
            let mut pairs: [(u8, u8); 8] = core::array::from_fn(|k| (sl[8 + k], sl[16 + k]));
            pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1));
            let j = [
                u32::from(pairs[0].0),
                u32::from(pairs[1].0),
                u32::from(pairs[2].0),
                u32::from(pairs[3].0),
            ];
            let mut w = [
                f32::from(pairs[0].1) * (1.0 / 255.0),
                f32::from(pairs[1].1) * (1.0 / 255.0),
                f32::from(pairs[2].1) * (1.0 / 255.0),
                f32::from(pairs[3].1) * (1.0 / 255.0),
            ];
            let sum = w[0] + w[1] + w[2] + w[3];
            if sum > 1e-5 {
                let inv = 1.0 / sum;
                for x in &mut w {
                    *x *= inv;
                }
            } else {
                w = [1.0, 0.0, 0.0, 0.0];
            }
            (j, w)
        };

        let pos = [
            f32::from_le_bytes(sl[pos_off..pos_off + 4].try_into().ok()?),
            f32::from_le_bytes(sl[pos_off + 4..pos_off + 8].try_into().ok()?),
            f32::from_le_bytes(sl[pos_off + 8..pos_off + 12].try_into().ok()?),
        ];
        if !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        for k in 0..3 {
            min_p[k] = min_p[k].min(pos[k]);
            max_p[k] = max_p[k].max(pos[k]);
        }

        let uv = if has_uv0 {
            if lod.full_precision_uvs != 0 {
                let u = f32::from_le_bytes(sl[uv_off..uv_off + 4].try_into().ok()?);
                let v_coord = f32::from_le_bytes(sl[uv_off + 4..uv_off + 8].try_into().ok()?);
                [
                    if u.is_finite() { u } else { 0.0 },
                    if v_coord.is_finite() { v_coord } else { 0.0 },
                ]
            } else {
                let u = f16_to_f32(u16::from_le_bytes([sl[uv_off], sl[uv_off + 1]]));
                let v_coord = f16_to_f32(u16::from_le_bytes([sl[uv_off + 2], sl[uv_off + 3]]));
                [u, v_coord]
            }
        } else {
            [0.0, 0.0]
        };

        vertices.push(LiveSkinnedVertex {
            pos,
            normal: nrm,
            uv,
            tangent: ark_ue_bridge::live_mesh::orthonormal_tangent(nrm),
            joints,
            weights,
        });
    }

    let center = if min_p[0].is_finite() {
        std::array::from_fn(|k| 0.5 * (min_p[k] + max_p[k]))
    } else {
        lod.mesh_origin
    };
    let extent = if min_p[0].is_finite() {
        std::array::from_fn(|k| 0.5 * (max_p[k] - min_p[k]))
    } else {
        lod.mesh_extension
    };
    Some((vertices, indices, center, extent))
}

// ---------------------------------------------------------------------------
// 6. `LiveState` integration: ingestion, GPU sync, and ASE skeletal evaluation
// ---------------------------------------------------------------------------

impl LiveState {
    #[inline]
    pub(crate) fn is_ase_engine(&self) -> bool {
        self.telemetry.engine_flavor == ark_vk_renderer::scene_abi::EngineFlavor::AseUe45 as u32
    }

    #[inline]
    pub(crate) fn has_ase_parity_skeletal(&self) -> bool {
        self.ase_parity.active && (!self.ase_parity.skeletal_palettes.is_empty() || self.is_ase_engine())
    }

    /// Ingests validated `'ARKP'` v1 parity payloads (materials, resident texture mips, landscape
    /// surfaces/layers, skeletal bone palettes, and skeletal LOD0 descriptors) into `LiveState`.
    ///
    /// Runs cleanly both with a live Vulkan `LiveBackend` (uploading textures, `UniversalMaterialGpu`
    /// bindings, and landscape weightmaps immediately) and offline without GPU (populating all CPU
    /// caches & parity audit metadata and marking `gpu_sync_needed` for deferred upload).
    pub(crate) fn ingest_ase_parity(&mut self, pending: &mut PendingAseParityUpdate) {
        if !pending.has_parity {
            return;
        }
        self.ase_parity.active = true;

        // 1. Ingest resident ASE texture mips (`AseTextureMipPod` + `texture_bytes`).
        let mut new_textures = false;
        for tex in &pending.textures {
            if tex.texture_ptr == 0 {
                continue;
            }
            let start = tex.byte_offset as usize;
            let end = start.saturating_add(tex.byte_len as usize);
            let slice = if end <= pending.texture_bytes.len() && tex.byte_len > 0 {
                &pending.texture_bytes[start..end]
            } else {
                &[]
            };
            let should_update = match self.ase_parity.textures.get(&tex.texture_ptr) {
                None => true,
                Some(existing) => {
                    (existing.bytes.is_empty() && !slice.is_empty())
                        || (slice.len() > existing.bytes.len()
                            && tex.mip_size_x >= existing.pod.mip_size_x)
                }
            };
            if should_update {
                self.ase_parity.textures.insert(
                    tex.texture_ptr,
                    CachedAseTexture {
                        pod: *tex,
                        pixel_format: map_ue45_pixel_format(tex.pixel_format),
                        bytes: slice.to_vec(),
                    },
                );
                // Allow newly arrived higher-res bytes to re-upload cleanly.
                self.ase_parity.uploaded_tex_keys.remove(&tex.texture_ptr);
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, NORMAL_TEX_KEY_BIT, 0));
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, ORM_TEX_KEY_BIT, 0));
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, EMISSIVE_TEX_KEY_BIT, 0));
                new_textures = true;
            }
        }

        // 2. Ingest ASE PBR materials -> `ark_material_bridge::translate_material` -> `material_table` + `materials`.
        for mat in &pending.materials {
            if mat.material_ptr == 0 {
                continue;
            }
            let changed = self
                .ase_parity
                .raw_materials
                .get(&mat.material_ptr)
                .is_none_or(|prev| prev != mat);
            if changed || new_textures || !self.materials.contains_key(&mat.material_ptr) {
                self.ase_parity.raw_materials.insert(mat.material_ptr, *mat);
                self.ase_parity.gpu_bound_materials.remove(&mat.material_ptr);
                self.ingest_single_ase_material(*mat);
            }
        }

        // 3. Ingest ASE landscape surfaces & layers -> semantic 4-channel weightmap splats.
        for surf in &pending.landscape_surfaces {
            if surf.component_ptr == 0 {
                continue;
            }
            self.ase_parity
                .landscape_surfaces
                .insert(surf.component_ptr, *surf);
            let l_start = surf.layer_offset as usize;
            let l_end = l_start.saturating_add(surf.layer_count as usize);
            let layers = if l_end <= pending.landscape_layers.len() {
                &pending.landscape_layers[l_start..l_end]
            } else {
                &[]
            };
            let needs_splat = new_textures
                || !self
                    .ase_parity
                    .landscape_weightmaps
                    .contains_key(&surf.component_ptr);
            if needs_splat {
                if let Some(splat) =
                    build_ase_landscape_weightmap_splat(surf, layers, &self.ase_parity.textures)
                {
                    let tile_audit_key = format!(
                        "LandscapeTile_X{}_Y{}",
                        surf.section_base_x, surf.section_base_y
                    );
                    if !self
                        .ase_parity
                        .landscape_weightmaps
                        .contains_key(&surf.component_ptr)
                    {
                        self.weightmap_tiles_real = self.weightmap_tiles_real.saturating_add(1);
                    }
                    self.landscape_audit_meta.insert(
                        surf.component_ptr,
                        LandscapeTileAuditMeta {
                            tile_key: tile_audit_key,
                            weightmap_source: WeightmapSource::RealUeWeightmap,
                            layer_names: splat.layer_names.clone(),
                            missing_layer_textures: Vec::new(),
                            ue_grass_varieties: 0,
                            ue_foliage_instances: 0,
                        },
                    );
                    self.landscape_weightmap_synced
                        .insert(surf.component_ptr, surf.heightmap_texture_ptr);
                    self.ase_parity
                        .landscape_weightmaps
                        .insert(surf.component_ptr, splat);
                    self.ase_parity.gpu_sync_needed = true;
                }
            }
        }

        // 4. Ingest live animated skeletal bone palettes (`AseSkeletalSkinningPod` + `AseBoneMatrixPod`).
        if !pending.skeletal_skins.is_empty() {
            self.ase_parity.skeletal_palettes.clear();
            for skin in &pending.skeletal_skins {
                if skin.component_ptr == 0 {
                    continue;
                }
                let start = skin.bone_matrix_offset as usize;
                let end = start.saturating_add(skin.bone_matrix_count as usize);
                if end > pending.skeletal_bones.len() {
                    continue;
                }
                let bones: Vec<LiveBoneMatrix> = pending.skeletal_bones[start..end]
                    .iter()
                    .map(|m| m.to_live_bone_matrix())
                    .collect();
                self.ase_parity.skeletal_palettes.insert(
                    skin.component_ptr,
                    CachedAseSkeletalPalette {
                        skeletal_mesh_ptr: skin.skeletal_mesh_ptr,
                        source_kind: skin.source_kind,
                        has_inv_bind_matrices: skin.has_inv_bind_matrices != 0,
                        bones,
                    },
                );
            }
        }

        // 5. Ingest skeletal LOD0 buffer descriptors (`AseSkeletalLod0Pod`).
        for lod in &pending.skeletal_lods {
            if lod.skeletal_mesh_ptr == 0 {
                continue;
            }
            let changed = self
                .ase_parity
                .skeletal_lods
                .get(&lod.skeletal_mesh_ptr)
                .is_none_or(|prev| {
                    prev.vertex_data_ptr != lod.vertex_data_ptr
                        || prev.index_data_ptr != lod.index_data_ptr
                        || prev.num_vertices != lod.num_vertices
                        || prev.index_count != lod.index_count
                });
            if changed {
                self.ase_parity
                    .skeletal_lods
                    .insert(lod.skeletal_mesh_ptr, *lod);
                self.ase_parity
                    .skeletal_lods_decoded
                    .remove(&lod.skeletal_mesh_ptr);
                self.ase_parity.gpu_sync_needed = true;
            }
        }

        if new_textures || !pending.materials.is_empty() {
            self.ase_parity.gpu_sync_needed = true;
        }
        pending.has_parity = false;
    }

    fn ingest_single_ase_material(&mut self, pod: AseMaterialPbrPod) {
        if self.material_table.is_empty() {
            self.material_table = new_material_table_with_sentinel();
        }
        let has_albedo = self
            .ase_parity
            .textures
            .get(&pod.albedo_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_normal = self
            .ase_parity
            .textures
            .get(&pod.normal_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_orm = self
            .ase_parity
            .textures
            .get(&pod.orm_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_emissive = self
            .ase_parity
            .textures
            .get(&pod.emissive_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());

        let orm_summary = if has_orm {
            let gpu_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
            if let Some(&cached) = self.orm_summaries.get(&gpu_key) {
                Some(cached)
            } else if let Some(mip) = self
                .ase_parity
                .textures
                .get(&pod.orm_texture_ptr)
                .and_then(CachedAseTexture::as_mip_data)
            {
                let sum = summarize_orm_mip(&mip, OrmChannelLayout::Orm);
                if let Some(s) = sum {
                    self.orm_summaries.insert(gpu_key, s);
                }
                sum
            } else {
                None
            }
        } else {
            None
        };

        let emissive_mean = if has_emissive && (pod.param_flags & ASE_MAT_HAS_EMISSIVE_COLOR) == 0 {
            self.ase_parity
                .textures
                .get(&pod.emissive_texture_ptr)
                .and_then(CachedAseTexture::as_mip_data)
                .and_then(|mip| summarize_emissive_mip(&mip))
        } else {
            None
        };

        let bind_key = if map_ue45_blend_mode(pod.blend_mode) == BlendModeKind::Translucent {
            0
        } else {
            material_bind_key(pod.material_ptr)
        };
        let (translated, mut info) = translate_ase_material_pod(
            &pod,
            &self.ase_parity.textures,
            orm_summary,
            emissive_mean,
            has_albedo,
            has_normal,
            has_orm,
            has_emissive,
            0,
            bind_key,
        );
        let slot = self.material_table.insert(pod.material_ptr, translated.gpu);
        info.universal_slot = slot.0;
        self.materials.insert(pod.material_ptr, info);
    }

    /// Synchronizes all pending ASE parity textures, material bind groups, landscape heightmap/weightmap
    /// splats, and skeletal LOD0 vertex/index buffers onto `LiveBackend` once initialized (zero steady-state work).
    pub(crate) fn sync_ase_parity_to_gpu<R: MemoryReader>(&mut self, reader: &R) {
        if !self.ase_parity.active || !self.ase_parity.gpu_sync_needed {
            return;
        }

        // 1. Decode any pending ASE skeletal LOD0 buffers into `self.skeletal_meshes` & upload to GPU.
        let pending_lods: Vec<AseSkeletalLod0Pod> = self
            .ase_parity
            .skeletal_lods
            .values()
            .filter(|lod| !self.ase_parity.skeletal_lods_decoded.contains(&lod.skeletal_mesh_ptr))
            .copied()
            .collect();
        for lod in pending_lods {
            self.ase_parity
                .skeletal_lods_decoded
                .insert(lod.skeletal_mesh_ptr);
            if let Some((verts, indices, center, extent)) = decode_ase_skeletal_lod0(reader, &lod) {
                let radius =
                    (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
                let num_tris = (indices.len() / 3) as u32;
                if let Some(backend) = self.backend.as_mut() {
                    backend.upload_skinned_mesh(
                        lod.skeletal_mesh_ptr | SKELETAL_KEY_BIT,
                        &verts,
                        &indices,
                    );
                }
                let meta = CachedMeshMeta {
                    center,
                    extent,
                    radius,
                    near_sections: vec![MeshSection {
                        material_index: 0,
                        first_index: 0,
                        num_triangles: num_tris,
                    }],
                    mid_sections: None,
                    far_sections: None,
                    material_ptrs: Vec::new(),
                    mesh_name: format!("ASE_SkelMesh_{:#x}", lod.skeletal_mesh_ptr),
                    skip_as_volume: false,
                    is_water_plane: false,
                    is_hlod: false,
                    is_underwater_prop: false,
                    is_foliage_name: false,
                    is_rock_name: false,
                    is_bark_name: false,
                    is_obelisk_name: false,
                    has_tangents: true,
                };
                self.skeletal_meshes.insert(
                    lod.skeletal_mesh_ptr,
                    Some(CachedSkeletalMeta {
                        meta,
                        inv_bind_matrices: Vec::new(),
                        has_skin_weights: true,
                        is_fpv_arms: false,
                    }),
                );
            }
        }

        // 2. Synthesize ASE landscape heightmap meshes when resident heightmap bytes are available.
        let landscape_surfaces: Vec<AseLandscapeSurfacePod> = self
            .ase_parity
            .landscape_surfaces
            .values()
            .copied()
            .collect();
        for surf in &landscape_surfaces {
            if !self.landscape_tiles.contains_key(&surf.component_ptr)
                && surf.heightmap_texture_ptr != 0
            {
                if let Some((verts, indices, center, extent)) =
                    build_ase_landscape_heightmap_mesh(surf, &self.ase_parity.textures)
                {
                    if let Some(backend) = self.backend.as_mut() {
                        backend.upload_mesh(
                            surf.component_ptr | LANDSCAPE_KEY_BIT,
                            &verts,
                            &indices,
                        );
                    }
                    self.landscape_tiles.insert(
                        surf.component_ptr,
                        Some(CachedLandscapeTile {
                            heightmap_texture_ptr: surf.heightmap_texture_ptr,
                            is_chaos_heightfield: false,
                            has_far_mesh: false,
                            local_center: center,
                            local_extent: extent,
                        }),
                    );
                }
            }
        }

        // Remaining steps require an initialized Vulkan `LiveBackend`.
        if self.backend.is_none() {
            return;
        }

        // 3. Upload resident ASE PBR channel textures (Albedo, Normal, ORM, Emissive) & register material bindings.
        let mat_pods: Vec<AseMaterialPbrPod> = self
            .ase_parity
            .raw_materials
            .values()
            .filter(|m| !self.ase_parity.gpu_bound_materials.contains(&m.material_ptr))
            .copied()
            .collect();
        for pod in mat_pods {
            let albedo_ok = self.upload_ase_channel_texture(pod.albedo_texture_ptr, AseTexRole::Albedo);
            let normal_key = channel_tex_key(pod.normal_texture_ptr, NORMAL_TEX_KEY_BIT, 0);
            let normal_ok = self.upload_ase_channel_texture(pod.normal_texture_ptr, AseTexRole::Normal);
            let orm_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
            let orm_ok = self.upload_ase_channel_texture(pod.orm_texture_ptr, AseTexRole::Orm);
            let emissive_key = channel_tex_key(pod.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
            let emissive_ok =
                self.upload_ase_channel_texture(pod.emissive_texture_ptr, AseTexRole::Emissive);

            if let Some(info) = self.materials.get_mut(&pod.material_ptr) {
                info.has_gpu_texture = albedo_ok;
                info.has_normal_texture = normal_ok;
                info.has_orm_texture = orm_ok;
                info.has_emissive_texture = emissive_ok;
                if !info.skip_material {
                    let bind_key = material_bind_key(pod.material_ptr);
                    if let Some(backend) = self.backend.as_mut() {
                        backend.register_material_binding(
                            bind_key,
                            LiveMaterialBinding {
                                material_slot: info.universal_slot,
                                feature_flags: info.universal_flags,
                                albedo_tex_key: if albedo_ok { pod.albedo_texture_ptr } else { 0 },
                                normal_tex_key: if normal_ok { normal_key } else { 0 },
                                orm_tex_key: if orm_ok { orm_key } else { 0 },
                                emissive_tex_key: if emissive_ok { emissive_key } else { 0 },
                            },
                        );
                    }
                    info.gpu_material_bind_key = bind_key;
                }
            }
            self.ase_parity.gpu_bound_materials.insert(pod.material_ptr);
        }

        // 4. Upload any standalone resident ASE textures not referenced by a material slot.
        let standalone_tex_ptrs: Vec<(u64, u8, u32)> = self
            .ase_parity
            .textures
            .values()
            .filter(|t| !t.bytes.is_empty() && t.pixel_format.is_some())
            .map(|t| (t.pod.texture_ptr, t.pod.compression_settings, t.pod.pixel_format))
            .collect();
        for (ptr, comp, pf) in standalone_tex_ptrs {
            let role = if comp == 1 || pf == 23 {
                AseTexRole::Normal
            } else if comp == 2 {
                AseTexRole::Orm
            } else {
                AseTexRole::Albedo
            };
            let _ = self.upload_ase_channel_texture(ptr, role);
        }

        // 5. Upload semantic 4-channel landscape weightmap splat textures to `LiveBackend`.
        if let Some(backend) = self.backend.as_mut() {
            for (&comp_ptr, splat) in &mut self.ase_parity.landscape_weightmaps {
                if !splat.gpu_uploaded {
                    let tile_key = comp_ptr | LANDSCAPE_KEY_BIT;
                    if backend.upload_landscape_weightmap(
                        tile_key,
                        splat.width,
                        splat.height,
                        &splat.semantic_splat_rgba8,
                    ) {
                        splat.gpu_uploaded = true;
                    }
                }
            }
        }

        self.ase_parity.gpu_sync_needed = false;
    }

    fn upload_ase_channel_texture(&mut self, tex_ptr: u64, role: AseTexRole) -> bool {
        if tex_ptr == 0 {
            return false;
        }
        let gpu_key = match role {
            AseTexRole::Albedo => tex_ptr,
            AseTexRole::Normal => channel_tex_key(tex_ptr, NORMAL_TEX_KEY_BIT, 0),
            AseTexRole::Orm => channel_tex_key(tex_ptr, ORM_TEX_KEY_BIT, 0),
            AseTexRole::Emissive => channel_tex_key(tex_ptr, EMISSIVE_TEX_KEY_BIT, 0),
        };
        if self.ase_parity.uploaded_tex_keys.contains(&gpu_key) {
            return self
                .backend
                .as_ref()
                .is_some_and(|b| b.has_texture(gpu_key));
        }
        let Some(mip) = self
            .ase_parity
            .textures
            .get(&tex_ptr)
            .and_then(CachedAseTexture::as_mip_data)
        else {
            return false;
        };
        let Some(backend) = self.backend.as_mut() else {
            return false;
        };
        let uploaded = match role {
            AseTexRole::Albedo => {
                let mut ok = false;
                if let Some(live_fmt) = map_albedo_pixel_format(mip.format) {
                    ok = backend.upload_texture(
                        gpu_key,
                        LiveTextureUpload {
                            width: mip.width,
                            height: mip.height,
                            format: live_fmt,
                            bytes: &mip.bytes,
                        },
                    );
                }
                if !ok {
                    if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                        ok = backend.upload_texture(
                            gpu_key,
                            LiveTextureUpload {
                                width: mip.width,
                                height: mip.height,
                                format: LiveTextureFormat::Rgba8Srgb,
                                bytes: &rgba8,
                            },
                        );
                    }
                }
                ok
            }
            AseTexRole::Normal => decode_normal_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Unorm,
                        bytes: &rgba8,
                    },
                )
            }),
            AseTexRole::Orm => decode_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Unorm,
                        bytes: &rgba8,
                    },
                )
            }),
            AseTexRole::Emissive => decode_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Srgb,
                        bytes: &rgba8,
                    },
                )
            }),
        };
        if uploaded {
            self.ase_parity.uploaded_tex_keys.insert(gpu_key);
        }
        uploaded
    }

    /// Evaluates visible ASE GPU-skinned skeletal draws using pre-extracted `'ARKP'` bone palettes
    /// (`AseSkeletalSkinningPod` + `AseBoneMatrixPod`), avoiding any UE 5.8 raw memory reads while
    /// feeding the exact same `LiveSkinnedInstance` / `LiveSkinnedDraw` / `LiveBoneMatrix` pipeline.
    pub(crate) fn evaluate_ase_skeletal_draws(
        &self,
        camera: CameraSnapshot,
        frustum: &FrustumPlanes6,
        sun_frustum: &FrustumPlanes6,
        skinned_instances: &mut Vec<LiveSkinnedInstance>,
        skinned_draws: &mut Vec<LiveSkinnedDraw>,
        bone_matrices: &mut Vec<LiveBoneMatrix>,
    ) -> (u32, u32, u32) {
        let mut skeletal_input_count = 0u32;
        let mut skeletal_drawn = 0u32;
        let mut behind_shadow_drawn = 0u32;

        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            skeletal_input_count = skeletal_input_count.saturating_add(1);
            let owner_no_see = (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0;
            let only_owner_see = (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0;

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };
            let rows = transform_rows(pod.transform, camera.origin);
            let (wc, we, radius) = world_aabb(rows, skel_meta.meta.center, skel_meta.meta.extent);
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];

            if owner_no_see && dist_sq < 250.0 * 250.0 {
                continue;
            }
            let is_fpv_arms = only_owner_see || skel_meta.is_fpv_arms;
            let near_bound = radius + 50.0;
            if !is_fpv_arms
                && dist_sq <= near_bound * near_bound
                && contains_camera(rows, skel_meta.meta.center, skel_meta.meta.extent)
            {
                continue;
            }
            let in_cam = is_fpv_arms
                || frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            let in_sun = !is_fpv_arms
                && dist_sq <= SHADOW_CASCADE_DIST_SQ
                && radius >= 60.0
                && sun_frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            if !in_cam && !in_sun {
                continue;
            }
            if in_cam
                && !is_fpv_arms
                && dist_sq > 250_000.0
                && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ
            {
                continue;
            }

            let bone_base = bone_matrices.len() as u32;
            let bone_count = if is_fpv_arms || dist_sq <= SKEL_SKIN_MAX_DIST_SQ {
                if let Some(pal) = self.ase_parity.skeletal_palettes.get(&pod.component_ptr) {
                    if !pal.bones.is_empty() {
                        bone_matrices.extend_from_slice(&pal.bones);
                        pal.bones.len() as u32
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                0
            };

            let mesh_key = pod.skinned_asset_ptr | SKELETAL_KEY_BIT;
            let cast_shadow = !is_fpv_arms && dist_sq <= SHADOW_CASCADE_DIST_SQ;
            let shadow_only = !in_cam;

            let mut emitted_any = false;
            for sec in &skel_meta.meta.near_sections {
                let mat_ptr = skel_meta
                    .meta
                    .material_ptrs
                    .get(sec.material_index as usize)
                    .copied()
                    .unwrap_or(0);
                let mat_info = self.materials.get(&mat_ptr);
                if mat_info.is_some_and(|m| m.skip_material) {
                    continue;
                }
                let (inst, alpha_masked, two_sided, tex_key) =
                    build_instance_shading(rows, &skel_meta.meta, mat_info, false);
                let inst_idx = skinned_instances.len() as u32;
                skinned_instances.push(LiveSkinnedInstance {
                    rows: inst.rows,
                    tint: inst.tint,
                    material_params: inst.material_params,
                    bone_base,
                    bone_count,
                    _pad: [0; 2],
                });
                skinned_draws.push(LiveSkinnedDraw {
                    mesh_key,
                    texture_key: tex_key,
                    indices: sec.first_index..(sec.first_index + sec.num_triangles * 3),
                    instances: inst_idx..(inst_idx + 1),
                    alpha_masked,
                    two_sided,
                    cast_shadow,
                    shadow_only,
                });
                emitted_any = true;
            }
            if emitted_any {
                if shadow_only {
                    behind_shadow_drawn += 1;
                } else {
                    skeletal_drawn += 1;
                }
            }
        }

        (skeletal_input_count, skeletal_drawn, behind_shadow_drawn)
    }
}

#[derive(Clone, Copy)]
enum AseTexRole {
    Albedo,
    Normal,
    Orm,
    Emissive,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_ue_bridge::host_abi::{HostTelemetry, LiveSceneLightingPod};
    use ark_ue_bridge::{SkeletalMeshPod, SliceMemory, TransformPod, WorldSnapshotHeader};
    use ark_vk_renderer::scene_abi::EngineFlavor;

    fn make_base_submission() -> LiveWorldSubmission {
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world: WorldSnapshotHeader {
                world_ptr: 0x1000_0000,
                scene_ptr: 0x2000_0000,
                time_seconds: 10.0,
                ..Default::default()
            },
            camera: CameraSnapshot {
                origin: [0.0, 0.0, 100.0],
                projection: [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 10.0,
                    0.0,
                ],
                view: [
                    0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ],
            },
            statics: (&[][..]).into(),
            ism: (&[][..]).into(),
            skeletal: (&[][..]).into(),
            lights: (&[][..]).into(),
            landscapes: (&[][..]).into(),
            exe_base: 0x14000_0000,
            water_level_z: -100.0,
            has_water_level: 1,
            _pad2: 0,
            scene_lighting: LiveSceneLightingPod::default(),
        }
    }

    #[test]
    fn arkp_v1_abi_layout_parity_matches_ase_host_bridge() {
        use core::mem::{align_of, offset_of, size_of};
        assert_eq!(ASE_PARITY_MAGIC, u32::from_le_bytes(*b"ARKP"));
        assert_eq!(ASE_PARITY_VERSION, 1);
        assert_eq!((size_of::<AseMaterialPbrPod>(), align_of::<AseMaterialPbrPod>()), (152, 8));
        assert_eq!((size_of::<AseTextureMipPod>(), align_of::<AseTextureMipPod>()), (72, 8));
        assert_eq!(
            (size_of::<AseLandscapeSurfacePod>(), align_of::<AseLandscapeSurfacePod>()),
            (208, 8)
        );
        assert_eq!(
            (size_of::<AseLandscapeLayerPod>(), align_of::<AseLandscapeLayerPod>()),
            (48, 8)
        );
        assert_eq!((size_of::<AseBoneMatrixPod>(), align_of::<AseBoneMatrixPod>()), (48, 4));
        assert_eq!(
            (size_of::<AseSkeletalSkinningPod>(), align_of::<AseSkeletalSkinningPod>()),
            (40, 8)
        );
        assert_eq!(
            (size_of::<AseSkeletalLod0Pod>(), align_of::<AseSkeletalLod0Pod>()),
            (120, 8)
        );
        assert_eq!(
            (size_of::<LiveWorldParitySubmission>(), align_of::<LiveWorldParitySubmission>()),
            (784, 8)
        );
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

        // UE 4.5 EPixelFormat parity (BC5 = 23, BC4 = 39).
        assert_eq!(map_ue45_pixel_format(2), Some(PixelFormatKind::Bgra8));
        assert_eq!(map_ue45_pixel_format(5), Some(PixelFormatKind::Bc1));
        assert_eq!(map_ue45_pixel_format(7), Some(PixelFormatKind::Bc3));
        assert_eq!(map_ue45_pixel_format(23), Some(PixelFormatKind::Bc5));
        assert_eq!(map_ue45_pixel_format(37), Some(PixelFormatKind::Rgba8));
        assert_eq!(map_ue45_pixel_format(39), Some(PixelFormatKind::Bc4));
    }

    #[test]
    fn validation_rejects_bad_magic_version_and_oob_indices_fail_closed() {
        let tex_bytes = [255u8; 16];
        let good_tex = [AseTextureMipPod {
            texture_ptr: 0x100,
            byte_offset: 0,
            byte_len: 16,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37,
            ..Default::default()
        }];
        let mut sub = LiveWorldParitySubmission {
            base: make_base_submission(),
            parity_magic: ASE_PARITY_MAGIC,
            parity_version: ASE_PARITY_VERSION,
            materials: (&[][..]).into(),
            textures: good_tex.as_slice().into(),
            texture_bytes: tex_bytes.as_slice().into(),
            landscape_surfaces: (&[][..]).into(),
            landscape_layers: (&[][..]).into(),
            skeletal_skins: (&[][..]).into(),
            skeletal_bones: (&[][..]).into(),
            skeletal_lods: (&[][..]).into(),
        };
        assert!(unsafe { validate_ase_parity_submission(&sub) }.is_ok());

        // Invalid magic -> AbiMismatch
        sub.parity_magic = u32::from_le_bytes(*b"BAD!");
        assert_eq!(
            unsafe { validate_ase_parity_submission(&sub) }.err(),
            Some(AseParityValidationError::AbiMismatch)
        );
        sub.parity_magic = ASE_PARITY_MAGIC;

        // Invalid version -> AbiMismatch
        sub.parity_version = 99;
        assert_eq!(
            unsafe { validate_ase_parity_submission(&sub) }.err(),
            Some(AseParityValidationError::AbiMismatch)
        );
        sub.parity_version = ASE_PARITY_VERSION;

        // Texture byte range out of bounds -> InvalidArg
        let oob_tex = [AseTextureMipPod {
            texture_ptr: 0x100,
            byte_offset: 12,
            byte_len: 8,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37,
            ..Default::default()
        }];
        sub.textures = oob_tex.as_slice().into();
        assert_eq!(
            unsafe { validate_ase_parity_submission(&sub) }.err(),
            Some(AseParityValidationError::InvalidArg)
        );
        sub.textures = (&[][..]).into();

        // Landscape layer slice out of bounds -> InvalidArg
        let oob_surf = [AseLandscapeSurfacePod {
            component_ptr: 0x200,
            layer_offset: 2,
            layer_count: 3,
            ..Default::default()
        }];
        sub.landscape_surfaces = oob_surf.as_slice().into();
        assert_eq!(
            unsafe { validate_ase_parity_submission(&sub) }.err(),
            Some(AseParityValidationError::InvalidArg)
        );
        sub.landscape_surfaces = (&[][..]).into();

        // Skeletal bone slice out of bounds -> InvalidArg
        let oob_skin = [AseSkeletalSkinningPod {
            component_ptr: 0x300,
            bone_matrix_offset: 0,
            bone_matrix_count: 4,
            ..Default::default()
        }];
        sub.skeletal_skins = oob_skin.as_slice().into();
        assert_eq!(
            unsafe { validate_ase_parity_submission(&sub) }.err(),
            Some(AseParityValidationError::InvalidArg)
        );
    }

    #[test]
    fn ase_parity_ingests_materials_textures_landscape_splat_and_skeletal_skinning() {
        // 2x2 RGBA8 albedo (warm rock), 2x2 RGBA8 flat normal, 2x2 RGBA8 ORM (AO=1, Rough=0.4, Metal=0.2),
        // and 4x4 RGBA8 landscape weightmap (R=Sand 192, G=WetSand 63, B=Grass 0, A=Rock 0).
        let mut tex_bytes = Vec::new();
        let albedo_off = tex_bytes.len() as u64;
        tex_bytes.extend_from_slice(&[180, 140, 110, 255].repeat(4));
        let normal_off = tex_bytes.len() as u64;
        tex_bytes.extend_from_slice(&[128, 128, 255, 255].repeat(4));
        let orm_off = tex_bytes.len() as u64;
        tex_bytes.extend_from_slice(&[255, 102, 51, 255].repeat(4));
        let wm_off = tex_bytes.len() as u64;
        tex_bytes.extend_from_slice(&[192, 63, 0, 0].repeat(16));

        let textures = [
            AseTextureMipPod {
                texture_ptr: 0xA001,
                byte_offset: albedo_off,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37, // PF_R8G8B8A8
                srgb: 1,
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0xA002,
                byte_offset: normal_off,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                compression_settings: 1, // TC_Normalmap
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0xA003,
                byte_offset: orm_off,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                compression_settings: 2, // TC_Masks
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0xA004,
                byte_offset: wm_off,
                byte_len: 64,
                size_x: 4,
                size_y: 4,
                mip_size_x: 4,
                mip_size_y: 4,
                pixel_format: 37,
                ..Default::default()
            },
        ];

        let materials = [AseMaterialPbrPod {
            material_ptr: 0x5001,
            albedo_texture_ptr: 0xA001,
            normal_texture_ptr: 0xA002,
            orm_texture_ptr: 0xA003,
            base_color_tint: [0.9, 0.85, 0.8, 1.0],
            roughness_scalar: 0.35,
            metallic_scalar: 0.25,
            normal_strength: 1.2,
            blend_mode: 0,
            shading_model: 1,
            param_flags: ASE_MAT_IS_INSTANCE
                | ASE_MAT_HAS_BASE_COLOR_TINT
                | ASE_MAT_HAS_ROUGHNESS_SCALAR
                | ASE_MAT_HAS_METALLIC_SCALAR
                | ASE_MAT_HAS_NORMAL_STRENGTH,
            ..Default::default()
        }];

        let layers = [
            AseLandscapeLayerPod {
                layer_info_ptr: 0xB001,
                weightmap_texture_ptr: 0xA004,
                layer_name_hash: fnv1a_64_const("Sand"),
                texture_index: 0,
                texture_channel: 0,
                ..Default::default()
            },
            AseLandscapeLayerPod {
                layer_info_ptr: 0xB002,
                weightmap_texture_ptr: 0xA004,
                layer_name_hash: fnv1a_64_const("WetSand"),
                texture_index: 0,
                texture_channel: 1,
                ..Default::default()
            },
        ];
        let surfaces = [AseLandscapeSurfacePod {
            component_ptr: 0xC001,
            material_ptr: 0x5001,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            layer_offset: 0,
            layer_count: 2,
            weightmap_texture_count: 1,
            weightmap_texture_ptrs: [0xA004, 0, 0, 0, 0, 0, 0, 0],
            weightmap_scale_bias: [0.25, 0.25, 0.125, 0.125],
            ..Default::default()
        }];

        // Synthetic UE 4.5 TGPUSkinVertexFloat32Uvs<1,0> (36 B/vert) + 3 u16 indices in SliceMemory.
        let mut fake_mem = vec![0u8; 512];
        let vb_addr = 0x10_0000u64;
        let ib_addr = vb_addr + 256;
        let positions = [[0.0f32, 0.0, 0.0], [50.0, 0.0, 0.0], [0.0, 50.0, 40.0]];
        for (vi, p) in positions.iter().enumerate() {
            let off = vi * 36;
            // TangentZ = +Z -> [128, 128, 255, 255]
            fake_mem[off + 4..off + 8].copy_from_slice(&[128, 128, 255, 255]);
            // InfluenceBones = [0, 1, 0, 0], InfluenceWeights = [200, 55, 0, 0]
            fake_mem[off + 8..off + 12].copy_from_slice(&[0, 1, 0, 0]);
            fake_mem[off + 12..off + 16].copy_from_slice(&[200, 55, 0, 0]);
            fake_mem[off + 16..off + 20].copy_from_slice(&p[0].to_le_bytes());
            fake_mem[off + 20..off + 24].copy_from_slice(&p[1].to_le_bytes());
            fake_mem[off + 24..off + 28].copy_from_slice(&p[2].to_le_bytes());
            fake_mem[off + 28..off + 32].copy_from_slice(&(vi as f32 * 0.5).to_le_bytes());
            fake_mem[off + 32..off + 36].copy_from_slice(&0.5f32.to_le_bytes());
        }
        for (ii, idx) in [0u16, 1, 2].iter().enumerate() {
            fake_mem[256 + ii * 2..256 + ii * 2 + 2].copy_from_slice(&idx.to_le_bytes());
        }
        let reader = SliceMemory::new(vb_addr, &fake_mem);

        let lods = [AseSkeletalLod0Pod {
            skeletal_mesh_ptr: 0xD001,
            vertex_data_ptr: vb_addr,
            index_data_ptr: ib_addr,
            vertex_stride: 36,
            num_vertices: 3,
            num_tex_coords: 1,
            index_count: 3,
            index_stride: 2,
            full_precision_uvs: 1,
            ..Default::default()
        }];
        let bones = [
            AseBoneMatrixPod::IDENTITY,
            AseBoneMatrixPod {
                rows: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 12.5],
                    [0.0, 0.0, 1.0, 3.0],
                ],
            },
        ];
        let skins = [AseSkeletalSkinningPod {
            component_ptr: 0xE001,
            skeletal_mesh_ptr: 0xD001,
            bone_matrix_offset: 0,
            bone_matrix_count: 2,
            source_kind: ASE_SKEL_BONE_SRC_SPACE_BASES,
            has_inv_bind_matrices: 1,
            visible: 1,
            ..Default::default()
        }];

        let mut pending = PendingAseParityUpdate::default();
        pending.copy_from(&ValidatedAseParitySlices {
            materials: &materials,
            textures: &textures,
            texture_bytes: &tex_bytes,
            landscape_surfaces: &surfaces,
            landscape_layers: &layers,
            skeletal_skins: &skins,
            skeletal_bones: &bones,
            skeletal_lods: &lods,
        });

        let mut state = LiveState::new(
            1280,
            720,
            false,
            HostTelemetry {
                engine_flavor: EngineFlavor::AseUe45 as u32,
                ..Default::default()
            },
        );
        state.skeletal.push(SkeletalMeshPod {
            component_ptr: 0xE001,
            skinned_asset_ptr: 0xD001,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [500.0, 0.0, 100.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            visible: 1,
            ..Default::default()
        });

        state.ingest_ase_parity(&mut pending);
        state.sync_ase_parity_to_gpu(&reader);

        // 1. Material translated via `ark_material_bridge::translate_material` into `material_table` & `materials`.
        let mat_info = state.materials.get(&0x5001).expect("ASE material ingested");
        assert!(mat_info.universal_slot >= 1);
        assert!(mat_info.has_gpu_texture);
        assert!(mat_info.has_normal_texture);
        assert!(mat_info.has_orm_texture);
        assert!((mat_info.roughness - 0.35).abs() < 1e-4);
        assert!((mat_info.metallic - 0.25).abs() < 1e-4);
        assert_eq!(state.material_table.len(), 2); // sentinel + 0x5001

        // 2. Semantic landscape weightmap splat built & quantized to exact sum 255.
        let splat = state
            .ase_parity
            .landscape_weightmaps
            .get(&0xC001)
            .expect("landscape weightmap splat built");
        assert_eq!((splat.width, splat.height), (4, 4));
        assert_eq!(splat.readable_texture_count, 1);
        assert_eq!(splat.semantic_splat_rgba8.len(), 4 * 4 * 4);
        for px in splat.semantic_splat_rgba8.chunks_exact(4) {
            assert_eq!(
                u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + u16::from(px[3]),
                255
            );
            assert!(px[0] > px[1] && px[1] > 0 && px[2] == 0 && px[3] == 0);
        }
        assert_eq!(
            state.landscape_audit_meta.get(&0xC001).map(|m| m.weightmap_source),
            Some(WeightmapSource::RealUeWeightmap)
        );

        // 3. Skeletal LOD0 decoded + live ASE bone palette fed into `evaluate_ase_skeletal_draws`.
        assert!(state.skeletal_meshes.get(&0xD001).is_some_and(Option::is_some));
        let cam = CameraSnapshot {
            origin: [0.0, 0.0, 100.0],
            projection: [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 10.0, 0.0,
            ],
            view: [
                0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ],
        };
        let vp = [
            [0.0f32, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = super::super::frustum_from_col_major(&vp);
        let mut skinned_insts = Vec::new();
        let mut skinned_draws = Vec::new();
        let mut bone_mats = Vec::new();
        let (in_cnt, drawn, _behind) = state.evaluate_ase_skeletal_draws(
            cam,
            &frustum,
            &frustum,
            &mut skinned_insts,
            &mut skinned_draws,
            &mut bone_mats,
        );
        assert_eq!(in_cnt, 1);
        assert_eq!(drawn, 1);
        assert_eq!(skinned_insts.len(), 1);
        assert_eq!(skinned_insts[0].bone_base, 0);
        assert_eq!(skinned_insts[0].bone_count, 2);
        assert_eq!(bone_mats.len(), 2);
        assert!((bone_mats[1].row1[3] - 12.5).abs() < 1e-4);
        assert!((bone_mats[1].row2[3] - 3.0).abs() < 1e-4);

        // 4. World eviction clears all ASE parity state cleanly.
        state.evict_world_caches();
        assert!(!state.ase_parity.active);
        assert!(state.ase_parity.textures.is_empty());
        assert!(state.ase_parity.landscape_weightmaps.is_empty());
        assert!(state.ase_parity.skeletal_palettes.is_empty());
    }
}
