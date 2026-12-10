//! CPU-resident ASA 98.15 mesh triangle data and ISM instance transforms.

use crate::extract::{is_valid_user_range, TArrayHeader, MAX_SAFE_ARRAY_ELEMENTS};
use crate::{InstancedStaticMeshBatchPod, MemoryReader, CLIENT_98_15_LAYOUT};

// UStaticMesh GetSectionFromStaticMesh (0x056B7A4E) and its copy loop
// (0x056B7BC3, 0x056B7C28, 0x056B7C75). The byte count and wide flag
// also appear in the LOD resource accounting at 0x03644AC3.
const STATIC_RENDER_DATA: u64 = 0xF0;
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

pub struct MeshTriangles {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MeshBuffers {
    positions: u64,
    vertex_count: usize,
    indices: u64,
    index_bytes: usize,
    index_stride: usize,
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

fn static_buffers(reader: &impl MemoryReader, lod: u64) -> Option<MeshBuffers> {
    if reader.read_i32(lod + POSITION_STRIDE)? != 12 {
        return None;
    }
    let vertex_count = usize::try_from(reader.read_i32(lod + POSITION_COUNT)?).ok()?;
    Some(MeshBuffers {
        positions: position_buffer(
            reader,
            lod + POSITION_STORAGE,
            lod + POSITION_DATA,
            vertex_count,
        )?,
        vertex_count,
        indices: array_data(reader, lod + INDEX_DATA)?,
        index_bytes: usize::try_from(reader.read_i32(lod + INDEX_BYTES)?).ok()?,
        index_stride: match reader.read_u8(lod + INDEX_WIDE)? {
            0 => 2,
            1 => 4,
            _ => return None,
        },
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
    })
}

fn read_triangles(reader: &impl MemoryReader, buffers: MeshBuffers) -> Option<MeshTriangles> {
    let MeshBuffers {
        positions,
        vertex_count,
        indices,
        index_bytes,
        index_stride,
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
    Some(MeshTriangles { positions, indices })
}

/// Copy one resident LOD, favoring lower-detail LODs for the parallel proof render.
/// Read through a guarded reader and reject a changed descriptor after copying.
pub fn static_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    mesh_triangles(reader, mesh, STATIC_RENDER_DATA, |lod| {
        static_buffers(reader, lod)
    })
}

/// Copy a CPU-resident skeletal LOD in its bind pose. The live bone palette and
/// inverse bind transforms must be applied separately to reproduce the animated pose.
pub fn skeletal_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    mesh_triangles(reader, mesh, SKELETAL_RENDER_DATA, |lod| {
        skeletal_buffers(reader, lod)
    })
}

fn mesh_triangles(
    reader: &impl MemoryReader,
    mesh: u64,
    render_offset: u64,
    describe: impl Fn(u64) -> Option<MeshBuffers>,
) -> Option<MeshTriangles> {
    let field = mesh.checked_add(render_offset)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }
    for index in (0..lods.num).rev() {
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
        if let Some(triangles) = read_triangles(reader, buffers) {
            if reader.read_u64(field) == Some(render)
                && reader.read_tarray_header(render) == Some(lods)
                && reader.read_u64(slot) == Some(lod)
                && describe(lod) == Some(buffers)
            {
                return Some(triangles);
            }
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    #[test]
    fn copies_native_triangles_and_rejects_stripped_or_invalid_buffers() {
        const BASE: u64 = 0x10000;
        const RENDER: u64 = BASE + 0x200;
        const LODS: u64 = BASE + 0x280;
        const LOD: u64 = BASE + 0x300;
        const VERTEX_ARRAY: u64 = BASE + 0x600;
        const POSITIONS: u64 = BASE + 0x640;
        const INDICES: u64 = BASE + 0x680;
        let mut bytes = [0; 0x1000];
        fn set(bytes: &mut [u8], address: u64, val: &[u8]) {
            let offset = (address - BASE) as usize;
            bytes[offset..offset + val.len()].copy_from_slice(val);
        }
        for (address, value) in [
            (BASE + STATIC_RENDER_DATA, RENDER),
            (RENDER, LODS),
            (LODS, LOD),
            (LOD + POSITION_STORAGE, VERTEX_ARRAY),
            (LOD + POSITION_DATA, POSITIONS),
            (VERTEX_ARRAY + 0x10, POSITIONS),
        ] {
            set(&mut bytes, address, &value.to_le_bytes());
        }
        let displacement = INDICES - (LOD + INDEX_DATA);
        set(
            &mut bytes,
            LOD + INDEX_DATA,
            &((displacement << 24) | 1).to_le_bytes(),
        );
        for (address, value) in [
            (RENDER + 8, 1u32),
            (RENDER + 12, 1),
            (LOD + POSITION_STRIDE, 12),
            (LOD + POSITION_COUNT, 3),
            (VERTEX_ARRAY + 0x18, 3),
            (LOD + INDEX_BYTES, 6),
        ] {
            set(&mut bytes, address, &value.to_le_bytes());
        }
        let vertices: [f32; 9] = [1.0, 0.0, 0.5, 0.0, 2.0, 0.5, 3.0, 4.0, 2.0];
        for (vertex, value) in vertices.into_iter().enumerate() {
            set(
                &mut bytes,
                POSITIONS + vertex as u64 * 4,
                &value.to_le_bytes(),
            );
        }
        set(&mut bytes, INDICES, &[2, 0, 0, 0, 1, 0]);
        let mesh = static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).unwrap();
        assert_eq!(
            mesh.positions,
            [[1.0, 0.0, 0.5], [0.0, 2.0, 0.5], [3.0, 4.0, 2.0]]
        );
        assert_eq!(mesh.indices, [2, 0, 1]);

        set(&mut bytes, INDICES, &[3, 0]);
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
        set(&mut bytes, INDICES, &[2, 0]);
        set(&mut bytes, VERTEX_ARRAY + 0x18, &0u32.to_le_bytes());
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
    }
}
