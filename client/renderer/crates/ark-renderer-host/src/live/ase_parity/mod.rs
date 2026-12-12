//! ASE (UE 4.5) `'ARKP'` v1 visual-parity ingestion (`ark_host_submit_ase_parity`).
//!
//! Defines byte-exact POD structs mirroring `ark-render/crates/ark-render/src/host_bridge/abi.rs`
//! and feeds ASE's PBR materials, resident `UTexture2D` mips, landscape heightmap/weightmap
//! surfaces & layers, skeletal LOD0 buffers, and live animated bone palettes directly into the
//! exact same `ark-material-bridge`, `LiveBackend` PBR texture cache, Landscape weightmap splat
//! pipeline, and GPU skeletal skinning path used by ASA (`EngineFlavor::AsaUe58`).

mod convert;
mod ingest;

#[allow(unused_imports)]
pub(super) use convert::translate_ase_material_pod;
#[allow(unused_imports)]
pub(crate) use convert::{
    build_ase_landscape_weightmap_splat, classify_ase_landscape_layer_channel, decode_ase_skeletal_lod0,
    map_ue45_pixel_format,
};

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use ark_material_bridge::{
    translate_material, MaterialFeatureFlags, TextureCompression, TexturePixelFormat, TextureSlot, TranslatedMaterial,
    UeBlendMode, UeShadingModel,
};
use ark_render_lint::audit::WeightmapSource;
use ark_simd::frustum::FrustumPlanes6;
use ark_ue_bridge::extract::{MAX_SAFE_ARRAY_ELEMENTS, SKEL_FLAG_ONLY_OWNER_SEE, SKEL_FLAG_OWNER_NO_SEE};
use ark_ue_bridge::host_abi::{CameraSnapshot, LiveSlice, LiveWorldSubmission};
use ark_ue_bridge::live_mesh::landscape::{
    map_weightmap_subsection_texel, quantize_normalized_weights_u8, LandscapeLayerKind, MAX_WEIGHTMAP_LAYERS,
};
use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, summarize_emissive_mip, summarize_orm_mip, OrmChannelLayout,
    OrmChannelSummary, ShadingModelKind,
};
use ark_ue_bridge::live_mesh::{f16_to_f32, BlendModeKind, MeshSection, PixelFormatKind, TextureMipData};
use ark_ue_bridge::MemoryReader;
use ark_vk_renderer::live::{
    LiveBoneMatrix, LiveMaterialBinding, LiveSkinnedDraw, LiveSkinnedInstance, LiveSkinnedVertex, LiveTextureFormat,
    LiveTextureUpload, LiveVertex,
};

use crate::HOST_ABI_VERSION;

use super::cache_mesh::{CachedLandscapeTile, CachedMeshMeta, CachedSkeletalMeta};
use super::cache_tex::{
    build_instance_shading, channel_tex_key, map_albedo_pixel_format, material_bind_key,
    new_material_table_with_sentinel, CachedMaterialInfo, EMISSIVE_TEX_KEY_BIT, NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT,
};
use super::{
    contains_camera, transform_rows, world_aabb, LandscapeTileAuditMeta, LiveState, LANDSCAPE_KEY_BIT,
    SHADOW_CASCADE_DIST_SQ, SKELETAL_KEY_BIT, SKEL_SKIN_MAX_DIST_SQ, STATIC_MIN_PROJ_RATIO_SQ,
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
        rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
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
    let texture_bytes = unsafe { checked_live_slice(&sub.texture_bytes, MAX_ASE_PARITY_TEXTURE_BYTES) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let landscape_surfaces = unsafe { checked_live_slice(&sub.landscape_surfaces, MAX_ASE_PARITY_LANDSCAPE_SURFACES) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let landscape_layers = unsafe { checked_live_slice(&sub.landscape_layers, MAX_ASE_PARITY_LANDSCAPE_LAYERS) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_skins = unsafe { checked_live_slice(&sub.skeletal_skins, MAX_ASE_PARITY_SKELETAL_SKINS) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_bones = unsafe { checked_live_slice(&sub.skeletal_bones, MAX_ASE_PARITY_SKELETAL_BONES) }
        .ok_or(AseParityValidationError::InvalidArg)?;
    let skeletal_lods = unsafe { checked_live_slice(&sub.skeletal_lods, MAX_ASE_PARITY_SKELETAL_LODS) }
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
        self.landscape_surfaces.extend_from_slice(valid.landscape_surfaces);
        self.landscape_layers.clear();
        self.landscape_layers.extend_from_slice(valid.landscape_layers);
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

#[derive(Clone, Copy)]
enum AseTexRole {
    Albedo,
    Normal,
    Orm,
    Emissive,
}
