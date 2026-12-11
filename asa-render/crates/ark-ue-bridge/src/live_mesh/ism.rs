//! Instanced static mesh (ISM) batch/cull-distance extraction and FNamePool / UObject name decoding.

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::{globals, InstancedStaticMeshBatchPod, MemoryReader, CLIENT_98_15_LAYOUT};

const UOBJECT_NAME_PRIVATE: u64 = 0x18;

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
