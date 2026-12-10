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
// (0x0357A028, 0x0357A1A6), and FRawStaticIndexBuffer16/32 RHI upload
// (0x0348EF00, 0x0348F050). Use the CPU array count, not the cached GPU count.
const SKELETAL_RENDER_DATA: u64 = 0x180;
const SKELETAL_INDEX_STRIDE: u64 = 0x48;
const SKELETAL_INDEX_BUFFER: u64 = 0x50;
const SKELETAL_INDEX_DATA: u64 = 0x28;
const SKELETAL_INDEX_COUNT: u64 = 0x30;
const SKELETAL_INDEX_CPU_ACCESS: u64 = 0x38;
const SKELETAL_POSITIONS: u64 = 0x108;
const SKELETAL_POSITION_STRIDE: u64 = 0x110;
const SKELETAL_POSITION_COUNT: u64 = 0x114;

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

/// Maximum preferred vertex count when selecting a crisp near-camera static mesh LOD.
const PREFERRED_MAX_NEAR_LOD_VERTICES: usize = 8_192;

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
        tangents_ptr: 0,
        high_precision_tangents: false,
        texcoords_ptr: 0,
        num_texcoords: 0,
        full_precision_uvs: false,
        lod_ptr: 0,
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

/// Copy both a crisp near-camera LOD (`<= 8,192` verts) and a fast distant coarsest LOD (if distinct).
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

    let mut near_cand: Option<(u32, u64, u64, MeshBuffers)> = None;
    let mut coarsest_cand: Option<(u32, u64, u64, MeshBuffers)> = None;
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
        if near_cand.is_none() && buffers.vertex_count <= PREFERRED_MAX_NEAR_LOD_VERTICES {
            near_cand = Some((index, slot, lod, buffers));
        }
        // Always update coarsest_cand as index increases (higher LOD index = fewer triangles).
        coarsest_cand = Some((index, slot, lod, buffers));
    }
    let primary = near_cand.or(coarsest_cand)?;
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
    let far_mesh = coarsest_cand
        .filter(|c| c.0 != primary.0 && c.3.index_bytes < primary.3.index_bytes)
        .and_then(read_checked);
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
    // Strongly reject normal/roughness/ORM/mask/noise/LUT/height/flow/spline maps.
    for bad in [
        "normal", "_nrm", "_nor", "bump", "rough", "metal", "spec", "orm", "arm", "rma", "mra",
        "mrao", "ao", "ambient", "occlusion", "mask", "noise", "lut", "detail", "flow", "height",
        "disp", "emissive", "opacity", "subsurface", "sss", "fuzz", "aniso", "cavity", "curv",
        "wind", "sdf", "cloud", "caustic", "shadow", "lightmap", "splat", "weight", "packed",
        "_comp", "composite", "ord", "foam", "ripple", "wave", "wetness", "rainbow", "debug", "uv", "grid",
        "checker", "spline", "river",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    if t.ends_with("_n") || t.ends_with("_r") || t.ends_with("_m") || t.ends_with("_s")
        || t.ends_with("_e") || t.ends_with("_h") || t.ends_with("_a")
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

fn read_bulk_data_ptr(reader: &impl MemoryReader, mip: u64) -> Option<(u64, usize)> {
    let mut size_raw = [0u8; 5];
    if !reader.read_bytes(mip + MIP_BULK_SIZE_5B, &mut size_raw) {
        return None;
    }
    let size = (u64::from(size_raw[0]))
        | (u64::from(size_raw[1]) << 8)
        | (u64::from(size_raw[2]) << 16)
        | (u64::from(size_raw[3]) << 24)
        | (u64::from(size_raw[4]) << 32);
    let size = usize::try_from(size).ok()?;
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }
    let flags = reader.read_u32_le(mip + MIP_BULK_FLAGS)?;
    let raw_ptr = reader.read_u64(mip + MIP_BULK_DATA)?;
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

/// Reads the highest-resolution CPU-resident mip (up to `max_dim`) from a `UTexture2D*`.
pub fn read_texture2d_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }
    // EPixelFormat at FTexturePlatformData + 0x0C is a 1-byte uint8 enum (upper 3 bytes are uninitialized padding!).
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let mut fallback: Option<(u32, u32, u64, usize)> = None;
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
        // BC compressed textures require multiple-of-4 dimensions for wgpu (or >=4).
        let is_bc = matches!(
            format,
            PixelFormatKind::Bc1
                | PixelFormatKind::Bc2
                | PixelFormatKind::Bc3
                | PixelFormatKind::Bc4
                | PixelFormatKind::Bc5
                | PixelFormatKind::Bc7
        );
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let Some((data_ptr, size)) = read_bulk_data_ptr(reader, mip) else {
            continue;
        };
        let expected = expected_mip_bytes(width, height, format);
        if size < expected {
            continue;
        }
        if width <= max_dim && height <= max_dim {
            let mut bytes = vec![0u8; expected];
            if reader.read_bytes(data_ptr, &mut bytes) {
                return Some(TextureMipData {
                    width,
                    height,
                    format,
                    bytes,
                });
            }
        } else if fallback.is_none() {
            fallback = Some((width, height, data_ptr, expected));
        }
    }
    if let Some((width, height, data_ptr, expected)) = fallback {
        let mut bytes = vec![0u8; expected];
        if reader.read_bytes(data_ptr, &mut bytes) {
            return Some(TextureMipData {
                width,
                height,
                format,
                bytes,
            });
        }
    }
    None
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
    format!(
        "{name}: {sx}x{sy} fmt={fmt_name} packed={packed:#x} mips={} vt={vt:#x} cpu={cpu_copy:#x}{mip_info}",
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
    // Pick grid resolution to land distant (>90m) trees/bushes/rocks around ~80–280 triangles.
    let grid: f32 = if src_tris > 25_000 {
        8.0
    } else if src_tris > 6_000 {
        10.0
    } else if src_tris > 1_500 {
        11.0
    } else {
        12.0
    };
    let max_span = span[0].max(span[1]).max(span[2]);
    let inv_cell = grid / max_span;

    let mut cell_to_vid: std::collections::HashMap<(u32, u32, u32), u32> =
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
        let n = src.normals.get(vi).copied().unwrap_or([0.0, 0.0, 1.0]);
        let uv = src.uvs.get(vi).copied().unwrap_or([0.0, 0.0]);
        let new_id = match cell_to_vid.get(&(gx, gy, gz)) {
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
                cell_to_vid.insert((gx, gy, gz), id);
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

    if indices.len() < 12 || indices.len() * 2 >= src.indices.len() {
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
}
