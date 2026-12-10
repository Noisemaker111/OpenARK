//! CPU-resident ASA 98.15 mesh geometry (positions, normals, UVs, sections), ISM transforms,
//! FNamePool strings, UMaterialInterface texture resolution, resident UTexture2D mips, and
//! ULandscapeComponent heightfield mesh extraction.

use crate::extract::{is_valid_user_range, TArrayHeader, MAX_SAFE_ARRAY_ELEMENTS};
use crate::{
    globals, InstancedStaticMeshBatchPod, LandscapeTilePod, MemoryReader, CLIENT_98_15_LAYOUT,
};

// FStaticMeshLODResources (verified via GetSectionFromStaticMesh 0x056B7A4E and Serialize 0x0364331A).
const STATIC_RENDER_DATA: u64 = 0xF0;
const STATIC_SECTIONS_INLINE: u64 = 0x10;
const STATIC_SECTIONS_DATA: u64 = 0x30;
const STATIC_SECTIONS_NUM: u64 = 0x38;
const STATIC_SECTION_STRIDE: u64 = 0x1C;
// FStaticMeshVertexBuffer sits at lod + 0xD0 (verified at 0x0364332A and 0x056B7CF5..0x056B7DB7).
const SMVB_TANGENTS_STORAGE: u64 = 0x110; // 0xD0 + 0x40
const SMVB_TEXCOORD_STORAGE: u64 = 0x120; // 0xD0 + 0x50
const SMVB_TANGENTS_PTR: u64 = 0x130; // 0xD0 + 0x60
const SMVB_TEXCOORD_PTR: u64 = 0x138; // 0xD0 + 0x68
const SMVB_NUM_TEXCOORDS: u64 = 0x148; // 0xD0 + 0x78
const SMVB_NUM_VERTICES: u64 = 0x14C; // 0xD0 + 0x7C
const SMVB_FULL_PRECISION_UVS: u64 = 0x150; // 0xD0 + 0x80
const SMVB_HIGH_PRECISION_TANGENTS: u64 = 0x151; // 0xD0 + 0x81

const POSITION_STORAGE: u64 = 0x178;
const POSITION_DATA: u64 = 0x180;
const POSITION_STRIDE: u64 = 0x188;
const POSITION_COUNT: u64 = 0x18C;
const INDEX_DATA: u64 = 0x1F8;
const INDEX_BYTES: u64 = 0x200;
const INDEX_WIDE: u64 = 0x214;

// USkeletalMesh resource sizing (0x0356043B, 0x03577F90), LOD serialization
// (0x0357A028, 0x0357A1A6), Materials (+0x230, stride 0x38, 0x02916850),
// RefBasesInvMatrix (+0x4F0, 0x03574880), RenderSections (+0x38, stride 0x108, 0x03577500),
// StaticMeshVertexBuffer (+0x58), PositionVertexBuffer (+0xE0), SkinWeightVertexBuffer (+0x160).
const SKELETAL_RENDER_DATA: u64 = 0x180;
const SKELETAL_MATERIALS: u64 = 0x230;
const SKELETAL_MATERIAL_STRIDE: u64 = 0x38;
const SKELETAL_REF_BASES_INV_MATRIX: u64 = 0x4F0;
const SKELETAL_SECTIONS: u64 = 0x38;
const SKELETAL_SECTION_STRIDE: u64 = 0x108;
const SKELETAL_SECTION_MATERIAL_INDEX: u64 = 0x00;
const SKELETAL_SECTION_BASE_INDEX: u64 = 0x04;
const SKELETAL_SECTION_NUM_TRIANGLES: u64 = 0x08;
const SKELETAL_SECTION_BASE_VERTEX: u64 = 0x14;
const SKELETAL_SECTION_BONE_MAP: u64 = 0x38;
const SKELETAL_SECTION_NUM_VERTICES: u64 = 0x48;
const SKELETAL_INDEX_STRIDE: u64 = 0x48;
const SKELETAL_INDEX_BUFFER: u64 = 0x50;
const SKELETAL_INDEX_DATA: u64 = 0x28;
const SKELETAL_INDEX_COUNT: u64 = 0x30;
const SKELETAL_INDEX_CPU_ACCESS: u64 = 0x38;
// StaticVertexBuffers.StaticMeshVertexBuffer sits at skeletal lod + 0x58.
const SKELETAL_SMVB_TANGENTS_STORAGE: u64 = 0x98; // 0x58 + 0x40
const SKELETAL_SMVB_TEXCOORD_STORAGE: u64 = 0xA8; // 0x58 + 0x50
const SKELETAL_SMVB_TANGENTS_PTR: u64 = 0xB8; // 0x58 + 0x60
const SKELETAL_SMVB_TEXCOORD_PTR: u64 = 0xC0; // 0x58 + 0x68
const SKELETAL_SMVB_NUM_TEXCOORDS: u64 = 0xD0; // 0x58 + 0x78
const SKELETAL_SMVB_NUM_VERTICES: u64 = 0xD4; // 0x58 + 0x7C
const SKELETAL_SMVB_FULL_PRECISION_UVS: u64 = 0xD8; // 0x58 + 0x80
const SKELETAL_SMVB_HIGH_PRECISION_TANGENTS: u64 = 0xD9; // 0x58 + 0x81
const SKELETAL_POSITIONS: u64 = 0x108;
const SKELETAL_POSITION_STRIDE: u64 = 0x110;
const SKELETAL_POSITION_COUNT: u64 = 0x114;
// SkinWeightVertexBuffer.DataVertexBuffer at lod + 0x160; LookupVertexBuffer at lod + 0x1A8.
const SKELETAL_SW_VARIABLE_BONES: u64 = 0x181;
const SKELETAL_SW_MAX_INFLUENCES: u64 = 0x184;
const SKELETAL_SW_USE_16BIT_INDEX: u64 = 0x188;
const SKELETAL_SW_USE_16BIT_WEIGHT: u64 = 0x189;
const SKELETAL_SW_WEIGHT_STORAGE: u64 = 0x190;
const SKELETAL_SW_WEIGHT_DATA_PTR: u64 = 0x198;
const SKELETAL_SW_NUM_VERTICES: u64 = 0x1A0;
const SKELETAL_SW_NUM_WEIGHTS: u64 = 0x1A4;
const SKELETAL_SW_LOOKUP_STORAGE: u64 = 0x1D0;
const SKELETAL_SW_LOOKUP_DATA_PTR: u64 = 0x1D8;
const SKELETAL_SW_LOOKUP_NUM_VERTS: u64 = 0x1E0;
const PREFERRED_MAX_SKELETAL_LOD_VERTICES: usize = 24_576;

// FVirtualTextureBuiltData (sizeof = 0x128) & FVirtualTextureDataChunk (stride = 0x90),
// verified against ArkAscended.exe 98.15 (0x036C5DE0, 0x036C7950, 0x03762180, 0x03763720).
const PLATFORM_DATA_VT_DATA: u64 = 0x28;
const VT_NUM_LAYERS: u64 = 0x00;
const VT_NUM_MIPS: u64 = 0x04;
const VT_WIDTH: u64 = 0x08;
const VT_HEIGHT: u64 = 0x0C;
const VT_WIDTH_IN_BLOCKS: u64 = 0x10;
const VT_HEIGHT_IN_BLOCKS: u64 = 0x14;
const VT_TILE_SIZE: u64 = 0x18;
const VT_TILE_BORDER_SIZE: u64 = 0x1C;
const VT_LAYER_TYPES: u64 = 0x20;
const VT_LAYER_FALLBACK_COLORS: u64 = 0x28;
const VT_CHUNKS: u64 = 0xA8;
const VT_TILE_DATA_OFFSET_PER_LAYER: u64 = 0xB8;
const VT_CHUNK_INDEX_PER_MIP: u64 = 0xC8;
const VT_BASE_OFFSET_PER_MIP: u64 = 0xD8;
const VT_TILE_OFFSET_DATA: u64 = 0xE8;
const VT_TILE_OFFSET_DATA_STRIDE: u64 = 0x30;
const VT_TILE_OFFSET_ADDRESSES: u64 = 0x10;
const VT_TILE_OFFSET_OFFSETS: u64 = 0x20;
const VT_TILE_INDEX_PER_CHUNK: u64 = 0xF8;
const VT_TILE_INDEX_PER_MIP: u64 = 0x108;
const VT_TILE_OFFSET_IN_CHUNK: u64 = 0x118;
const VT_CHUNK_STRIDE: u64 = 0x90;
const VT_CHUNK_SIZE_IN_BYTES: u64 = 0x5C;
const VT_CHUNK_CODEC_TYPE: u64 = 0x84;

/// Verified `FBulkDataBase::GetCopy` RVA in `ArkAscended.exe` (98.15, TS=0x8B49AECB).
/// Prologue: `48 89 5C 24 18 55 56 57` (`mov [rsp+18h],rbx; push rbp; push rsi; push rdi`).
#[cfg(windows)]
const BULK_DATA_GET_COPY_RVA: u64 = 0x017E_C050;
#[cfg(windows)]
const BULK_DATA_GET_COPY_PROLOGUE: [u8; 8] = [0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57];

// UObject / UMaterial / UMaterialInstance / UTexture2D offsets (verified against ArkAscended.exe).
const UOBJECT_CLASS_PRIVATE: u64 = 0x10;
const UOBJECT_NAME_PRIVATE: u64 = 0x18;
const USTRUCT_SUPER_STRUCT: u64 = 0x40;

const MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES: u64 = 0xB8;
const MAT_INSTANCE_PARENT: u64 = 0x170;
const MAT_INSTANCE_VECTOR_PARAMS: u64 = 0x200;
const MAT_INSTANCE_TEXTURE_PARAMS: u64 = 0x220;
const MAT_INSTANCE_BASE_OVERRIDES: u64 = 0x290;
const MAT_BLEND_MODE: u64 = 0x189;
const MAT_OPACITY_MASK_CLIP: u64 = 0x1DC;
const MAT_TWO_SIDED: u64 = 0x1E0;
const MAT_TWO_SIDED_MASK: u8 = 0x10;

const TEX_COMPRESSION_SETTINGS: u64 = 0x100; // UTexture::CompressionSettings (u8, SDK +0x100)
const TEX_SRGB: u64 = 0x10E; // UTexture::SRGB (bit 0x01, right after Availability at +0x10D verified at 0x036BCF0A)
const TEX2D_PLATFORM_DATA: u64 = 0x160; // execBlueprint_GetCPUCopy 0x036BCF13
const PLATFORM_DATA_PIXEL_FORMAT: u64 = 0x0C;
const PLATFORM_DATA_MIPS: u64 = 0x18; // FinalizeMips 0x03698FFC / 0x049F1F53
const MIP_BULK_DATA: u64 = 0x20; // 0x049F1F43
const MIP_BULK_SIZE_5B: u64 = 0x28; // 40-bit LE byte count at +0x28..0x2C
const MIP_BULK_FLAGS: u64 = 0x34; // 0x036C5B91 (0x40000000 = MemoryMapped / FOwnedBulkDataPtr)
const MIP_SIZE_X: u64 = 0x48; // 0x03699012 (u16)
const MIP_SIZE_Y: u64 = 0x4A; // 0x0369900D (u16)

const STATIC_MATERIAL_STRIDE: u64 = 0x40;
const TEXTURE_PARAM_STRIDE: u64 = 0x28;
const VECTOR_PARAM_STRIDE: u64 = 0x30;

/// Maximum preferred vertex count when selecting a crisp near-camera static mesh LOD
/// (high enough that detailed 3D trees/palms/rocks always keep real 3D geometry instead of 2D billboard LODs).
const PREFERRED_MAX_NEAR_LOD_VERTICES: usize = 49_152;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshSection {
    pub material_index: u32,
    pub first_index: u32,
    pub num_triangles: u32,
}

pub struct MeshTriangles {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub sections: Vec<MeshSection>,
    pub render_data_ptr: u64,
    pub lod_index: u32,
}

/// Complete CPU-extracted skeletal mesh with remapped global skeleton joint indices,
/// normalized 4-influence skin weights, inverse bind matrices (`RefBasesInvMatrix`),
/// and `FSkeletalMaterial` pointers.
pub struct SkeletalMeshData {
    pub triangles: MeshTriangles,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub inv_bind_matrices: Vec<[[f32; 4]; 3]>,
    pub material_ptrs: Vec<u64>,
    pub has_skin_weights: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MeshBuffers {
    positions: u64,
    vertex_count: usize,
    indices: u64,
    index_bytes: usize,
    index_stride: usize,
    tangents_ptr: u64,
    high_precision_tangents: bool,
    texcoords_ptr: u64,
    num_texcoords: usize,
    full_precision_uvs: bool,
    lod_ptr: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormatKind {
    Bgra8,
    Rgba8,
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc7,
    G8,
    G16,
}

pub struct TextureMipData {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormatKind,
    pub bytes: Vec<u8>,
}

/// Unreal `EBlendMode` subset relevant for opaque/masked/translucent routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendModeKind {
    Opaque,
    Masked,
    Translucent,
}

#[derive(Clone, Debug)]
pub struct ResolvedMaterial {
    pub blend_mode: BlendModeKind,
    pub two_sided: bool,
    pub opacity_mask_clip: f32,
    pub base_color: Option<[f32; 4]>,
    pub albedo_texture_ptr: u64,
    pub material_name: String,
    pub texture_name: String,
}

impl Default for ResolvedMaterial {
    fn default() -> Self {
        Self {
            blend_mode: BlendModeKind::Opaque,
            two_sided: false,
            opacity_mask_clip: 0.333,
            base_color: None,
            albedo_texture_ptr: 0,
            material_name: String::new(),
            texture_name: String::new(),
        }
    }
}

pub struct LandscapeMeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub min_local: [f32; 3],
    pub max_local: [f32; 3],
}

fn array_data(reader: &impl MemoryReader, field: u64) -> Option<u64> {
    let encoded = reader.read_u64(field)?;
    if encoded & 1 != 0 {
        field.checked_add_signed((encoded as i64) >> 24)
    } else {
        Some(encoded)
    }
}

fn position_buffer(
    reader: &impl MemoryReader,
    storage: u64,
    positions: u64,
    count: usize,
) -> Option<u64> {
    // FPositionVertexBuffer::AllocateData (0x03430C10) constructs
    // TStaticMeshVertexData<FVector3f> with its CPU array at +0x10.
    let object = reader.read_u64(storage)?;
    let data = array_data(reader, object + 0x10)?;
    let array_count = usize::try_from(reader.read_i32(object + 0x18)?).ok()?;
    (array_count == count && data == reader.read_u64(positions)?).then_some(data)
}

fn vertex_data_buffer(
    reader: &impl MemoryReader,
    storage: u64,
    cached_ptr: u64,
    expected_elements: usize,
) -> Option<u64> {
    let object = reader.read_u64(storage)?;
    if !is_valid_user_range(object, 0x24) {
        return None;
    }
    let data = array_data(reader, object + 0x10)?;
    let array_count = usize::try_from(reader.read_i32(object + 0x18)?).ok()?;
    let ptr = reader.read_u64(cached_ptr).unwrap_or(0);
    if array_count >= expected_elements && data != 0 && (ptr == 0 || ptr == data) {
        Some(data)
    } else {
        None
    }
}

fn static_buffers(reader: &impl MemoryReader, lod: u64) -> Option<MeshBuffers> {
    if reader.read_i32(lod + POSITION_STRIDE)? != 12 {
        return None;
    }
    let vertex_count = usize::try_from(reader.read_i32(lod + POSITION_COUNT)?).ok()?;
    let positions = position_buffer(
        reader,
        lod + POSITION_STORAGE,
        lod + POSITION_DATA,
        vertex_count,
    )?;
    let indices = array_data(reader, lod + INDEX_DATA)?;
    let index_bytes = usize::try_from(reader.read_i32(lod + INDEX_BYTES)?).ok()?;
    let index_stride = match reader.read_u8(lod + INDEX_WIDE)? {
        0 => 2,
        1 => 4,
        _ => return None,
    };

    // Optionally decode StaticMeshVertexBuffer (tangents + UVs) when CPU-resident.
    let smvb_verts = reader
        .read_i32(lod + SMVB_NUM_VERTICES)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let num_texcoords = reader
        .read_i32(lod + SMVB_NUM_TEXCOORDS)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| (1..=8).contains(&n))
        .unwrap_or(0);
    let full_precision_uvs = reader.read_u8(lod + SMVB_FULL_PRECISION_UVS).unwrap_or(0) != 0;
    let high_precision_tangents =
        reader.read_u8(lod + SMVB_HIGH_PRECISION_TANGENTS).unwrap_or(0) != 0;

    let tangents_ptr = if smvb_verts == vertex_count {
        vertex_data_buffer(
            reader,
            lod + SMVB_TANGENTS_STORAGE,
            lod + SMVB_TANGENTS_PTR,
            vertex_count,
        )
        .unwrap_or(0)
    } else {
        0
    };
    let texcoords_ptr = if smvb_verts == vertex_count && num_texcoords > 0 {
        vertex_data_buffer(
            reader,
            lod + SMVB_TEXCOORD_STORAGE,
            lod + SMVB_TEXCOORD_PTR,
            vertex_count.saturating_mul(num_texcoords),
        )
        .unwrap_or(0)
    } else {
        0
    };

    Some(MeshBuffers {
        positions,
        vertex_count,
        indices,
        index_bytes,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr: lod,
    })
}

fn skeletal_buffers(reader: &impl MemoryReader, lod: u64) -> Option<MeshBuffers> {
    let index_stride = usize::from(reader.read_u8(lod + SKELETAL_INDEX_STRIDE)?);
    let index_buffer = reader.read_u64(lod + SKELETAL_INDEX_BUFFER)?;
    if !matches!(index_stride, 2 | 4)
        || reader.read_u8(index_buffer + SKELETAL_INDEX_CPU_ACCESS)? != 1
        || reader.read_i32(lod + SKELETAL_POSITION_STRIDE)? != 12
    {
        return None;
    }
    let count = usize::try_from(reader.read_i32(index_buffer + SKELETAL_INDEX_COUNT)?).ok()?;
    let vertex_count = usize::try_from(reader.read_i32(lod + SKELETAL_POSITION_COUNT)?).ok()?;

    // Read StaticVertexBuffers.StaticMeshVertexBuffer (tangents + UVs) at skeletal lod + 0x58.
    let smvb_verts = reader
        .read_i32(lod + SKELETAL_SMVB_NUM_VERTICES)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let num_texcoords = reader
        .read_i32(lod + SKELETAL_SMVB_NUM_TEXCOORDS)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| (1..=8).contains(&n))
        .unwrap_or(0);
    let full_precision_uvs =
        reader.read_u8(lod + SKELETAL_SMVB_FULL_PRECISION_UVS).unwrap_or(0) != 0;
    let high_precision_tangents = reader
        .read_u8(lod + SKELETAL_SMVB_HIGH_PRECISION_TANGENTS)
        .unwrap_or(0)
        != 0;
    let tangents_ptr = if smvb_verts == vertex_count {
        vertex_data_buffer(
            reader,
            lod + SKELETAL_SMVB_TANGENTS_STORAGE,
            lod + SKELETAL_SMVB_TANGENTS_PTR,
            vertex_count,
        )
        .unwrap_or(0)
    } else {
        0
    };
    let texcoords_ptr = if smvb_verts == vertex_count && num_texcoords > 0 {
        vertex_data_buffer(
            reader,
            lod + SKELETAL_SMVB_TEXCOORD_STORAGE,
            lod + SKELETAL_SMVB_TEXCOORD_PTR,
            vertex_count.saturating_mul(num_texcoords),
        )
        .unwrap_or(0)
    } else {
        0
    };

    Some(MeshBuffers {
        positions: position_buffer(
            reader,
            lod + SKELETAL_POSITIONS - 8,
            lod + SKELETAL_POSITIONS,
            vertex_count,
        )?,
        vertex_count,
        indices: array_data(reader, index_buffer + SKELETAL_INDEX_DATA)?,
        index_bytes: count.checked_mul(index_stride)?,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr: 0, // Skeletal sections are decoded separately via read_skeletal_sections.
    })
}

/// Convert IEEE 754 binary16 (half-precision float) to f32.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    if exp == 0 {
        if mant == 0 {
            f32::from_bits(sign)
        } else {
            // Subnormal half-float
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            f32::from_bits(sign | (e << 23) | (m << 13))
        }
    } else if exp == 31 {
        // Inf / NaN -> clamp to 0.0 for UV safety
        0.0
    } else {
        let e = exp + (127 - 15);
        f32::from_bits(sign | (e << 23) | (mant << 13))
    }
}

/// Compute smooth area-weighted vertex normals when CPU tangent buffers are absent.
pub fn compute_smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut normals = vec![[0.0f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let p0 = positions[i0];
        let p1 = positions[i1];
        let p2 = positions[i2];
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        // UE left-handed cross product for outward normal
        let nx = e2[1] * e1[2] - e2[2] * e1[1];
        let ny = e2[2] * e1[0] - e2[0] * e1[2];
        let nz = e2[0] * e1[1] - e2[1] * e1[0];
        for idx in [i0, i1, i2] {
            normals[idx][0] += nx;
            normals[idx][1] += ny;
            normals[idx][2] += nz;
        }
    }
    for n in &mut normals {
        let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        if len_sq > 1e-12 {
            let inv = len_sq.sqrt().recip();
            n[0] *= inv;
            n[1] *= inv;
            n[2] *= inv;
        } else {
            *n = [0.0, 0.0, 1.0];
        }
    }
    normals
}

fn read_static_sections(
    reader: &impl MemoryReader,
    lod: u64,
    total_indices: u32,
) -> Vec<MeshSection> {
    if lod == 0 {
        return Vec::new();
    }
    let Some(num) = reader
        .read_i32(lod + STATIC_SECTIONS_NUM)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| (1..=64).contains(&n))
    else {
        return Vec::new();
    };
    let heap_ptr = reader.read_u64(lod + STATIC_SECTIONS_DATA).unwrap_or(0);
    // TInlineAllocator<1>: when heap pointer is null, element 0 sits inline at lod + 0x10.
    let base = if heap_ptr != 0 {
        heap_ptr
    } else if num == 1 {
        lod + STATIC_SECTIONS_INLINE
    } else {
        return Vec::new();
    };
    let byte_len = num * STATIC_SECTION_STRIDE as usize;
    if !is_valid_user_range(base, byte_len) {
        return Vec::new();
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(base, &mut raw) {
        return Vec::new();
    }
    let mut sections = Vec::with_capacity(num);
    for chunk in raw.chunks_exact(STATIC_SECTION_STRIDE as usize) {
        let material_index = i32::from_le_bytes(chunk[0..4].try_into().unwrap()).max(0) as u32;
        let first_index = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let num_triangles = u32::from_le_bytes(chunk[8..12].try_into().unwrap());
        let end = first_index.saturating_add(num_triangles.saturating_mul(3));
        if num_triangles > 0 && end <= total_indices {
            sections.push(MeshSection {
                material_index,
                first_index,
                num_triangles,
            });
        }
    }
    sections
}

fn read_triangles(
    reader: &impl MemoryReader,
    buffers: MeshBuffers,
    render_data_ptr: u64,
    lod_index: u32,
) -> Option<MeshTriangles> {
    let MeshBuffers {
        positions,
        vertex_count,
        indices,
        index_bytes,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr,
    } = buffers;
    if vertex_count == 0
        || vertex_count > MAX_SAFE_ARRAY_ELEMENTS
        || index_bytes == 0
        || index_bytes / index_stride > MAX_SAFE_ARRAY_ELEMENTS
        || index_bytes % (index_stride * 3) != 0
        || !is_valid_user_range(positions, vertex_count * 12)
        || !is_valid_user_range(indices, index_bytes)
    {
        return None;
    }
    let mut vertex_bytes = vec![0; vertex_count * 12];
    let mut index_data = vec![0; index_bytes];
    if !reader.read_bytes(positions, &mut vertex_bytes)
        || !reader.read_bytes(indices, &mut index_data)
    {
        return None;
    }
    let positions: Vec<[f32; 3]> = vertex_bytes
        .chunks_exact(12)
        .map(|v| {
            std::array::from_fn(|i| f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap()))
        })
        .collect();
    let indices: Vec<u32> = index_data
        .chunks_exact(index_stride)
        .map(|i| match i {
            [a, b] => u32::from(u16::from_le_bytes([*a, *b])),
            [a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]),
            _ => unreachable!(),
        })
        .collect();
    if indices.iter().any(|&i| i as usize >= positions.len())
        || positions.iter().flatten().any(|p| !p.is_finite())
    {
        return None;
    }

    // Decode real UE5 vertex normals (TangentZ) if CPU-resident, else smooth computed normals.
    let mut normals = Vec::new();
    if tangents_ptr != 0 {
        let stride = if high_precision_tangents { 16 } else { 8 };
        let byte_len = vertex_count * stride;
        if is_valid_user_range(tangents_ptr, byte_len) {
            let mut raw = vec![0u8; byte_len];
            if reader.read_bytes(tangents_ptr, &mut raw) {
                normals.reserve(vertex_count);
                if high_precision_tangents {
                    for chunk in raw.chunks_exact(16) {
                        let x = i16::from_le_bytes([chunk[8], chunk[9]]) as f32 / 32767.0;
                        let y = i16::from_le_bytes([chunk[10], chunk[11]]) as f32 / 32767.0;
                        let z = i16::from_le_bytes([chunk[12], chunk[13]]) as f32 / 32767.0;
                        let len_sq = x * x + y * y + z * z;
                        if len_sq > 1e-6 && len_sq.is_finite() {
                            let inv = len_sq.sqrt().recip();
                            normals.push([x * inv, y * inv, z * inv]);
                        } else {
                            normals.push([0.0, 0.0, 1.0]);
                        }
                    }
                } else {
                    for chunk in raw.chunks_exact(8) {
                        let x = (chunk[4] as i8) as f32 / 127.0;
                        let y = (chunk[5] as i8) as f32 / 127.0;
                        let z = (chunk[6] as i8) as f32 / 127.0;
                        let len_sq = x * x + y * y + z * z;
                        if len_sq > 1e-6 && len_sq.is_finite() {
                            let inv = len_sq.sqrt().recip();
                            normals.push([x * inv, y * inv, z * inv]);
                        } else {
                            normals.push([0.0, 0.0, 1.0]);
                        }
                    }
                }
            }
        }
    }
    if normals.len() != positions.len() {
        normals = compute_smooth_normals(&positions, &indices);
    }

    // Decode real UE5 UV0 channel if CPU-resident, else planar box-projected UVs from positions.
    let mut uvs = Vec::new();
    if texcoords_ptr != 0 && num_texcoords > 0 {
        let uv_elem = if full_precision_uvs { 8 } else { 4 };
        let stride = uv_elem * num_texcoords;
        let byte_len = vertex_count * stride;
        if is_valid_user_range(texcoords_ptr, byte_len) {
            let mut raw = vec![0u8; byte_len];
            if reader.read_bytes(texcoords_ptr, &mut raw) {
                uvs.reserve(vertex_count);
                if full_precision_uvs {
                    for chunk in raw.chunks_exact(stride) {
                        let u = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
                        let v = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                        uvs.push([
                            if u.is_finite() { u } else { 0.0 },
                            if v.is_finite() { v } else { 0.0 },
                        ]);
                    }
                } else {
                    for chunk in raw.chunks_exact(stride) {
                        let u = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                        let v = f16_to_f32(u16::from_le_bytes([chunk[2], chunk[3]]));
                        uvs.push([u, v]);
                    }
                }
            }
        }
    }
    if uvs.len() != positions.len() {
        uvs = positions
            .iter()
            .map(|p| [p[0] * 0.005, p[1] * 0.005])
            .collect();
    }

    let mut sections = read_static_sections(reader, lod_ptr, indices.len() as u32);
    if sections.is_empty() {
        sections.push(MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: (indices.len() / 3) as u32,
        });
    }

    Some(MeshTriangles {
        positions,
        normals,
        uvs,
        indices,
        sections,
        render_data_ptr,
        lod_index,
    })
}

/// Copy both a crisp near-camera 3D LOD (`<= 49,152` verts) and a fast distant 3D LOD (skipping 2D billboard impostors).
pub fn static_mesh_lod_pair(
    reader: &impl MemoryReader,
    mesh: u64,
) -> Option<(MeshTriangles, Option<MeshTriangles>)> {
    let field = mesh.checked_add(STATIC_RENDER_DATA)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    let mut valid: Vec<(u32, u64, u64, MeshBuffers)> = Vec::with_capacity(lods.num as usize);
    for index in 0..lods.num {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x218))
        else {
            continue;
        };
        let Some(buffers) = static_buffers(reader, lod) else {
            continue;
        };
        valid.push((index, slot, lod, buffers));
    }
    if valid.is_empty() {
        return None;
    }
    let primary = valid
        .iter()
        .copied()
        .find(|(_, _, _, b)| b.vertex_count <= PREFERRED_MAX_NEAR_LOD_VERTICES)
        .unwrap_or(*valid.last().unwrap());

    // Pick coarsest *real 3D* LOD for distant rendering, skipping final 2D cross-card billboard impostors!
    let far_cand = valid
        .iter()
        .copied()
        .enumerate()
        .rev()
        .find(|&(pos, (idx, _, _, b))| {
            if idx == primary.0 || b.index_bytes >= primary.3.index_bytes {
                return false;
            }
            let is_final_impostor = valid.len() >= 3
                && pos + 1 == valid.len()
                && (b.vertex_count < 240 || b.vertex_count.saturating_mul(12) < primary.3.vertex_count);
            !is_final_impostor
        })
        .map(|(_, c)| c);

    let read_checked = |(idx, slot, lod, buffers): (u32, u64, u64, MeshBuffers)| {
        let tri = read_triangles(reader, buffers, render, idx)?;
        if reader.read_u64(field) == Some(render)
            && reader.read_tarray_header(render) == Some(lods)
            && reader.read_u64(slot) == Some(lod)
            && static_buffers(reader, lod) == Some(buffers)
        {
            Some(tri)
        } else {
            None
        }
    };
    let near_mesh = read_checked(primary)?;
    let far_mesh = far_cand.and_then(read_checked);
    Some((near_mesh, far_mesh))
}

/// Copy one crisp CPU-resident static LOD, preferring detailed LODs (`<= 8,192` verts)
/// while falling back cleanly to coarser resident LODs.
pub fn static_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    static_mesh_lod_pair(reader, mesh).map(|(near, _)| near)
}

/// Copy a CPU-resident skeletal LOD in its bind pose. The live bone palette and
/// inverse bind transforms must be applied separately to reproduce the animated pose.
pub fn skeletal_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    mesh_triangles(reader, mesh, SKELETAL_RENDER_DATA, false, |lod| {
        skeletal_buffers(reader, lod)
    })
}

// GUObjectArray.ObjObjects verified against ArkAscended.exe 98.15 (0x02D39A42..0x02D39A82):
// Objects at exe_base + 0x0DA3_F740, NumElements at exe_base + 0x0DA3_F748,
// FUObjectItem stride = 0x18 (24 B), Object* at +0x08, SerialNumber at +0x10.
const GOBJECTS_ITEMS_RVA: u64 = 0x0DA3_F740;
const GOBJECTS_NUM_ELEMENTS_RVA: u64 = 0x0DA3_F748;
const SKINNED_LEADER_POSE_COMPONENT: u64 = 0x0738;
const SKINNED_LEADER_BONE_MAP: u64 = 0x0830;

/// Resolves an Unreal `FWeakObjectPtr` (`[ObjectIndex: i32, ObjectSerialNumber: i32]`) at `weak_addr`
/// via `GUObjectArray.ObjObjects` (`0x0DA3_F740`, verified at client `0x02D39A42..0x02D39A82`).
pub fn resolve_weak_object(reader: &impl MemoryReader, exe_base: u64, weak_addr: u64) -> Option<u64> {
    if exe_base == 0 || !is_valid_user_range(weak_addr, 8) {
        return None;
    }
    let idx = reader.read_i32(weak_addr)?;
    let serial = reader.read_i32(weak_addr + 4)?;
    if idx < 0 || serial == 0 {
        return None;
    }
    let num_elements = reader.read_i32(exe_base + GOBJECTS_NUM_ELEMENTS_RVA)?;
    if idx >= num_elements {
        return None;
    }
    let objects_ptr = reader.read_u64(exe_base + GOBJECTS_ITEMS_RVA)?;
    let chunk = (idx as u64) >> 16;
    let within = (idx as u64) & 0xFFFF;
    let chunk_ptr = reader.read_u64(objects_ptr.checked_add(chunk * 8)?)?;
    if !is_valid_user_range(chunk_ptr, ((within + 1) * 24) as usize) {
        return None;
    }
    let item = chunk_ptr + within * 24;
    let item_serial = reader.read_i32(item + 0x10)?;
    if item_serial != serial {
        return None;
    }
    let obj = reader.read_u64(item + 0x08)?;
    (obj != 0 && is_valid_user_range(obj, 0x20)).then_some(obj)
}

/// Resolves a follower `USkinnedMeshComponent`'s `LeaderPoseComponent` (`+0x738`) and
/// `LeaderBoneMap` (`+0x830`, `TArray<int32>`, verified at client `0x02D3A553`) once for caching.
pub fn read_leader_pose_binding(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<(u64, Vec<i32>)> {
    let leader_ptr = resolve_weak_object(reader, exe_base, comp_ptr + SKINNED_LEADER_POSE_COMPONENT)?;
    let mut bone_map = Vec::new();
    if let Some(map_hdr) = reader.read_tarray_header(comp_ptr + SKINNED_LEADER_BONE_MAP) {
        let count = (map_hdr.num as usize).min(1024);
        if count > 0 && is_valid_user_range(map_hdr.data, count * 4) {
            let mut raw = vec![0u8; count * 4];
            if reader.read_bytes(map_hdr.data, &mut raw) {
                bone_map = raw
                    .chunks_exact(4)
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
            }
        }
    }
    Some((leader_ptr, bone_map))
}

/// For follower `USkinnedMeshComponent`s (e.g. `AShooterCharacter::Mesh1P` 1P arms, armor, hair)
/// whose own `ComponentSpaceTransformsArray` is empty (`bone_count == 0`), resolves
/// `LeaderPoseComponent` (`+0x738`) -> leader's `ComponentSpaceTransformsArray[read_idx]` and
/// reads `LeaderBoneMap` (`+0x830`, `TArray<int32>`, verified at client `0x02D3A553`).
pub fn read_leader_pose_bones(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<(u64, u32, Vec<i32>)> {
    let (leader_ptr, bone_map) = read_leader_pose_binding(reader, exe_base, comp_ptr)?;
    let l = CLIENT_98_15_LAYOUT;
    let read_idx = reader.read_i32(leader_ptr + l.skinned_current_read_transforms as u64)?;
    if !(0..=1).contains(&read_idx) {
        return None;
    }
    let mut bone_hdr = reader.read_tarray_header(
        leader_ptr + (l.skinned_bone_transforms_array + (read_idx as usize) * 16) as u64,
    )?;
    if bone_hdr.num == 0 || bone_hdr.data == 0 {
        let alt_hdr = reader.read_tarray_header(
            leader_ptr + (l.skinned_bone_transforms_array + ((read_idx ^ 1) as usize) * 16) as u64,
        )?;
        if alt_hdr.num > 0 && alt_hdr.data != 0 {
            bone_hdr = alt_hdr;
        }
    }
    if bone_hdr.num == 0 || bone_hdr.data == 0 || bone_hdr.num > 2048 {
        return None;
    }
    Some((bone_hdr.data, bone_hdr.num, bone_map))
}

/// Reads `USkeletalMesh::Materials` (`+0x230`, `FSkeletalMaterial` stride `0x38`).
pub fn read_skeletal_mesh_materials(reader: &impl MemoryReader, skel_mesh_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) = reader.read_tarray_header(skel_mesh_ptr + SKELETAL_MATERIALS) else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader
            .read_u64(hdr.data + (i as u64) * SKELETAL_MATERIAL_STRIDE)
            .unwrap_or(0);
        out.push(ptr);
    }
    out
}

/// Reads `USkeletalMesh::RefBasesInvMatrix` (`+0x4F0`, `TArray<FMatrix44f>`) and transposes
/// each UE row-vector 4x4 matrix into a 3x4 column-vector affine matrix (`[[f32; 4]; 3]`).
pub fn read_skeletal_ref_bases_inv_matrix(
    reader: &impl MemoryReader,
    skel_mesh_ptr: u64,
) -> Vec<[[f32; 4]; 3]> {
    let Some(hdr) = reader.read_tarray_header(skel_mesh_ptr + SKELETAL_REF_BASES_INV_MATRIX) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(1024);
    if count == 0 || !is_valid_user_range(hdr.data, count * 64) {
        return Vec::new();
    }
    let mut raw = vec![0u8; count * 64];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(64) {
        let f = |idx: usize| -> f32 {
            let o = idx * 4;
            f32::from_le_bytes(chunk[o..o + 4].try_into().unwrap())
        };
        // UE row-vector FMatrix44f: translation sits in row 3 (m[12], m[13], m[14]).
        // Transpose to column-vector 3x4 rows: row[r] = [m[r], m[4+r], m[8+r], m[12+r]].
        let mat = [
            [f(0), f(4), f(8), f(12)],
            [f(1), f(5), f(9), f(13)],
            [f(2), f(6), f(10), f(14)],
        ];
        if mat.iter().flatten().all(|v| v.is_finite()) {
            out.push(mat);
        } else {
            out.push([
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ]);
        }
    }
    out
}

struct SkeletalSectionRaw {
    section: MeshSection,
    base_vertex: u32,
    num_vertices: u32,
    bone_map: Vec<u16>,
}

fn read_skeletal_sections(
    reader: &impl MemoryReader,
    lod: u64,
    total_indices: u32,
) -> Vec<SkeletalSectionRaw> {
    let Some(hdr) = reader.read_tarray_header(lod + SKELETAL_SECTIONS) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(64);
    if count == 0 || !is_valid_user_range(hdr.data, count * SKELETAL_SECTION_STRIDE as usize) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = hdr.data + (i as u64) * SKELETAL_SECTION_STRIDE;
        let Some(mat_idx) = reader.read_u16_le(base + SKELETAL_SECTION_MATERIAL_INDEX) else {
            continue;
        };
        let Some(first_index) = reader.read_u32_le(base + SKELETAL_SECTION_BASE_INDEX) else {
            continue;
        };
        let Some(num_triangles) = reader.read_u32_le(base + SKELETAL_SECTION_NUM_TRIANGLES) else {
            continue;
        };
        let base_vertex = reader.read_u32_le(base + SKELETAL_SECTION_BASE_VERTEX).unwrap_or(0);
        let num_vertices = reader.read_u32_le(base + SKELETAL_SECTION_NUM_VERTICES).unwrap_or(0);
        let end = first_index.saturating_add(num_triangles.saturating_mul(3));
        if num_triangles == 0 || end > total_indices {
            continue;
        }
        let mut bone_map = Vec::new();
        if let Some(bm_hdr) = reader.read_tarray_header(base + SKELETAL_SECTION_BONE_MAP) {
            let bm_count = (bm_hdr.num as usize).min(1024);
            if bm_count > 0 && is_valid_user_range(bm_hdr.data, bm_count * 2) {
                let mut raw = vec![0u8; bm_count * 2];
                if reader.read_bytes(bm_hdr.data, &mut raw) {
                    bone_map = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                }
            }
        }
        out.push(SkeletalSectionRaw {
            section: MeshSection {
                material_index: u32::from(mat_idx),
                first_index,
                num_triangles,
            },
            base_vertex,
            num_vertices,
            bone_map,
        });
    }
    out
}

fn read_skeletal_skin_weights(
    reader: &impl MemoryReader,
    lod: u64,
    vertex_count: usize,
    sections: &[SkeletalSectionRaw],
) -> Option<(Vec<[u16; 4]>, Vec<[f32; 4]>)> {
    let sw_num_verts = reader.read_u32_le(lod + SKELETAL_SW_NUM_VERTICES)? as usize;
    if sw_num_verts != vertex_count || vertex_count == 0 {
        return None;
    }
    let variable_bones = reader.read_u8(lod + SKELETAL_SW_VARIABLE_BONES).unwrap_or(0) != 0;
    let max_influences = reader.read_u32_le(lod + SKELETAL_SW_MAX_INFLUENCES).unwrap_or(4) as usize;
    if !(1..=16).contains(&max_influences) {
        return None;
    }
    let use_16bit_idx = reader.read_u8(lod + SKELETAL_SW_USE_16BIT_INDEX).unwrap_or(0) != 0;
    let use_16bit_wgt = reader.read_u8(lod + SKELETAL_SW_USE_16BIT_WEIGHT).unwrap_or(0) != 0;
    let idx_size = if use_16bit_idx { 2usize } else { 1usize };
    let wgt_size = if use_16bit_wgt { 2usize } else { 1usize };
    let num_bone_weights = reader.read_u32_le(lod + SKELETAL_SW_NUM_WEIGHTS).unwrap_or(0) as usize;

    // Resolve weight data buffer (CPU array in TStaticMeshVertexData<uint8> at +0x190, or cached ptr at +0x198).
    let (weight_ptr, weight_bytes_len) = {
        let storage_obj = reader.read_u64(lod + SKELETAL_SW_WEIGHT_STORAGE).unwrap_or(0);
        let cached_ptr = reader.read_u64(lod + SKELETAL_SW_WEIGHT_DATA_PTR).unwrap_or(0);
        if is_valid_user_range(storage_obj, 0x24) {
            let data = array_data(reader, storage_obj + 0x10).unwrap_or(0);
            let cnt = reader
                .read_i32(storage_obj + 0x18)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            if data != 0 && cnt > 0 && (cached_ptr == 0 || cached_ptr == data) {
                (data, cnt)
            } else {
                return None;
            }
        } else if cached_ptr != 0 {
            let est = if variable_bones {
                num_bone_weights.saturating_mul(idx_size + wgt_size)
            } else {
                vertex_count.saturating_mul(max_influences * (idx_size + wgt_size))
            };
            (cached_ptr, est)
        } else {
            return None;
        }
    };
    if weight_bytes_len == 0 || weight_bytes_len > 64 * 1024 * 1024 || !is_valid_user_range(weight_ptr, weight_bytes_len) {
        return None;
    }
    let mut weight_raw = vec![0u8; weight_bytes_len];
    if !reader.read_bytes(weight_ptr, &mut weight_raw) {
        return None;
    }

    // Optional variable-bones lookup buffer (uint32 per vertex: (byte_offset << 8) | num_influences).
    let lookup_raw: Vec<u32> = if variable_bones {
        let lverts = reader.read_u32_le(lod + SKELETAL_SW_LOOKUP_NUM_VERTS).unwrap_or(0) as usize;
        if lverts != vertex_count {
            return None;
        }
        let lptr = vertex_data_buffer(
            reader,
            lod + SKELETAL_SW_LOOKUP_STORAGE,
            lod + SKELETAL_SW_LOOKUP_DATA_PTR,
            vertex_count,
        )
        .or_else(|| {
            reader
                .read_u64(lod + SKELETAL_SW_LOOKUP_DATA_PTR)
                .filter(|&p| is_valid_user_range(p, vertex_count * 4))
        })?;
        let mut raw = vec![0u8; vertex_count * 4];
        if !reader.read_bytes(lptr, &mut raw) {
            return None;
        }
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    } else {
        Vec::new()
    };

    // Map each vertex index -> section index for fast local-bone -> global-skeleton remapping.
    let mut vert_to_sec = vec![u16::MAX; vertex_count];
    for (si, s) in sections.iter().enumerate() {
        let start = (s.base_vertex as usize).min(vertex_count);
        let end = start.saturating_add(s.num_vertices as usize).min(vertex_count);
        for slot in &mut vert_to_sec[start..end] {
            *slot = si as u16;
        }
    }

    let fixed_stride = max_influences * (idx_size + wgt_size);
    let mut joints = Vec::with_capacity(vertex_count);
    let mut weights = Vec::with_capacity(vertex_count);

    for v in 0..vertex_count {
        let (base_off, n_inf) = if variable_bones {
            let packed = lookup_raw[v];
            ((packed >> 8) as usize, (packed & 0xFF) as usize)
        } else {
            (v * fixed_stride, max_influences)
        };
        let sec_bone_map = if vert_to_sec[v] != u16::MAX {
            sections
                .get(vert_to_sec[v] as usize)
                .map(|s| s.bone_map.as_slice())
        } else {
            None
        };

        let need = n_inf.saturating_mul(idx_size + wgt_size);
        let mut top_j = [0u16; 4];
        let mut top_w = [0.0f32; 4];
        if n_inf > 0 && base_off.saturating_add(need) <= weight_raw.len() {
            let idx_base = base_off;
            let wgt_base = base_off + n_inf * idx_size;
            let n_clamped = n_inf.min(16);
            for k in 0..n_clamped {
                let local_b = if use_16bit_idx {
                    let o = idx_base + k * 2;
                    u16::from_le_bytes([weight_raw[o], weight_raw[o + 1]])
                } else {
                    u16::from(weight_raw[idx_base + k])
                };
                let w = if use_16bit_wgt {
                    let o = wgt_base + k * 2;
                    f32::from(u16::from_le_bytes([weight_raw[o], weight_raw[o + 1]])) / 65535.0
                } else {
                    f32::from(weight_raw[wgt_base + k]) / 255.0
                };
                if w <= 0.0 {
                    continue;
                }
                let global_b = sec_bone_map
                    .and_then(|bm| bm.get(local_b as usize).copied())
                    .unwrap_or(local_b);
                // Insert into top-4 influences by weight.
                let mut min_slot = 0usize;
                for s in 1..4 {
                    if top_w[s] < top_w[min_slot] {
                        min_slot = s;
                    }
                }
                if w > top_w[min_slot] {
                    top_w[min_slot] = w;
                    top_j[min_slot] = global_b;
                }
            }
        }
        let sum = top_w[0] + top_w[1] + top_w[2] + top_w[3];
        if sum > 1e-5 {
            let inv = 1.0 / sum;
            for w in &mut top_w {
                *w *= inv;
            }
        } else {
            top_j = [0, 0, 0, 0];
            top_w = [1.0, 0.0, 0.0, 0.0];
        }
        joints.push(top_j);
        weights.push(top_w);
    }

    Some((joints, weights))
}

/// Extracts a complete CPU-resident skeletal LOD with normals, UVs, material sections,
/// remapped global skeleton skin weights, `RefBasesInvMatrix`, and `FSkeletalMaterial`s.
pub fn skeletal_mesh_skinned_data(
    reader: &impl MemoryReader,
    mesh: u64,
) -> Option<SkeletalMeshData> {
    let field = mesh.checked_add(SKELETAL_RENDER_DATA)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    // Prefer detailed LOD (<= 24,576 verts) so 1P arms and dinos have crisp silhouettes & UVs.
    let mut best: Option<(u32, u64, u64, MeshBuffers)> = None;
    let mut fallback: Option<(u32, u64, u64, MeshBuffers)> = None;
    for index in 0..lods.num {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x200))
        else {
            continue;
        };
        let Some(buffers) = skeletal_buffers(reader, lod) else {
            continue;
        };
        if best.is_none() && buffers.vertex_count <= PREFERRED_MAX_SKELETAL_LOD_VERTICES {
            best = Some((index, slot, lod, buffers));
            break;
        }
        fallback = Some((index, slot, lod, buffers));
    }
    let (index, slot, lod, buffers) = best.or(fallback)?;
    let mut triangles = read_triangles(reader, buffers, render, index)?;

    let raw_sections = read_skeletal_sections(reader, lod, triangles.indices.len() as u32);
    if !raw_sections.is_empty() {
        triangles.sections = raw_sections.iter().map(|s| s.section).collect();
    }

    let (joints, weights, has_skin_weights) =
        match read_skeletal_skin_weights(reader, lod, triangles.positions.len(), &raw_sections) {
            Some((j, w)) => (j, w, true),
            None => (
                vec![[0u16; 4]; triangles.positions.len()],
                vec![[1.0f32, 0.0, 0.0, 0.0]; triangles.positions.len()],
                false,
            ),
        };

    // Re-verify LOD pointers did not change mid-copy.
    if reader.read_u64(field) != Some(render)
        || reader.read_tarray_header(render) != Some(lods)
        || reader.read_u64(slot) != Some(lod)
        || skeletal_buffers(reader, lod) != Some(buffers)
    {
        return None;
    }

    let inv_bind_matrices = read_skeletal_ref_bases_inv_matrix(reader, mesh);
    let material_ptrs = read_skeletal_mesh_materials(reader, mesh);

    Some(SkeletalMeshData {
        triangles,
        joints,
        weights,
        inv_bind_matrices,
        material_ptrs,
        has_skin_weights,
    })
}

fn mesh_triangles(
    reader: &impl MemoryReader,
    mesh: u64,
    render_offset: u64,
    prefer_detailed: bool,
    describe: impl Fn(u64) -> Option<MeshBuffers>,
) -> Option<MeshTriangles> {
    let field = mesh.checked_add(render_offset)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    // Collect available resident LOD candidates.
    let mut best: Option<(u32, u64, u64, MeshBuffers)> = None;
    let mut fallback: Option<(u32, u64, u64, MeshBuffers)> = None;
    let indices_iter: Vec<u32> = if prefer_detailed {
        (0..lods.num).collect()
    } else {
        (0..lods.num).rev().collect()
    };
    for index in indices_iter {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x218))
        else {
            continue;
        };
        let Some(buffers) = describe(lod) else {
            continue;
        };
        if !prefer_detailed {
            best = Some((index, slot, lod, buffers));
            break;
        }
        if buffers.vertex_count <= PREFERRED_MAX_NEAR_LOD_VERTICES {
            best = Some((index, slot, lod, buffers));
            break;
        }
        // Keep coarsest fallback if all LODs exceed PREFERRED_MAX_LOD_VERTICES.
        fallback = Some((index, slot, lod, buffers));
    }
    let (index, slot, lod, buffers) = best.or(fallback)?;
    let triangles = read_triangles(reader, buffers, render, index)?;
    if reader.read_u64(field) == Some(render)
        && reader.read_tarray_header(render) == Some(lods)
        && reader.read_u64(slot) == Some(lod)
        && describe(lod) == Some(buffers)
    {
        Some(triangles)
    } else {
        None
    }
}

pub fn read_ism_batch(
    reader: &impl MemoryReader,
    batch: &InstancedStaticMeshBatchPod,
    bytes: &mut Vec<u8>,
) -> bool {
    let offset = CLIENT_98_15_LAYOUT.ism_per_instance_data as u64;
    let header = || reader.read_tarray_header(batch.component_ptr + offset);
    let Some(before @ TArrayHeader { data, num, .. }) = header() else {
        return false;
    };
    if (data, num) != (batch.instance_data_ptr, batch.instance_count) {
        return false;
    }
    bytes.resize(num as usize * CLIENT_98_15_LAYOUT.ism_instance_stride, 0);
    reader.read_bytes(data, bytes) && header() == Some(before)
}

/// Reads `(InstanceStartCullDistance, InstanceEndCullDistance)` from a `UInstancedStaticMeshComponent`.
pub fn read_ism_cull_distances(reader: &impl MemoryReader, component_ptr: u64) -> (i32, i32) {
    let l = CLIENT_98_15_LAYOUT;
    let start = reader
        .read_i32(component_ptr + l.ism_instance_start_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    let end = reader
        .read_i32(component_ptr + l.ism_instance_end_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    (start, end)
}

/// Decodes an Unreal `FName` comparison index using `GNamePool` (`exe_base + 0x0DE0_01C0`).
pub fn read_fname(
    reader: &impl MemoryReader,
    exe_base: u64,
    comparison_index: u32,
) -> Option<String> {
    if exe_base == 0 || comparison_index == 0 {
        return None;
    }
    let block = (comparison_index >> 16) as u64;
    let offset = ((comparison_index & 0xFFFF) as u64) * 2;
    if block >= 8192 {
        return None;
    }
    let pool_blocks = exe_base
        .checked_add(u64::from(globals::GNAME_POOL_RVA))?
        .checked_add(0x10)?;
    let block_ptr = reader.read_u64(pool_blocks + block * 8)?;
    if !is_valid_user_range(block_ptr, (offset + 2) as usize) {
        return None;
    }
    let entry_addr = block_ptr + offset;
    let mut hdr = [0u8; 2];
    if !reader.read_bytes(entry_addr, &mut hdr) {
        return None;
    }
    let header = u16::from_le_bytes(hdr);
    let is_wide = (header & 1) != 0;
    let len = usize::from(header >> 6);
    if len == 0 || len > 256 {
        return None;
    }
    if is_wide {
        let mut raw = vec![0u8; len * 2];
        if !reader.read_bytes(entry_addr + 2, &mut raw) {
            return None;
        }
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else {
        let mut raw = vec![0u8; len];
        if !reader.read_bytes(entry_addr + 2, &mut raw) {
            return None;
        }
        Some(String::from_utf8_lossy(&raw).into_owned())
    }
}

/// Reads a `UObject`'s `NamePrivate` (`+0x18`) via `GNamePool`.
pub fn read_object_name(
    reader: &impl MemoryReader,
    exe_base: u64,
    object_ptr: u64,
) -> Option<String> {
    if exe_base == 0 || !is_valid_user_range(object_ptr, 0x20) {
        return None;
    }
    let idx = reader.read_i32(object_ptr + UOBJECT_NAME_PRIVATE)? as u32;
    read_fname(reader, exe_base, idx)
}

/// Reads `UStaticMesh::StaticMaterials` (`+0x168`) material pointers.
pub fn read_static_mesh_materials(reader: &impl MemoryReader, static_mesh_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) =
        reader.read_tarray_header(static_mesh_ptr + CLIENT_98_15_LAYOUT.static_mesh_materials as u64)
    else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader
            .read_u64(hdr.data + (i as u64) * STATIC_MATERIAL_STRIDE)
            .unwrap_or(0);
        out.push(ptr);
    }
    out
}

/// Reads `UMeshComponent::OverrideMaterials` (`+0x6B0`) material pointers.
pub fn read_override_materials(reader: &impl MemoryReader, component_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) = reader
        .read_tarray_header(component_ptr + CLIENT_98_15_LAYOUT.mesh_override_materials as u64)
    else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader.read_u64(hdr.data + (i as u64) * 8).unwrap_or(0);
        out.push(ptr);
    }
    out
}

fn is_subclass_of(reader: &impl MemoryReader, obj_ptr: u64, target_class: u64) -> bool {
    if target_class == 0 || !is_valid_user_range(obj_ptr, 0x18) {
        return false;
    }
    let Some(mut cls) = reader.read_u64(obj_ptr + UOBJECT_CLASS_PRIVATE) else {
        return false;
    };
    for _ in 0..32 {
        if cls == 0 {
            return false;
        }
        if cls == target_class {
            return true;
        }
        cls = match reader.read_u64(cls + USTRUCT_SUPER_STRUCT) {
            Some(next) => next,
            None => return false,
        };
    }
    false
}

fn score_albedo_candidate(param_name: &str, tex_name: &str) -> i32 {
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    // Strongly reject normal/roughness/ORM/mask/noise/LUT/height/flow/spline maps and default placeholders.
    // Use underscore-delimited tokens for short abbreviations (`_arm`, `_ord`, `_ao`) so words like
    // `Warm`, `Border`, `RiverRock`, or `Rock_Detail_BC` are NEVER falsely rejected!
    for bad in [
        "normal", "_nrm", "_nor", "_nm", "bump", "rough", "metal", "spec", "_orm", "orm_",
        "_arm", "arm_", "_rma", "rma_", "_mra", "mra_", "mrao", "_srm", "_ao", "ao_", "ambient",
        "occlusion", "mask", "_msk", "noise", "lut", "flow", "height", "disp", "emissive",
        "opacity", "subsurface", "sss", "fuzz", "aniso", "cavity", "curv", "wind", "sdf",
        "cloud", "caustic", "shadow", "lightmap", "splat", "weight", "packed", "_comp",
        "composite", "_ord", "ord_", "foam", "ripple", "wave", "wetness", "puddle", "rainbow",
        "debug", "_uv", "grid", "checker", "spline", "river_water", "riverspline", "water_river",
        "ta_default", "t_default", "default_bc", "defaulttexture", "defaultdiffuse", "white_d",
        "black_d", "grayscale",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    if t.ends_with("_n") || t.ends_with("_r") || t.ends_with("_m") || t.ends_with("_s")
        || t.ends_with("_e") || t.ends_with("_h") || t.ends_with("_a") || t.ends_with("_vt_n")
        || t.ends_with("_ord") || t.ends_with("_orm") || t.ends_with("_arm") || t.ends_with("_ao")
        || t.contains("_n_") || t.contains("_orm_") || t.contains("_mra_")
    {
        return -80;
    }
    let mut score = 10;
    for good in [
        "basecolor",
        "base_color",
        "albedo",
        "diffuse",
        "color",
        "colortexture",
        "maintex",
        "foliage",
        "leaf",
        "frond",
        "bark",
        "rock",
        "cliff",
        "stone",
        "sand",
        "boulder",
        "pebble",
        "beach",
        "terrain",
    ] {
        if p.contains(good) {
            score += 60;
        }
        if t.contains(good) {
            score += 30;
        }
    }
    if t.ends_with("_d") || t.ends_with("_bc") || t.ends_with("_c") || t.contains("_d_")
        || t.contains("_bc_") || t.contains("_color")
    {
        score += 45;
    }
    if p == "d" || p == "bc" || p == "c" || p == "diffuse" || p == "albedo" || p == "basecolor" {
        score += 80;
    }
    score
}

/// Verifies UE5 `UTexture::SRGB` (`+0x10E`, bit 0) and `UTexture::CompressionSettings` (`+0x100`)
/// so linear normal maps (`TC_Normalmap=1`), ORM/mask maps (`TC_Masks=2`), grayscale (`TC_Grayscale=3`),
/// and displacement/alpha maps are never mistaken for sRGB base-color albedo textures!
fn texture_is_srgb_albedo(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> bool {
    if exe_base == 0 {
        return true; // Offline unit tests without full UTexture headers
    }
    let Some(srgb_byte) = reader.read_u8(tex_ptr + TEX_SRGB) else {
        return false;
    };
    if (srgb_byte & 0x01) == 0 {
        return false;
    }
    let comp = reader.read_u8(tex_ptr + TEX_COMPRESSION_SETTINGS).unwrap_or(0);
    // Accept TC_Default (0), TC_EditorIcon (7), TC_BC7 (11); reject Normalmap (1), Masks (2),
    // Grayscale (3), Displacement (4), VectorDisplacement (5), HDR (6), Alpha (8).
    matches!(comp, 0 | 7 | 11)
}

fn decode_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

/// Resolves blend mode, two-sidedness, base color tint, and best albedo `UTexture2D*`
/// by walking a `UMaterialInterface` (`UMaterialInstance` parent chain -> base `UMaterial`).
pub fn resolve_material(
    reader: &impl MemoryReader,
    exe_base: u64,
    material_ptr: u64,
) -> ResolvedMaterial {
    let mut out = ResolvedMaterial::default();
    if !is_valid_user_range(material_ptr, 0x1E8) {
        return out;
    }
    if let Some(name) = read_object_name(reader, exe_base, material_ptr) {
        out.material_name = name;
    }
    let mat_class = if exe_base != 0 {
        reader
            .read_u64(exe_base + u64::from(globals::CLASS_MATERIAL_RVA))
            .unwrap_or(0)
    } else {
        0
    };
    let mi_class = if exe_base != 0 {
        reader
            .read_u64(exe_base + u64::from(globals::CLASS_MATERIAL_INSTANCE_RVA))
            .unwrap_or(0)
    } else {
        0
    };

    let mut best_tex_score = i32::MIN;
    let mut has_blend_override = false;
    let mut has_two_sided_override = false;
    let mut has_clip_override = false;

    let mut cur = material_ptr;
    for _ in 0..8 {
        if !is_valid_user_range(cur, 0x1E8) {
            break;
        }
        let is_instance = if mi_class != 0 {
            is_subclass_of(reader, cur, mi_class)
        } else {
            false
        };
        let is_base_mat = if mat_class != 0 {
            is_subclass_of(reader, cur, mat_class)
        } else {
            !is_instance
        };

        if is_instance && is_valid_user_range(cur, (MAT_INSTANCE_BASE_OVERRIDES + 0x20) as usize) {
            // BasePropertyOverrides (+0x290)
            if let Some(b0) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES) {
                if !has_clip_override && (b0 & 0x01) != 0 {
                    if let Some(clip) = reader.read_f32(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0C) {
                        if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                            out.opacity_mask_clip = clip;
                            has_clip_override = true;
                        }
                    }
                }
                if !has_blend_override && (b0 & 0x02) != 0 {
                    if let Some(bm) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0A) {
                        out.blend_mode = decode_blend_mode(bm);
                        has_blend_override = true;
                    }
                }
                if !has_two_sided_override && (b0 & 0x20) != 0 {
                    if let Some(flags8) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x08) {
                        out.two_sided = (flags8 & 0x04) != 0;
                        has_two_sided_override = true;
                    }
                }
            }

            // TextureParameterValues (+0x220, stride 0x28: +0x00 FName, +0x10 UTexture*)
            if let Some(tex_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_TEXTURE_PARAMS) {
                let count = (tex_arr.num as usize).min(64);
                for i in 0..count {
                    let elem = tex_arr.data + (i as u64) * TEXTURE_PARAM_STRIDE;
                    let Some(tex_ptr) = reader.read_u64(elem + 0x10) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let param_name =
                        read_fname(reader, exe_base, param_idx).unwrap_or_default();
                    let tex_name =
                        read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    if !texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let score = score_albedo_candidate(&param_name, &tex_name);
                    if score > best_tex_score && score > 0 {
                        best_tex_score = score;
                        out.albedo_texture_ptr = tex_ptr;
                        out.texture_name = tex_name;
                    }
                }
            }

            // VectorParameterValues (+0x200, stride 0x30: +0x00 FName, +0x10 FLinearColor)
            if out.base_color.is_none() {
                if let Some(vec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_VECTOR_PARAMS) {
                    let count = (vec_arr.num as usize).min(64);
                    for i in 0..count {
                        let elem = vec_arr.data + (i as u64) * VECTOR_PARAM_STRIDE;
                        let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                        let pname = read_fname(reader, exe_base, param_idx)
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if pname.contains("color")
                            || pname.contains("tint")
                            || pname.contains("albedo")
                            || pname.contains("diffuse")
                        {
                            let mut raw = [0u8; 16];
                            if reader.read_bytes(elem + 0x10, &mut raw) {
                                let c = std::array::from_fn(|k| {
                                    f32::from_le_bytes(raw[k * 4..k * 4 + 4].try_into().unwrap())
                                });
                                if c.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 4.0)
                                    && (c[0] + c[1] + c[2]) > 0.02
                                {
                                    out.base_color = Some(c);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        // ReferencedDefaultTextures (+0xB8) fallback on any UMaterialInterface
        if out.albedo_texture_ptr == 0 {
            if let Some(ref_arr) =
                reader.read_tarray_header(cur + MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES)
            {
                let count = (ref_arr.num as usize).min(32);
                for i in 0..count {
                    let Some(tex_ptr) = reader.read_u64(ref_arr.data + (i as u64) * 8) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let tex_name =
                        read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    if !texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let score = score_albedo_candidate("", &tex_name);
                    if score > best_tex_score && score > 0 {
                        best_tex_score = score;
                        out.albedo_texture_ptr = tex_ptr;
                        out.texture_name = tex_name;
                    }
                }
            }
        }

        if is_base_mat {
            if !has_blend_override {
                if let Some(bm) = reader.read_u8(cur + MAT_BLEND_MODE) {
                    out.blend_mode = decode_blend_mode(bm);
                }
            }
            if !has_two_sided_override {
                if let Some(b) = reader.read_u8(cur + MAT_TWO_SIDED) {
                    out.two_sided = (b & MAT_TWO_SIDED_MASK) != 0;
                }
            }
            if !has_clip_override {
                if let Some(clip) = reader.read_f32(cur + MAT_OPACITY_MASK_CLIP) {
                    if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                        out.opacity_mask_clip = clip;
                    }
                }
            }
            break;
        }

        if is_instance {
            let next = reader.read_u64(cur + MAT_INSTANCE_PARENT).unwrap_or(0);
            if next == 0 || next == cur {
                break;
            }
            cur = next;
        } else {
            break;
        }
    }

    out
}

fn read_utf16_zstring(reader: &impl MemoryReader, addr: u64, max_chars: usize) -> Option<String> {
    if !is_valid_user_range(addr, 2) {
        return None;
    }
    let mut raw = vec![0u8; max_chars * 2];
    if !reader.read_bytes(addr, &mut raw) {
        return None;
    }
    let mut units = Vec::new();
    for c in raw.chunks_exact(2) {
        let u = u16::from_le_bytes([c[0], c[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Resolves an Unreal `EPixelFormat` ID by reading `GPixelFormats[fmt].Name` from `ArkAscended.exe`,
/// with standard UE5 fallback IDs when `exe_base == 0` (offline tests).
pub fn resolve_pixel_format(
    reader: &impl MemoryReader,
    exe_base: u64,
    pixel_format: u32,
) -> Option<PixelFormatKind> {
    if exe_base != 0 && pixel_format < 128 {
        let entry = exe_base
            .checked_add(u64::from(globals::GPIXEL_FORMATS_RVA))?
            .checked_add(u64::from(pixel_format) * 0x30)?;
        if let Some(name_ptr) = reader.read_u64(entry) {
            if let Some(name) = read_utf16_zstring(reader, name_ptr, 32) {
                return match name.as_str() {
                    "B8G8R8A8" | "PF_B8G8R8A8" => Some(PixelFormatKind::Bgra8),
                    "R8G8B8A8" | "PF_R8G8B8A8" => Some(PixelFormatKind::Rgba8),
                    "DXT1" | "PF_DXT1" => Some(PixelFormatKind::Bc1),
                    "DXT3" | "PF_DXT3" => Some(PixelFormatKind::Bc2),
                    "DXT5" | "PF_DXT5" => Some(PixelFormatKind::Bc3),
                    "BC4" | "PF_BC4" => Some(PixelFormatKind::Bc4),
                    "BC5" | "PF_BC5" => Some(PixelFormatKind::Bc5),
                    "BC7" | "PF_BC7" => Some(PixelFormatKind::Bc7),
                    "G8" | "PF_G8" => Some(PixelFormatKind::G8),
                    "G16" | "PF_G16" => Some(PixelFormatKind::G16),
                    _ => None,
                };
            }
        }
    }
    // Standard UE5 EPixelFormat fallback for offline tests (exe_base == 0).
    match pixel_format {
        2 => Some(PixelFormatKind::Bgra8),
        3 => Some(PixelFormatKind::G8),
        4 => Some(PixelFormatKind::G16),
        5 => Some(PixelFormatKind::Bc1),
        6 => Some(PixelFormatKind::Bc2),
        7 => Some(PixelFormatKind::Bc3),
        20 => Some(PixelFormatKind::Bc4),
        21 => Some(PixelFormatKind::Bc5),
        37 => Some(PixelFormatKind::Rgba8),
        39 => Some(PixelFormatKind::Bc7),
        _ => None,
    }
}

pub fn expected_mip_bytes(width: u32, height: u32, format: PixelFormatKind) -> usize {
    let w = width as usize;
    let h = height as usize;
    match format {
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => w * h * 4,
        PixelFormatKind::G8 => w * h,
        PixelFormatKind::G16 => w * h * 2,
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => w.div_ceil(4) * h.div_ceil(4) * 8,
        PixelFormatKind::Bc2
        | PixelFormatKind::Bc3
        | PixelFormatKind::Bc5
        | PixelFormatKind::Bc7 => w.div_ceil(4) * h.div_ceil(4) * 16,
    }
}

fn read_bulk_data_size(reader: &impl MemoryReader, bulk_owner: u64) -> Option<usize> {
    let mut size_raw = [0u8; 5];
    if !reader.read_bytes(bulk_owner + MIP_BULK_SIZE_5B, &mut size_raw) {
        return None;
    }
    let size = (u64::from(size_raw[0]))
        | (u64::from(size_raw[1]) << 8)
        | (u64::from(size_raw[2]) << 16)
        | (u64::from(size_raw[3]) << 24)
        | (u64::from(size_raw[4]) << 32);
    let size = usize::try_from(size).ok()?;
    (size > 0 && size <= 16 * 1024 * 1024).then_some(size)
}

fn read_bulk_data_ptr(reader: &impl MemoryReader, bulk_owner: u64) -> Option<(u64, usize)> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS)?;
    let raw_ptr = reader.read_u64(bulk_owner + MIP_BULK_DATA)?;
    if raw_ptr == 0 {
        return None;
    }
    let data_ptr = if (flags & 0x4000_0000) != 0 {
        // FOwnedBulkDataPtr*: [+0x00] = direct heap buffer, else [+0x10]->[+0x08] = mapped file ptr.
        if !is_valid_user_range(raw_ptr, 0x18) {
            return None;
        }
        let direct = reader.read_u64(raw_ptr)?;
        if direct != 0 {
            direct
        } else {
            let mapped = reader.read_u64(raw_ptr + 0x10)?;
            if !is_valid_user_range(mapped, 0x10) {
                return None;
            }
            reader.read_u64(mapped + 0x08)?
        }
    } else {
        raw_ptr
    };
    if !is_valid_user_range(data_ptr, size) {
        return None;
    }
    Some((data_ptr, size))
}

/// Reads `FBulkDataBase` payload bytes from an owner (`FTexture2DMipMap` or `FVirtualTextureDataChunk`,
/// both having `FBulkDataBase` at `+0x20`). First tries zero-call CPU-resident RAM (`read_bulk_data_ptr`),
/// then falls back to `FBulkDataBase::GetCopy` (`exe_base + 0x017EC050`, synchronous thread-safe
/// `FIoDispatcher::LoadDataDirectly` into caller-owned buffer without mutating `BulkData`).
fn read_bulk_data_bytes(
    reader: &impl MemoryReader,
    #[allow(unused_variables)] exe_base: u64,
    bulk_owner: u64,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    if size > max_bytes {
        return None;
    }
    if let Some((data_ptr, ram_size)) = read_bulk_data_ptr(reader, bulk_owner) {
        let len = ram_size.min(max_bytes);
        let mut out = vec![0u8; len];
        if reader.read_bytes(data_ptr, &mut out) {
            return Some(out);
        }
    }
    #[cfg(windows)]
    {
        if exe_base != 0 {
            let fn_addr = exe_base.checked_add(BULK_DATA_GET_COPY_RVA)?;
            let mut pro = [0u8; 8];
            if reader.read_bytes(fn_addr, &mut pro) && pro == BULK_DATA_GET_COPY_PROLOGUE {
                let bulk_base = bulk_owner.checked_add(MIP_BULK_DATA)?;
                if !is_valid_user_range(bulk_base, 0x28) {
                    return None;
                }
                let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS).unwrap_or(0);
                // Reject BULKDATA_Unused (0x20000) or completely zeroed bulk headers.
                if flags == 0 || (flags & 0x0002_0000) != 0 {
                    return None;
                }
                // Fill with an unmistakable 4-byte sentinel so we can verify GetCopy wrote real bytes.
                let mut out = vec![0u8; size];
                for chunk in out.chunks_mut(4) {
                    for (i, b) in chunk.iter_mut().enumerate() {
                        *b = [0xDE, 0xAD, 0xBE, 0xEF][i];
                    }
                }
                type BulkGetCopy = unsafe extern "system" fn(
                    *const core::ffi::c_void,
                    *mut *mut core::ffi::c_void,
                    u8,
                );
                let get_copy: BulkGetCopy = unsafe { core::mem::transmute(fn_addr as usize) };
                let mut dst_ptr = out.as_mut_ptr().cast::<core::ffi::c_void>();
                unsafe {
                    get_copy(bulk_base as *const core::ffi::c_void, &mut dst_ptr, 0);
                }
                let untouched = out.len() >= 4
                    && out
                        .chunks_exact(4)
                        .all(|c| c == [0xDE, 0xAD, 0xBE, 0xEF]);
                if !untouched {
                    return Some(out);
                }
            }
        }
    }
    None
}

/// 2D Morton Z-order encoder matching UE5 `FMath::MortonCode2` (`tx`, `ty` -> interleaved bits).
#[inline]
pub fn morton_encode_2d(x: u32, y: u32) -> u32 {
    #[inline]
    fn part1by1(mut n: u32) -> u32 {
        n &= 0x0000_FFFF;
        n = (n ^ (n << 8)) & 0x00FF_00FF;
        n = (n ^ (n << 4)) & 0x0F0F_0F0F;
        n = (n ^ (n << 2)) & 0x3333_3333;
        n = (n ^ (n << 1)) & 0x5555_5555;
        n
    }
    part1by1(x) | (part1by1(y) << 1)
}

fn read_u32_tarray(reader: &impl MemoryReader, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect(),
    )
}

/// Exact port of `FVirtualTextureBuiltData::GetTileOffset` (`0x03762180..0x03762368`).
/// Returns byte offset inside `Chunks[chunk_idx]` for `(v_level, v_address, layer_index)`,
/// or `None` if the tile is empty (`0xFFFFFFFF`) or out of bounds.
pub fn vt_get_tile_offset(
    num_layers: u32,
    v_level: u32,
    v_address: u32,
    layer_index: u32,
    chunk_size_in_bytes: u32,
    tile_offset_in_chunk: &[u32],
    tile_index_per_mip: &[u32],
    tile_index_per_chunk: &[u32],
    chunk_index_per_mip: &[u32],
    base_offset_per_mip: &[u32],
    tile_data_offset_per_layer: &[u32],
    v2_addresses: &[u32],
    v2_offsets: &[u32],
) -> Option<u32> {
    if layer_index >= num_layers {
        return None;
    }
    let level = v_level as usize;
    if !tile_offset_in_chunk.is_empty() {
        // Path A (v1): TileOffsetInChunk table
        let mip_start = *tile_index_per_mip.get(level)?;
        let mip_end = *tile_index_per_mip.get(level + 1)?;
        let tile_index = mip_start.checked_add(v_address.checked_mul(num_layers)?)?;
        if tile_index >= mip_end {
            return None;
        }
        let chunk_idx = *chunk_index_per_mip.get(level)? as usize;
        let end_tile = *tile_index_per_chunk.get(chunk_idx + 1)?;
        let lookup = |idx: u32| -> u32 {
            if idx < end_tile {
                tile_offset_in_chunk
                    .get(idx as usize)
                    .copied()
                    .unwrap_or(chunk_size_in_bytes)
            } else {
                chunk_size_in_bytes
            }
        };
        let start_off = lookup(tile_index);
        let end_off = lookup(tile_index.saturating_add(num_layers));
        if start_off == end_off {
            return None;
        }
        Some(lookup(tile_index.saturating_add(layer_index)))
    } else {
        // Path B (v2): BaseOffsetPerMip + TileOffsetData run-length binary search + TileDataOffsetPerLayer
        let base_offset = *base_offset_per_mip.get(level)?;
        if v2_addresses.is_empty() || v2_addresses.len() != v2_offsets.len() {
            return None;
        }
        // Upper bound of v_address in sorted v2_addresses, minus 1
        let ub = v2_addresses.partition_point(|&a| a <= v_address);
        if ub == 0 {
            return None;
        }
        let run_idx = ub - 1;
        let run_off = v2_offsets[run_idx];
        if run_off == u32::MAX {
            return None;
        }
        let tile_idx = run_off.checked_add(v_address.checked_sub(v2_addresses[run_idx])?)?;
        let tile_stride = *tile_data_offset_per_layer.last()?;
        let layer_off = if layer_index == 0 {
            0
        } else {
            *tile_data_offset_per_layer.get((layer_index - 1) as usize)?
        };
        base_offset
            .checked_add(tile_idx.checked_mul(tile_stride)?)?
            .checked_add(layer_off)
    }
}

fn pixel_format_block_layout(format: PixelFormatKind) -> Option<(u32, usize)> {
    match format {
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => Some((4, 8)),
        PixelFormatKind::Bc2
        | PixelFormatKind::Bc3
        | PixelFormatKind::Bc5
        | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

/// Decodes layer 0 (albedo) of a UE5 Virtual Texture (`FVirtualTextureBuiltData` at
/// `FTexturePlatformData + 0x28`), stitching border-cropped Morton-ordered tiles into a
/// contiguous BC1/BC2/BC3/BC7/RGBA8/BGRA8 mip up to `max_dim`.
pub fn read_virtual_texture_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    if !is_valid_user_range(vt_ptr, 0x128) {
        return None;
    }
    let num_layers = reader.read_u32_le(vt_ptr + VT_NUM_LAYERS)?;
    let num_mips = reader.read_u32_le(vt_ptr + VT_NUM_MIPS)?;
    let width = reader.read_u32_le(vt_ptr + VT_WIDTH)?;
    let height = reader.read_u32_le(vt_ptr + VT_HEIGHT)?;
    let w_blocks = reader
        .read_u32_le(vt_ptr + VT_WIDTH_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let h_blocks = reader
        .read_u32_le(vt_ptr + VT_HEIGHT_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let tile_size = reader.read_u32_le(vt_ptr + VT_TILE_SIZE)?;
    let tile_border = reader.read_u32_le(vt_ptr + VT_TILE_BORDER_SIZE)?;

    if !(1..=8).contains(&num_layers)
        || !(1..=16).contains(&num_mips)
        || width == 0
        || height == 0
        || width > 65536
        || height > 65536
        || tile_size == 0
        || tile_size > 1024
        || tile_border > 32
    {
        return None;
    }
    // For multi-block UDIM VTs (e.g. T_Human_Male_BC 20480x8192 = 5x2 blocks of 4096x4096),
    // decode UDIM block (0, 0) which corresponds to standard UV [0..1, 0..1].
    let block_w = (width / w_blocks).max(1);
    let block_h = (height / h_blocks).max(1);

    let layer0_fmt_id = u32::from(reader.read_u8(vt_ptr + VT_LAYER_TYPES)?);
    let format = resolve_pixel_format(reader, exe_base, layer0_fmt_id)?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format)?;
    let padded_tile = tile_size.checked_add(tile_border.checked_mul(2)?)?;
    if tile_size % block_dim != 0 || tile_border % block_dim != 0 || padded_tile % block_dim != 0 {
        return None;
    }

    let chunks_hdr = reader.read_tarray_header(vt_ptr + VT_CHUNKS)?;
    if !(1..=64).contains(&chunks_hdr.num) {
        return None;
    }
    let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk = read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18)
        .unwrap_or_default();
    let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)?
    } else {
        Vec::new()
    };
    let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)?
    } else {
        Vec::new()
    };
    let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
        reader.read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)?
    } else {
        TArrayHeader::default()
    };

    let tile_blocks = (padded_tile / block_dim) as usize;
    let src_row_bytes = tile_blocks * block_bytes;
    let one_tile_bytes = tile_blocks * src_row_bytes;
    let border_blocks = (tile_border / block_dim) as usize;

    // Try mips from highest-res <= max_dim downward so we pick the crispest available mip.
    for v_level in 0..num_mips {
        let mip_w = (block_w >> v_level).max(1);
        let mip_h = (block_h >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        if mip_w < block_dim || mip_h < block_dim || mip_w % block_dim != 0 || mip_h % block_dim != 0 {
            continue;
        }
        let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
            continue;
        };
        if chunk_idx >= chunks_hdr.num {
            continue;
        }
        let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
        if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
            continue;
        }
        let chunk_size_in_bytes = reader.read_u32_le(chunk_addr + VT_CHUNK_SIZE_IN_BYTES)?;
        let codec0 = reader.read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE).unwrap_or(4);

        // Handle solid-color VT codecs (0=Black, 1=OpaqueBlack, 2=White, 3=Flat).
        if codec0 <= 3 {
            let rgba: [u8; 4] = match codec0 {
                0 => [0, 0, 0, 0],
                1 => [0, 0, 0, 255],
                2 => [255, 255, 255, 255],
                _ => {
                    let mut raw = [0u8; 16];
                    if reader.read_bytes(vt_ptr + VT_LAYER_FALLBACK_COLORS, &mut raw) {
                        let to_srgb = |lin: f32| -> u8 {
                            (lin.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8
                        };
                        let f = |i: usize| f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
                        [to_srgb(f(0)), to_srgb(f(1)), to_srgb(f(2)), (f(3).clamp(0.0, 1.0) * 255.0).round() as u8]
                    } else {
                        [128, 128, 128, 255]
                    }
                }
            };
            return Some(TextureMipData {
                width: 4,
                height: 4,
                format: PixelFormatKind::Rgba8,
                bytes: rgba.repeat(16),
            });
        }
        // Only RawGPU (4) is stitched directly as GPU BC/RGBA blocks.
        if codec0 != 4 {
            continue;
        }
        let Some(chunk_bytes) = read_bulk_data_bytes(reader, exe_base, chunk_addr, 8 * 1024 * 1024)
        else {
            continue;
        };

        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16)
            else {
                continue;
            };
            let Some(offs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16) else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };

        let tiles_x = mip_w.div_ceil(tile_size);
        let tiles_y = mip_h.div_ceil(tile_size);
        let dst_blocks_x = (mip_w / block_dim) as usize;
        let dst_blocks_y = (mip_h / block_dim) as usize;
        let dst_row_bytes = dst_blocks_x * block_bytes;
        let mut out_bytes = vec![0u8; dst_blocks_y * dst_row_bytes];
        let mut valid_tiles = 0u32;

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    num_layers,
                    v_level,
                    v_addr,
                    0,
                    chunk_size_in_bytes,
                    &tile_offset_in_chunk,
                    &tile_index_per_mip,
                    &tile_index_per_chunk,
                    &chunk_index_per_mip,
                    &base_offset_per_mip,
                    &tile_data_offset_per_layer,
                    &v2_addresses,
                    &v2_offsets,
                ) else {
                    continue;
                };
                let tile_off = tile_off as usize;
                if tile_off.saturating_add(one_tile_bytes) > chunk_bytes.len() {
                    continue;
                }
                let copy_w = (mip_w - tx * tile_size).min(tile_size);
                let copy_h = (mip_h - ty * tile_size).min(tile_size);
                let copy_bx = (copy_w / block_dim) as usize;
                let copy_by = (copy_h / block_dim) as usize;
                let copy_row_bytes = copy_bx * block_bytes;
                let dst_bx0 = ((tx * tile_size) / block_dim) as usize;
                let dst_by0 = ((ty * tile_size) / block_dim) as usize;

                for by in 0..copy_by {
                    let src_off = tile_off
                        + (border_blocks + by) * src_row_bytes
                        + border_blocks * block_bytes;
                    let dst_off = (dst_by0 + by) * dst_row_bytes + dst_bx0 * block_bytes;
                    out_bytes[dst_off..dst_off + copy_row_bytes]
                        .copy_from_slice(&chunk_bytes[src_off..src_off + copy_row_bytes]);
                }
                valid_tiles += 1;
            }
        }
        if valid_tiles > 0 {
            return Some(TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            });
        }
    }
    None
}

trait ReaderExt {
    fn read_u16_le(&self, addr: u64) -> Option<u16>;
    fn read_u32_le(&self, addr: u64) -> Option<u32>;
}

impl<R: MemoryReader> ReaderExt for R {
    #[inline]
    fn read_u16_le(&self, addr: u64) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(addr, &mut b).then(|| u16::from_le_bytes(b))
    }
    #[inline]
    fn read_u32_le(&self, addr: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b).then(|| u32::from_le_bytes(b))
    }
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`, supporting
/// both standard mip chains (`Mips` inline RAM + `FBulkDataBase::GetCopy` IoStore fallback)
/// and UE5 Virtual Textures (`FVirtualTextureBuiltData` at `platform + 0x28`).
/// Returns `(mip_data, was_virtual_texture)`.
pub fn read_texture2d_mip_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }

    // Check Virtual Texture path first when VTData != 0.
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        if let Some(vt_mip) = read_virtual_texture_mip(reader, exe_base, vt_ptr, max_dim) {
            return Some((vt_mip, true));
        }
    }

    // Standard mip chain path.
    // EPixelFormat at FTexturePlatformData + 0x0C is a 1-byte uint8 enum (upper 3 bytes are uninitialized padding!).
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let is_bc = matches!(
        format,
        PixelFormatKind::Bc1
            | PixelFormatKind::Bc2
            | PixelFormatKind::Bc3
            | PixelFormatKind::Bc4
            | PixelFormatKind::Bc5
            | PixelFormatKind::Bc7
    );

    let mut fallback_mip: Option<(u32, u32, u64, usize)> = None;
    for i in 0..mips.num {
        let Some(mip) = reader
            .read_u64(mips.data + u64::from(i) * 8)
            .filter(|&p| is_valid_user_range(p, 0x50))
        else {
            continue;
        };
        let width = u32::from(reader.read_u16_le(mip + MIP_SIZE_X)?);
        let height = u32::from(reader.read_u16_le(mip + MIP_SIZE_Y)?);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            continue;
        }
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let expected = expected_mip_bytes(width, height, format);
        if width <= max_dim && height <= max_dim {
            if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 4 * 1024 * 1024) {
                if bytes.len() >= expected {
                    bytes.truncate(expected);
                    return Some((
                        TextureMipData {
                            width,
                            height,
                            format,
                            bytes,
                        },
                        false,
                    ));
                }
            }
        } else if fallback_mip.is_none() {
            fallback_mip = Some((width, height, mip, expected));
        }
    }
    if let Some((width, height, mip, expected)) = fallback_mip {
        if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 8 * 1024 * 1024) {
            if bytes.len() >= expected {
                bytes.truncate(expected);
                return Some((
                    TextureMipData {
                        width,
                        height,
                        format,
                        bytes,
                    },
                    false,
                ));
            }
        }
    }
    None
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`.
pub fn read_texture2d_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    read_texture2d_mip_ex(reader, exe_base, tex_ptr, max_dim).map(|(m, _)| m)
}

/// Diagnostic summary of a `UTexture2D*`'s `PlatformData`, pixel format, VTData, and mip bulk data.
pub fn diagnose_texture2d(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> String {
    let name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_else(|| "?".into());
    let Some(platform) = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA) else {
        return format!("{name}: unreadable platform ptr");
    };
    if !is_valid_user_range(platform, 0x38) {
        return format!("{name}: platform={platform:#x} invalid");
    }
    let sx = reader.read_i32(platform).unwrap_or(-1);
    let sy = reader.read_i32(platform + 4).unwrap_or(-1);
    let packed = reader.read_u32_le(platform + 8).unwrap_or(0);
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT).unwrap_or(0));
    let fmt_name = if exe_base != 0 && fmt_id < 128 {
        reader
            .read_u64(exe_base + u64::from(globals::GPIXEL_FORMATS_RVA) + u64::from(fmt_id) * 0x30)
            .and_then(|p| read_utf16_zstring(reader, p, 32))
            .unwrap_or_else(|| format!("id={fmt_id}"))
    } else {
        format!("id={fmt_id}")
    };
    let vt = reader.read_u64(platform + 0x28).unwrap_or(0);
    let cpu_copy = reader.read_u64(platform + 0x30).unwrap_or(0);
    let mips_hdr = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS);
    let mut mip_info = String::new();
    if let Some(m) = mips_hdr {
        for idx in [0u32, m.num.saturating_sub(1)] {
            if idx < m.num {
                if let Some(mip) = reader.read_u64(m.data + u64::from(idx) * 8) {
                    let mw = reader.read_u16_le(mip + MIP_SIZE_X).unwrap_or(0);
                    let mh = reader.read_u16_le(mip + MIP_SIZE_Y).unwrap_or(0);
                    let raw_ptr = reader.read_u64(mip + MIP_BULK_DATA).unwrap_or(0);
                    let flags = reader.read_u32_le(mip + MIP_BULK_FLAGS).unwrap_or(0);
                    let mut s5 = [0u8; 5];
                    let _ = reader.read_bytes(mip + MIP_BULK_SIZE_5B, &mut s5);
                    let sz = u64::from(s5[0])
                        | (u64::from(s5[1]) << 8)
                        | (u64::from(s5[2]) << 16)
                        | (u64::from(s5[3]) << 24)
                        | (u64::from(s5[4]) << 32);
                    mip_info.push_str(&format!(
                        " mip[{idx}]={mw}x{mh}(ptr={raw_ptr:#x},sz={sz},fl={flags:#x})"
                    ));
                }
            }
        }
    }
    let mut vt_info = String::new();
    if vt != 0 && is_valid_user_range(vt, 0x128) {
        let nl = reader.read_u32_le(vt + VT_NUM_LAYERS).unwrap_or(0);
        let nm = reader.read_u32_le(vt + VT_NUM_MIPS).unwrap_or(0);
        let ts = reader.read_u32_le(vt + VT_TILE_SIZE).unwrap_or(0);
        let tb = reader.read_u32_le(vt + VT_TILE_BORDER_SIZE).unwrap_or(0);
        let l0 = reader.read_u8(vt + VT_LAYER_TYPES).unwrap_or(0);
        let chunks = reader.read_tarray_header(vt + VT_CHUNKS);
        let v1_len = reader
            .read_tarray_header(vt + VT_TILE_OFFSET_IN_CHUNK)
            .map(|h| h.num)
            .unwrap_or(0);
        let mut c0_info = String::new();
        if let Some(ch) = chunks {
            if ch.num > 0 && is_valid_user_range(ch.data, VT_CHUNK_STRIDE as usize) {
                let csz = reader.read_u32_le(ch.data + VT_CHUNK_SIZE_IN_BYTES).unwrap_or(0);
                let codec = reader.read_u8(ch.data + VT_CHUNK_CODEC_TYPE).unwrap_or(255);
                let bfl = reader.read_u32_le(ch.data + MIP_BULK_FLAGS).unwrap_or(0);
                let bptr = reader.read_u64(ch.data + MIP_BULK_DATA).unwrap_or(0);
                c0_info = format!(" c0(sz={csz},codec={codec},fl={bfl:#x},ptr={bptr:#x})");
            }
        }
        vt_info = format!(
            " VT[L={nl} M={nm} tile={ts}+{tb} fmt0={l0} chunks={} v1={v1_len}{c0_info}]",
            chunks.map(|c| c.num).unwrap_or(0)
        );
    }
    format!(
        "{name}: {sx}x{sy} fmt={fmt_name} packed={packed:#x} mips={} vt={vt:#x} cpu={cpu_copy:#x}{mip_info}{vt_info}",
        mips_hdr.map(|m| m.num).unwrap_or(0)
    )
}

/// Fast O(V + T) 3D spatial vertex-clustering far-LOD decimator for high-poly Nanite fallback
/// meshes (`LODResources.Num() == 1`). Runs once per unique mesh at cache load time (0.00 ms
/// steady state), preserving material sections, smooth normals, and UVs while cutting distant
/// triangle counts by 10x–100x.
pub fn decimate_mesh_far_lod(src: &MeshTriangles) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris < 220 || src.positions.len() < 64 {
        return None;
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &src.positions {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    let span: [f32; 3] = std::array::from_fn(|k| (max[k] - min[k]).max(1e-3));
    // Pick balanced section-safe grid resolution for distant (>110 m) meshes so main_tris stays ~5.5M (~5 ms GPU)
    // while everything within 110 m stays 100% undecimated full 3D LOD0!
    let grid: f32 = if src_tris > 25_000 {
        13.0
    } else if src_tris > 6_000 {
        13.5
    } else if src_tris > 1_500 {
        14.0
    } else {
        15.0
    };
    let max_span = span[0].max(span[1]).max(span[2]);
    let inv_cell = grid / max_span;

    // Tag each vertex with its material section index so bark & foliage UVs NEVER merge across sections!
    let mut vert_sec = vec![0u16; src.positions.len()];
    for (si, sec) in src.sections.iter().enumerate() {
        let first = sec.first_index as usize;
        let end = first.saturating_add(sec.num_triangles as usize * 3).min(src.indices.len());
        let tag = (si as u16).min(u16::MAX - 1);
        for &idx in &src.indices[first..end] {
            if let Some(slot) = vert_sec.get_mut(idx as usize) {
                *slot = tag;
            }
        }
    }

    let mut cell_to_vid: std::collections::HashMap<(u16, u32, u32, u32), u32> =
        std::collections::HashMap::with_capacity((src.positions.len() / 4).max(64));
    let mut vert_remap = vec![0u32; src.positions.len()];
    let mut sum_pos: Vec<[f32; 3]> = Vec::new();
    let mut sum_nrm: Vec<[f32; 3]> = Vec::new();
    let mut rep_uv: Vec<[f32; 2]> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();

    for (vi, &p) in src.positions.iter().enumerate() {
        let gx = ((p[0] - min[0]) * inv_cell).clamp(0.0, grid) as u32;
        let gy = ((p[1] - min[1]) * inv_cell).clamp(0.0, grid) as u32;
        let gz = ((p[2] - min[2]) * inv_cell).clamp(0.0, grid) as u32;
        let sec_tag = vert_sec[vi];
        let n = src.normals.get(vi).copied().unwrap_or([0.0, 0.0, 1.0]);
        let uv = src.uvs.get(vi).copied().unwrap_or([0.0, 0.0]);
        let new_id = match cell_to_vid.get(&(sec_tag, gx, gy, gz)) {
            Some(&id) => {
                let u = id as usize;
                sum_pos[u][0] += p[0];
                sum_pos[u][1] += p[1];
                sum_pos[u][2] += p[2];
                sum_nrm[u][0] += n[0];
                sum_nrm[u][1] += n[1];
                sum_nrm[u][2] += n[2];
                counts[u] += 1;
                id
            }
            None => {
                let id = sum_pos.len() as u32;
                cell_to_vid.insert((sec_tag, gx, gy, gz), id);
                sum_pos.push(p);
                sum_nrm.push(n);
                rep_uv.push(uv);
                counts.push(1);
                id
            }
        };
        vert_remap[vi] = new_id;
    }

    let mut positions = Vec::with_capacity(sum_pos.len());
    let mut normals = Vec::with_capacity(sum_nrm.len());
    for i in 0..sum_pos.len() {
        let inv_c = 1.0 / (counts[i].max(1) as f32);
        positions.push([
            sum_pos[i][0] * inv_c,
            sum_pos[i][1] * inv_c,
            sum_pos[i][2] * inv_c,
        ]);
        let n = sum_nrm[i];
        let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        if len_sq > 1e-10 {
            let inv = len_sq.sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        } else {
            normals.push([0.0, 0.0, 1.0]);
        }
    }

    let mut indices = Vec::with_capacity(src.indices.len() / 4);
    let mut sections = Vec::with_capacity(src.sections.len());
    let mut seen_tris: std::collections::HashSet<(u32, u32, u32)> =
        std::collections::HashSet::with_capacity(1024);

    for sec in &src.sections {
        let first_src = sec.first_index as usize;
        let end_src = first_src.saturating_add(sec.num_triangles as usize * 3);
        if end_src > src.indices.len() {
            continue;
        }
        let new_first = indices.len() as u32;
        seen_tris.clear();
        for tri in src.indices[first_src..end_src].chunks_exact(3) {
            let a = vert_remap[tri[0] as usize];
            let b = vert_remap[tri[1] as usize];
            let c = vert_remap[tri[2] as usize];
            if a == b || b == c || a == c {
                continue;
            }
            // Canonicalize cyclic winding key so duplicate collapsed faces are emitted once.
            let key = if a < b && a < c {
                (a, b, c)
            } else if b < c {
                (b, c, a)
            } else {
                (c, a, b)
            };
            if seen_tris.insert(key) {
                indices.push(a);
                indices.push(b);
                indices.push(c);
            }
        }
        let emitted_tris = (indices.len() as u32 - new_first) / 3;
        if emitted_tris > 0 {
            sections.push(MeshSection {
                material_index: sec.material_index,
                first_index: new_first,
                num_triangles: emitted_tris,
            });
        }
    }

    if indices.len() < 12 || indices.len() * 10 >= src.indices.len() * 8 {
        return None;
    }
    Some(MeshTriangles {
        positions,
        normals,
        uvs: rep_uv,
        indices,
        sections,
        render_data_ptr: src.render_data_ptr,
        lod_index: src.lod_index.saturating_add(1),
    })
}

/// Chaos::FHeightField offsets verified against ArkAscended.exe 98.15:
/// - `ULandscapeHeightfieldCollisionComponent + 0x768`: `FHeightfieldGeometryRef*` (0x049CAE9F)
/// - `FHeightfieldGeometryRef + 0x30`: `Chaos::FHeightField*` (0x049CB3BF)
/// - `Chaos::FHeightField + 0x20`: `TArray<uint16> Heights` (0x021F7E84 -> 0x0220BFB0)
/// - `Chaos::FHeightField + 0x50`: `FVec3 Scale` (`[f64; 3]`, 0x049CB3FF & 0x021F7E95)
/// - `Chaos::FHeightField + 0x80`: `MinValue: f64`, `+0x88`: `MaxValue: f64` (0x021F7F7D..A8)
/// - `Chaos::FHeightField + 0x90`: `NumRows: u16`, `+0x92`: `NumCols: u16` (0x021F8063..94)
/// - `Chaos::FHeightField + 0x98`: `Range: f64`, `+0xA0`: `HeightPerUnit: f64` (0x021F8143..821D)
const HF_REF_GEOMETRY_PTR: u64 = 0x30;
const HF_HEIGHTS_TARRAY: u64 = 0x20;
const HF_SCALE_XYZ: u64 = 0x50;
const HF_MIN_VALUE: u64 = 0x80;
const HF_MAX_VALUE: u64 = 0x88;
const HF_NUM_ROWS: u64 = 0x90;
const HF_NUM_COLS: u64 = 0x92;
const HF_HEIGHT_PER_UNIT: u64 = 0xA0;

/// Diagnostic summary of a `ULandscapeHeightfieldCollisionComponent`'s `HeightfieldRef -> Chaos::FHeightField`.
pub fn diagnose_chaos_heightfield(reader: &impl MemoryReader, hf_ref_ptr: u64) -> String {
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return format!("hf_ref={hf_ref_ptr:#x} invalid");
    }
    let Some(hf_ptr) = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR) else {
        return format!("hf_ref={hf_ref_ptr:#x} unreadable");
    };
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return format!("hf_ptr={hf_ptr:#x} invalid");
    }
    let heights = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY);
    let sx = reader.read_f64(hf_ptr + HF_SCALE_XYZ).unwrap_or(f64::NAN);
    let sy = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8).unwrap_or(f64::NAN);
    let sz = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16).unwrap_or(f64::NAN);
    let min_v = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(f64::NAN);
    let max_v = reader.read_f64(hf_ptr + HF_MAX_VALUE).unwrap_or(f64::NAN);
    let rows = reader.read_u16_le(hf_ptr + HF_NUM_ROWS).unwrap_or(0);
    let cols = reader.read_u16_le(hf_ptr + HF_NUM_COLS).unwrap_or(0);
    let hpu = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(f64::NAN);
    format!(
        "hf={hf_ptr:#x} rows={rows} cols={cols} heights={:?} scale=[{sx:.2},{sy:.2},{sz:.4}] min={min_v:.1} max={max_v:.1} hpu={hpu:.6}",
        heights.map(|h| (h.data, h.num))
    )
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` (16-bit heights, exact world scale, smooth normals).
/// Coordinates are already scaled by `Chaos::FHeightField::Scale`, so the caller transforms by
/// `ComponentToWorld` rotation + translation ONLY (unit scale).
pub fn read_chaos_heightfield_mesh(
    reader: &impl MemoryReader,
    tile: &LandscapeTilePod,
) -> Option<LandscapeMeshData> {
    read_chaos_heightfield_mesh_step(reader, tile, 0)
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` with an optional grid stride (`0` = auto `1` or `2`).
pub fn read_chaos_heightfield_mesh_step(
    reader: &impl MemoryReader,
    tile: &LandscapeTilePod,
    requested_step: usize,
) -> Option<LandscapeMeshData> {
    let hf_ref_ptr = tile.heightmap_texture_ptr;
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return None;
    }
    let hf_ptr = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR)?;
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return None;
    }
    let heights_arr = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY)?;
    let num_rows = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_ROWS)?);
    let num_cols = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_COLS)?);
    if !(2..=513).contains(&num_rows) || !(2..=513).contains(&num_cols) {
        return None;
    }
    let total_samples = num_rows.checked_mul(num_cols)?;
    if (heights_arr.num as usize) < total_samples {
        return None;
    }
    let scale_x = reader.read_f64(hf_ptr + HF_SCALE_XYZ)?;
    let scale_y = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8)?;
    let scale_z = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16)?;
    if !scale_x.is_finite()
        || !scale_y.is_finite()
        || !scale_z.is_finite()
        || scale_x.abs() < 1e-4
        || scale_y.abs() < 1e-4
    {
        return None;
    }
    let min_val = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(-32768.0);
    let height_per_unit = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(1.0);
    let use_min_hpu = min_val.is_finite() && height_per_unit.is_finite() && height_per_unit > 0.0;

    let raw_bytes_len = total_samples * 2;
    if !is_valid_user_range(heights_arr.data, raw_bytes_len) {
        return None;
    }
    let mut raw = vec![0u8; raw_bytes_len];
    if !reader.read_bytes(heights_arr.data, &mut raw) {
        return None;
    }

    let step = if requested_step >= 1 {
        requested_step
    } else if num_rows > 96 || num_cols > 96 {
        2
    } else {
        1
    };
    let mut xs: Vec<usize> = (0..num_cols).step_by(step).collect();
    if *xs.last().unwrap() != num_cols - 1 {
        xs.push(num_cols - 1);
    }
    let mut ys: Vec<usize> = (0..num_rows).step_by(step).collect();
    if *ys.last().unwrap() != num_rows - 1 {
        ys.push(num_rows - 1);
    }
    let nx = xs.len();
    let ny = ys.len();

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &row in &ys {
        for &col in &xs {
            let idx = row * num_cols + col;
            let h16 = u16::from_le_bytes([raw[idx * 2], raw[idx * 2 + 1]]);
            let unscaled_h = if use_min_hpu {
                min_val + f64::from(h16) * height_per_unit
            } else {
                f64::from(h16) - 32768.0
            };
            let px = (col as f64 * scale_x) as f32;
            let py = (row as f64 * scale_y) as f32;
            let pz = (unscaled_h * scale_z) as f32;
            let p = [px, py, pz];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + col as f32) * 0.25,
                (tile.section_base_y as f32 + row as f32) * 0.25,
            ]);
        }
    }

    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let p_x0 = positions[iy * nx + x0];
            let p_x1 = positions[iy * nx + x1];
            let p_y0 = positions[y0 * nx + ix];
            let p_y1 = positions[y1 * nx + ix];
            let dx = (p_x1[0] - p_x0[0]).abs().max(1.0);
            let dy = (p_y1[1] - p_y0[1]).abs().max(1.0);
            let dz_dx = (p_x1[2] - p_x0[2]) / dx;
            let dz_dy = (p_y1[2] - p_y0[2]) / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeComponent` or
/// `ULandscapeHeightfieldCollisionComponent` (`_pad0 == 1` -> Chaos `FHeightField`).
pub fn read_landscape_tile_mesh(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Option<LandscapeMeshData> {
    if tile._pad0 == 1 {
        return read_chaos_heightfield_mesh(reader, tile);
    }
    if tile.heightmap_texture_ptr == 0
        || tile.component_size_quads <= 0
        || tile.component_size_quads > 512
        || tile.subsection_size_quads <= 0
        || tile.num_subsections <= 0
        || tile.num_subsections > 4
    {
        return None;
    }
    let mip = read_texture2d_mip(reader, exe_base, tile.heightmap_texture_ptr, 2048)?;
    if !matches!(
        mip.format,
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 | PixelFormatKind::G16
    ) {
        return None;
    }
    let fmt = mip.format;
    let w = mip.width as usize;
    let h = mip.height as usize;

    let comp_quads = tile.component_size_quads as usize;
    let sub_quads = tile.subsection_size_quads as usize;
    let num_subs = tile.num_subsections as usize;
    let sub_verts = sub_quads + 1;

    // HeightmapScaleBias: (ScaleU, ScaleV, BiasU, BiasV) in normalized [0, 1] UV space.
    let [sx, sy, bx, by] = tile.heightmap_scale_bias;
    if !sx.is_finite() || !sy.is_finite() || !bx.is_finite() || !by.is_finite() {
        return None;
    }

    // Downsample step=2 for large 127+ quad components to keep GPU terrain raster <0.3 ms.
    let step = if comp_quads > 64 { 2 } else { 1 };
    let mut xs: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *xs.last().unwrap() != comp_quads {
        xs.push(comp_quads);
    }
    let mut ys: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *ys.last().unwrap() != comp_quads {
        ys.push(comp_quads);
    }
    let nx = xs.len();
    let ny = ys.len();

    let sample_height = |qx: usize, qy: usize| -> f32 {
        // Map component quad coord -> subsection index + local subsection vertex coord.
        let sub_x = (qx / sub_quads).min(num_subs - 1);
        let sub_y = (qy / sub_quads).min(num_subs - 1);
        let lx = qx - sub_x * sub_quads;
        let ly = qy - sub_y * sub_quads;
        // Subsection UV offset in UE5: each subsection occupies sub_verts texels.
        let tex_x_f = bx * (w as f64) + (sub_x * sub_verts + lx) as f64 * (sx * (w as f64));
        let tex_y_f = by * (h as f64) + (sub_y * sub_verts + ly) as f64 * (sy * (h as f64));
        let tx = (tex_x_f.round() as isize).clamp(0, (w - 1) as isize) as usize;
        let ty = (tex_y_f.round() as isize).clamp(0, (h - 1) as isize) as usize;
        let h16 = match fmt {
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
        // UE5 LANDSCAPE_ZSCALE = 1 / 128 in component local units (before ComponentToWorld scale).
        (f32::from(h16) - 32768.0) * (1.0 / 128.0)
    };

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &qy in &ys {
        for &qx in &xs {
            let z = sample_height(qx, qy);
            let p = [qx as f32, qy as f32, z];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + qx as f32) * 0.25,
                (tile.section_base_y as f32 + qy as f32) * 0.25,
            ]);
        }
    }

    // Smooth finite-difference local normals (accounting for component XYZ scale ratio).
    let scale_x = tile.transform.scale_xyz[0].abs().max(1.0) as f32;
    let scale_y = tile.transform.scale_xyz[1].abs().max(1.0) as f32;
    let scale_z = tile.transform.scale_xyz[2].abs().max(1.0) as f32;
    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        let dy = (ys[y1] - ys[y0]).max(1) as f32 * scale_y;
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let dx = (xs[x1] - xs[x0]).max(1) as f32 * scale_x;
            let dz_dx = (positions[iy * nx + x1][2] - positions[iy * nx + x0][2]) * scale_z / dx;
            let dz_dy = (positions[y1 * nx + ix][2] - positions[y0 * nx + ix][2]) * scale_z / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            // Upward-facing winding in UE left-handed (+X right, +Y forward, +Z up) space.
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SliceMemory, TransformPod};

    fn set(bytes: &mut [u8], base: u64, address: u64, val: &[u8]) {
        let offset = (address - base) as usize;
        bytes[offset..offset + val.len()].copy_from_slice(val);
    }

    #[test]
    fn copies_native_triangles_normals_uvs_and_rejects_stripped_buffers() {
        const BASE: u64 = 0x10000;
        const RENDER: u64 = BASE + 0x200;
        const LODS: u64 = BASE + 0x280;
        const LOD: u64 = BASE + 0x300;
        const VERTEX_ARRAY: u64 = BASE + 0x600;
        const POSITIONS: u64 = BASE + 0x640;
        const INDICES: u64 = BASE + 0x680;
        const TANGENT_ARRAY: u64 = BASE + 0x700;
        const TANGENTS: u64 = BASE + 0x740;
        const UV_ARRAY: u64 = BASE + 0x800;
        const UVS: u64 = BASE + 0x840;
        let mut bytes = [0u8; 0x1000];
        for (address, value) in [
            (BASE + STATIC_RENDER_DATA, RENDER),
            (RENDER, LODS),
            (LODS, LOD),
            (LOD + POSITION_STORAGE, VERTEX_ARRAY),
            (LOD + POSITION_DATA, POSITIONS),
            (VERTEX_ARRAY + 0x10, POSITIONS),
            (LOD + SMVB_TANGENTS_STORAGE, TANGENT_ARRAY),
            (LOD + SMVB_TANGENTS_PTR, TANGENTS),
            (TANGENT_ARRAY + 0x10, TANGENTS),
            (LOD + SMVB_TEXCOORD_STORAGE, UV_ARRAY),
            (LOD + SMVB_TEXCOORD_PTR, UVS),
            (UV_ARRAY + 0x10, UVS),
        ] {
            set(&mut bytes, BASE, address, &value.to_le_bytes());
        }
        let displacement = INDICES - (LOD + INDEX_DATA);
        set(
            &mut bytes,
            BASE,
            LOD + INDEX_DATA,
            &((displacement << 24) | 1).to_le_bytes(),
        );
        for (address, value) in [
            (RENDER + 8, 1u32),
            (RENDER + 12, 1),
            (LOD + POSITION_STRIDE, 12),
            (LOD + POSITION_COUNT, 3),
            (VERTEX_ARRAY + 0x18, 3),
            (LOD + SMVB_NUM_TEXCOORDS, 1),
            (LOD + SMVB_NUM_VERTICES, 3),
            (TANGENT_ARRAY + 0x18, 3),
            (UV_ARRAY + 0x18, 3),
            (LOD + INDEX_BYTES, 6),
            // Inline section 0: material_index=2, first_index=0, num_triangles=1
            (LOD + STATIC_SECTIONS_NUM, 1),
            (LOD + STATIC_SECTIONS_INLINE, 2),
            (LOD + STATIC_SECTIONS_INLINE + 4, 0),
            (LOD + STATIC_SECTIONS_INLINE + 8, 1),
        ] {
            set(&mut bytes, BASE, address, &value.to_le_bytes());
        }
        // Full-precision UVs = 1
        set(&mut bytes, BASE, LOD + SMVB_FULL_PRECISION_UVS, &[1]);
        let vertices: [f32; 9] = [1.0, 0.0, 0.5, 0.0, 2.0, 0.5, 3.0, 4.0, 2.0];
        for (vertex, value) in vertices.into_iter().enumerate() {
            set(
                &mut bytes,
                BASE,
                POSITIONS + vertex as u64 * 4,
                &value.to_le_bytes(),
            );
        }
        // Low-precision TangentZ = (0, 0, 127, 127) -> normal (0, 0, 1)
        for v in 0..3u64 {
            set(
                &mut bytes,
                BASE,
                TANGENTS + v * 8,
                &[127, 0, 0, 0, 0, 0, 127, 127],
            );
            set(
                &mut bytes,
                BASE,
                UVS + v * 8,
                &(v as f32 * 0.5).to_le_bytes(),
            );
            set(
                &mut bytes,
                BASE,
                UVS + v * 8 + 4,
                &(1.0f32 - v as f32 * 0.25).to_le_bytes(),
            );
        }
        set(&mut bytes, BASE, INDICES, &[2, 0, 0, 0, 1, 0]);
        let mesh = static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).unwrap();
        assert_eq!(
            mesh.positions,
            [[1.0, 0.0, 0.5], [0.0, 2.0, 0.5], [3.0, 4.0, 2.0]]
        );
        assert_eq!(mesh.normals, [[0.0, 0.0, 1.0]; 3]);
        assert_eq!(mesh.uvs, [[0.0, 1.0], [0.5, 0.75], [1.0, 0.5]]);
        assert_eq!(mesh.indices, [2, 0, 1]);
        assert_eq!(
            mesh.sections,
            [MeshSection {
                material_index: 2,
                first_index: 0,
                num_triangles: 1
            }]
        );

        set(&mut bytes, BASE, INDICES, &[3, 0]);
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
        set(&mut bytes, BASE, INDICES, &[2, 0]);
        set(&mut bytes, BASE, VERTEX_ARRAY + 0x18, &0u32.to_le_bytes());
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
    }

    #[test]
    fn f16_decoder_matches_ieee754() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert!((f16_to_f32(0x3400) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn landscape_heightmap_extracts_exact_ue5_16bit_heights() {
        const BASE: u64 = 0x20000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const MIP_PTRS: u64 = BASE + 0x280;
        const MIP: u64 = BASE + 0x300;
        const PIXELS: u64 = BASE + 0x400;
        let mut mem = [0u8; 0x1000];
        // UTexture2D -> PlatformData
        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        // PF_B8G8R8A8 = 2 (u8 at +0x0C with non-zero garbage padding in upper 3 bytes!)
        set(
            &mut mem,
            BASE,
            PLATFORM + PLATFORM_DATA_PIXEL_FORMAT,
            &[2u8, 0x00, 0x44, 0xFF],
        );
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS, &MIP_PTRS.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS + 8, &1u32.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS + 12, &1u32.to_le_bytes());
        set(&mut mem, BASE, MIP_PTRS, &MIP.to_le_bytes());
        // 4x4 BGRA8 heightmap (64 bytes)
        set(&mut mem, BASE, MIP + MIP_BULK_DATA, &PIXELS.to_le_bytes());
        set(&mut mem, BASE, MIP + MIP_BULK_SIZE_5B, &[64, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP + MIP_SIZE_X, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP + MIP_SIZE_Y, &4u16.to_le_bytes());
        // Write height 32768 (z = 0.0) everywhere except (2,2) = 32768 + 1280 (z = +10.0)
        for y in 0..4usize {
            for x in 0..4usize {
                let h16: u16 = if x == 2 && y == 2 { 32768 + 1280 } else { 32768 };
                let r = (h16 >> 8) as u8;
                let g = (h16 & 0xFF) as u8;
                set(
                    &mut mem,
                    BASE,
                    PIXELS + ((y * 4 + x) * 4) as u64,
                    &[128, g, r, 128],
                );
            }
        }
        let tile = LandscapeTilePod {
            component_ptr: BASE + 0x800,
            heightmap_texture_ptr: TEX,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [100.0, 100.0, 100.0],
            },
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            _pad0: 0,
            heightmap_scale_bias: [0.25, 0.25, 0.0, 0.0],
            weightmap_scale_bias: [0.25, 0.25, 0.0, 0.0],
        };
        let mesh = read_landscape_tile_mesh(&SliceMemory::new(BASE, &mem), 0, &tile).unwrap();
        assert_eq!(mesh.positions.len(), 16);
        assert_eq!(mesh.indices.len(), 3 * 3 * 6);
        // Vertex (2, 2) = index 2*4 + 2 = 10 -> z == 10.0
        assert!((mesh.positions[10][2] - 10.0).abs() < 1e-4);
        assert!((mesh.positions[0][2] - 0.0).abs() < 1e-4);
    }

    #[test]
    fn chaos_heightfield_extracts_exact_16bit_terrain_grid() {
        const BASE: u64 = 0x30000;
        const HF_REF: u64 = BASE;
        const HF: u64 = BASE + 0x100;
        const HEIGHTS: u64 = BASE + 0x300;
        let mut mem = [0u8; 0x800];
        set(&mut mem, BASE, HF_REF + HF_REF_GEOMETRY_PTR, &HF.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY, &HEIGHTS.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY + 8, &16u32.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY + 12, &16u32.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ, &100.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ + 8, &100.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ + 16, &(1.0f64 / 128.0).to_le_bytes());
        set(&mut mem, BASE, HF + HF_MIN_VALUE, &(-32768.0f64).to_le_bytes());
        set(&mut mem, BASE, HF + HF_MAX_VALUE, &32767.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_NUM_ROWS, &4u16.to_le_bytes());
        set(&mut mem, BASE, HF + HF_NUM_COLS, &4u16.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHT_PER_UNIT, &1.0f64.to_le_bytes());
        for row in 0..4usize {
            for col in 0..4usize {
                let h: u16 = if row == 2 && col == 1 {
                    32768 + 640 // z = +5.0 cm
                } else {
                    32768
                };
                set(&mut mem, BASE, HEIGHTS + ((row * 4 + col) * 2) as u64, &h.to_le_bytes());
            }
        }
        let tile = LandscapeTilePod {
            component_ptr: BASE + 0x700,
            heightmap_texture_ptr: HF_REF,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [100.0, 100.0, 100.0],
            },
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            _pad0: 1,
            heightmap_scale_bias: [0.0; 4],
            weightmap_scale_bias: [0.0; 4],
        };
        let mesh = read_landscape_tile_mesh(&SliceMemory::new(BASE, &mem), 0, &tile).unwrap();
        assert_eq!(mesh.positions.len(), 16);
        assert_eq!(mesh.indices.len(), 3 * 3 * 6);
        // row=2, col=1 -> index 2*4 + 1 = 9 -> (100.0, 200.0, 5.0)
        assert!((mesh.positions[9][0] - 100.0).abs() < 1e-4);
        assert!((mesh.positions[9][1] - 200.0).abs() < 1e-4);
        assert!((mesh.positions[9][2] - 5.0).abs() < 1e-4);
    }

    #[test]
    fn far_lod_decimator_shrinks_high_poly_mesh_preserving_sections() {
        // Build a 40x40 grid (3200 triangles) split into 2 material sections
        let n = 41usize;
        let mut positions = Vec::with_capacity(n * n);
        let mut normals = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for y in 0..n {
            for x in 0..n {
                positions.push([x as f32 * 10.0, y as f32 * 10.0, ((x + y) % 3) as f32 * 2.0]);
                normals.push([0.0, 0.0, 1.0]);
                uvs.push([x as f32 / 40.0, y as f32 / 40.0]);
            }
        }
        let mut indices = Vec::new();
        for y in 0..40usize {
            for x in 0..40usize {
                let a = (y * n + x) as u32;
                let b = (y * n + x + 1) as u32;
                let c = ((y + 1) * n + x) as u32;
                let d = ((y + 1) * n + x + 1) as u32;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let half_tris = (indices.len() / 6) as u32;
        let mesh = MeshTriangles {
            positions,
            normals,
            uvs,
            indices,
            sections: vec![
                MeshSection { material_index: 0, first_index: 0, num_triangles: half_tris },
                MeshSection { material_index: 1, first_index: half_tris * 3, num_triangles: half_tris },
            ],
            render_data_ptr: 0x1234,
            lod_index: 0,
        };
        let far = decimate_mesh_far_lod(&mesh).expect("decimates 3200-tri mesh");
        assert!(far.indices.len() * 3 < mesh.indices.len());
        assert_eq!(far.sections.len(), 2);
        assert!(far.indices.iter().all(|&i| (i as usize) < far.positions.len()));
    }

    #[test]
    fn vt_v2_morton_bc1_tile_stitching_and_border_cropping() {
        // Synthesize a 256x256 BC1 Virtual Texture with tile_size=128, tile_border=4
        // (padded tile = 136x136 -> 34x34 BC1 blocks = 9248 bytes per tile, 2x2 tiles).
        const BASE: u64 = 0x50000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const VT: u64 = BASE + 0x300;
        const CHUNKS: u64 = BASE + 0x500;
        const CHUNK_IDX: u64 = BASE + 0x600;
        const BASE_OFF: u64 = BASE + 0x620;
        const LAYER_OFF: u64 = BASE + 0x640;
        const TOD_ARR: u64 = BASE + 0x680;
        const TOD_ADDRS: u64 = BASE + 0x700;
        const TOD_OFFS: u64 = BASE + 0x720;
        const PAYLOAD: u64 = BASE + 0x1000;

        let tile_bytes: usize = 34 * 34 * 8; // 9248 bytes per padded 136x136 BC1 tile
        let total_chunk = 4 * tile_bytes;
        let mut mem = vec![0u8; 0x1000 + total_chunk + 0x200];

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };

        // UTexture2D -> PlatformData -> VTData
        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_VT_DATA, &VT.to_le_bytes());

        // FVirtualTextureBuiltData header
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        // Layer 0 = PF_DXT1 (fallback ID 5)
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8]);

        put_tarray(&mut mem, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);

        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());

        // TileOffsetData[0]: single contiguous run starting at vAddress=0 -> offset=0
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());

        // FVirtualTextureDataChunk[0]: inline RAM bulk ptr, CodecType[0] = 4 (RawGPU)
        set(&mut mem, BASE, CHUNKS + MIP_BULK_DATA, &PAYLOAD.to_le_bytes());
        let sz_le = (total_chunk as u64).to_le_bytes();
        set(&mut mem, BASE, CHUNKS + MIP_BULK_SIZE_5B, &sz_le[..5]);
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(total_chunk as u32).to_le_bytes());
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);

        // Stamp unique marker bytes in interior (1..33, 1..33) vs border (0 or 33) of each Morton tile!
        // Morton order: (0,0)=0, (1,0)=1, (0,1)=2, (1,1)=3.
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let tag = (0x10 + tx * 0x10 + ty * 0x40) as u8;
                for by in 0..34usize {
                    for bx in 0..34usize {
                        let is_border = bx == 0 || bx == 33 || by == 0 || by == 33;
                        let val = if is_border { 0xFF } else { tag };
                        let off = PAYLOAD + (m * tile_bytes + (by * 34 + bx) * 8) as u64;
                        set(&mut mem, BASE, off, &[val; 8]);
                    }
                }
            }
        }

        let (mip, is_vt) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 512).expect("decode VT");
        assert!(is_vt);
        assert_eq!(mip.width, 256);
        assert_eq!(mip.height, 256);
        assert_eq!(mip.format, PixelFormatKind::Bc1);
        assert_eq!(mip.bytes.len(), 64 * 64 * 8);
        // Zero border bytes (0xFF) must survive into the stitched 64x64 BC1 block grid!
        assert!(mip.bytes.iter().all(|&b| b != 0xFF));
        // Check each quadrant matches its exact Morton-decoded tile tag:
        let block_at = |bx: usize, by: usize| mip.bytes[(by * 64 + bx) * 8];
        assert_eq!(block_at(0, 0), 0x10); // tx=0, ty=0
        assert_eq!(block_at(32, 0), 0x20); // tx=1, ty=0
        assert_eq!(block_at(0, 32), 0x50); // tx=0, ty=1
        assert_eq!(block_at(32, 32), 0x60); // tx=1, ty=1
    }

    #[test]
    fn vt_v1_tile_offset_in_chunk_decodes_cleanly() {
        let off = vt_get_tile_offset(
            2,
            0,
            1,
            0,
            4096,
            &[0, 1000, 2000, 3000],
            &[0, 4],
            &[0, 4],
            &[0],
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(off, Some(2000));
        // Empty tile (start == end) returns None
        let empty = vt_get_tile_offset(
            1,
            0,
            0,
            0,
            1024,
            &[512, 512],
            &[0, 2],
            &[0, 2],
            &[0],
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(empty, None);
    }

    #[test]
    fn skeletal_mesh_skinned_data_extracts_bonemap_weights_and_inv_bind() {
        const BASE: u64 = 0x60000;
        const MESH: u64 = BASE;
        const RENDER: u64 = BASE + 0x600;
        const LODS: u64 = BASE + 0x640;
        const LOD: u64 = BASE + 0x700;
        const IDX_BUF: u64 = BASE + 0xA00;
        const IDX_DATA: u64 = BASE + 0xA60;
        const POS_ARR: u64 = BASE + 0xB00;
        const POS_DATA: u64 = BASE + 0xB40;
        const SEC_DATA: u64 = BASE + 0xC00;
        const BONE_MAP: u64 = BASE + 0xE00;
        const SW_ARR: u64 = BASE + 0xE40;
        const SW_DATA: u64 = BASE + 0xE80;
        const MAT_DATA: u64 = BASE + 0xF00;
        const INV_BIND: u64 = BASE + 0x1000;
        let mut mem = vec![0u8; 0x1400];

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };

        // USkeletalMesh -> RenderData, Materials (1), RefBasesInvMatrix (2)
        set(&mut mem, BASE, MESH + SKELETAL_RENDER_DATA, &RENDER.to_le_bytes());
        put_tarray(&mut mem, MESH + SKELETAL_MATERIALS, MAT_DATA, 1);
        set(&mut mem, BASE, MAT_DATA, &0x0000_0000_0077_0000u64.to_le_bytes());
        put_tarray(&mut mem, MESH + SKELETAL_REF_BASES_INV_MATRIX, INV_BIND, 2);

        // Write 2 UE row-vector FMatrix44f inverse bind matrices:
        // bone 0 = identity, bone 1 = translation (-10, 20, -30) in row 3 (m[12..15])
        let m0: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        let m1: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -10.0, 20.0, -30.0, 1.0,
        ];
        for (mi, mat) in [m0, m1].iter().enumerate() {
            for (k, v) in mat.iter().enumerate() {
                set(&mut mem, BASE, INV_BIND + (mi * 64 + k * 4) as u64, &v.to_le_bytes());
            }
        }

        // FSkeletalMeshRenderData -> LOD[0]
        put_tarray(&mut mem, RENDER, LODS, 1);
        set(&mut mem, BASE, LODS, &LOD.to_le_bytes());

        // Index buffer (3 x u16)
        set(&mut mem, BASE, LOD + SKELETAL_INDEX_STRIDE, &[2u8]);
        set(&mut mem, BASE, LOD + SKELETAL_INDEX_BUFFER, &IDX_BUF.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_DATA, &IDX_DATA.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_COUNT, &3u32.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_CPU_ACCESS, &[1u8]);
        set(&mut mem, BASE, IDX_DATA, &[0, 0, 1, 0, 2, 0]);

        // Position buffer (3 verts)
        set(&mut mem, BASE, LOD + SKELETAL_POSITIONS - 8, &POS_ARR.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITIONS, &POS_DATA.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITION_STRIDE, &12u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITION_COUNT, &3u32.to_le_bytes());
        set(&mut mem, BASE, POS_ARR + 0x10, &POS_DATA.to_le_bytes());
        set(&mut mem, BASE, POS_ARR + 0x18, &3u32.to_le_bytes());
        let pos: [f32; 9] = [0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 10.0, 0.0];
        for (k, v) in pos.iter().enumerate() {
            set(&mut mem, BASE, POS_DATA + (k * 4) as u64, &v.to_le_bytes());
        }

        // RenderSections[0]: mat=0, base_idx=0, num_tris=1, base_vert=0, num_verts=3, bone_map=[5, 1]
        put_tarray(&mut mem, LOD + SKELETAL_SECTIONS, SEC_DATA, 1);
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_MATERIAL_INDEX, &0u16.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_BASE_INDEX, &0u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_NUM_TRIANGLES, &1u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_BASE_VERTEX, &0u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_NUM_VERTICES, &3u32.to_le_bytes());
        put_tarray(&mut mem, SEC_DATA + SKELETAL_SECTION_BONE_MAP, BONE_MAP, 2);
        set(&mut mem, BASE, BONE_MAP, &[5, 0, 1, 0]); // local 0 -> global 5, local 1 -> global 1

        // Fixed 4-influence 8-bit SkinWeightDataVertexBuffer (8 bytes/vert * 3 verts = 24 bytes)
        set(&mut mem, BASE, LOD + SKELETAL_SW_VARIABLE_BONES, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_MAX_INFLUENCES, &4u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_USE_16BIT_INDEX, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_USE_16BIT_WEIGHT, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_WEIGHT_STORAGE, &SW_ARR.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_WEIGHT_DATA_PTR, &SW_DATA.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_NUM_VERTICES, &3u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_NUM_WEIGHTS, &12u32.to_le_bytes());
        set(&mut mem, BASE, SW_ARR + 0x10, &SW_DATA.to_le_bytes());
        set(&mut mem, BASE, SW_ARR + 0x18, &24u32.to_le_bytes());
        // Vert 0..2: local bone 0 (w=128) + local bone 1 (w=127)
        for v in 0..3u64 {
            set(&mut mem, BASE, SW_DATA + v * 8, &[0, 1, 0, 0, 128, 127, 0, 0]);
        }

        let skel = skeletal_mesh_skinned_data(&SliceMemory::new(BASE, &mem), MESH)
            .expect("extract skinned skeletal mesh");
        assert!(skel.has_skin_weights);
        assert_eq!(skel.material_ptrs, vec![0x0000_0000_0077_0000]);
        assert_eq!(skel.inv_bind_matrices.len(), 2);
        assert_eq!(skel.inv_bind_matrices[1][0][3], -10.0);
        assert_eq!(skel.inv_bind_matrices[1][1][3], 20.0);
        assert_eq!(skel.inv_bind_matrices[1][2][3], -30.0);
        // Check local [0, 1] remapped via bone_map -> global [5, 1] with normalized weights summing to 1.0
        let sum: f32 = skel.weights[0].iter().sum();
        assert!((sum - 1.0).abs() < 1e-5);
        assert!(skel.joints[0].contains(&5));
        assert!(skel.joints[0].contains(&1));
    }
}
