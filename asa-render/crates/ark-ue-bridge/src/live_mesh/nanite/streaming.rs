//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::{format::*, meta::*};
use crate::extract::{is_valid_user_range, MemoryReader, MAX_SAFE_ARRAY_ELEMENTS};
use std::collections::BTreeMap;

/// Reads and resolves UE 5.8.3 `FByteBulkData` (`FBulkDataBase`, `0x28` bytes),
/// returning `(raw_ptr_field, resolved_cpu_data_ptr, bulk_size_bytes, bulk_flags)`.
///
/// Mirrors `FBulkData::Copy` (`0x017EC050..0x017EC0E0`):
/// - `BulkDataSize` is a 5-byte little-endian 40-bit unsigned integer at `+0x08..+0x0D`.
/// - When `(BulkDataFlags & 0x4000_0000) == 0`, `[+0x00]` is a direct `uint8*` pointer.
/// - When `(BulkDataFlags & 0x4000_0000) != 0`, `[+0x00]` is a `FOwnedBulkDataPtr*`:
///   use `[owned + 0x00]` (`AllocatedData`) if non-null, else `[owned + 0x10]` (`MappedRegion`) -> `[region + 0x08]` (`MappedPtr`).
pub fn resolve_byte_bulk_data(reader: &impl MemoryReader, bulk_addr: u64) -> Option<(u64, u64, u64, u32)> {
    if !is_valid_user_range(bulk_addr, 0x28) {
        return None;
    }
    let raw_ptr = reader.read_u64(bulk_addr + offsets::FBULKDATA_DATA_PTR)?;
    let mut size_bytes = [0u8; 5];
    if !reader.read_bytes(bulk_addr + offsets::FBULKDATA_SIZE_5B, &mut size_bytes) {
        return None;
    }
    let bulk_size = u64::from(size_bytes[0])
        | (u64::from(size_bytes[1]) << 8)
        | (u64::from(size_bytes[2]) << 16)
        | (u64::from(size_bytes[3]) << 24)
        | (u64::from(size_bytes[4]) << 32);
    let flags = mem_read_u32(reader, bulk_addr + offsets::FBULKDATA_FLAGS)?;

    let resolved_data_ptr = if raw_ptr == 0 {
        0
    } else if (flags & offsets::FBULKDATA_FLAG_OWNED_PTR) == 0 {
        raw_ptr
    } else if is_valid_user_range(raw_ptr, offsets::FOWNED_BULK_DATA_SIZEOF) {
        let alloc_ptr = reader
            .read_u64(raw_ptr + offsets::FOWNED_BULK_DATA_ALLOCATED_PTR)
            .unwrap_or(0);
        if alloc_ptr != 0 {
            alloc_ptr
        } else {
            let mapped_region = reader
                .read_u64(raw_ptr + offsets::FOWNED_BULK_DATA_MAPPED_REGION)
                .unwrap_or(0);
            if mapped_region != 0 && is_valid_user_range(mapped_region, 0x10) {
                reader
                    .read_u64(mapped_region + offsets::IMAPPED_FILE_REGION_MAPPED_PTR)
                    .unwrap_or(0)
            } else {
                0
            }
        }
    } else {
        0
    };

    Some((raw_ptr, resolved_data_ptr, bulk_size, flags))
}

/// Reads a `TArray<u8>` header allowing up to `MAX_SAFE_ROOT_DATA_BYTES` (larger than
/// `MAX_SAFE_ARRAY_ELEMENTS` because multi-root-page meshes can exceed 1 MiB of byte data).
pub(crate) fn read_byte_tarray_header(reader: &impl MemoryReader, addr: u64) -> Option<(u64, u32)> {
    let mut raw = [0u8; 16];
    if !reader.read_bytes(addr, &mut raw) {
        return None;
    }
    let data = u64::from_le_bytes(raw[0..8].try_into().ok()?);
    let num = i32::from_le_bytes(raw[8..12].try_into().ok()?);
    let max = i32::from_le_bytes(raw[12..16].try_into().ok()?);
    if num < 0 || max < 0 || num > max || (num as usize) > offsets::MAX_SAFE_ROOT_DATA_BYTES {
        return None;
    }
    if num > 0 && !is_valid_user_range(data, num as usize) {
        return None;
    }
    Some((data, num as u32))
}

/// Safely reads `Nanite::FResources::PageStreamingStates` (`20` bytes per entry).
pub fn read_nanite_page_streaming_states(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
) -> Option<Vec<PageStreamingState>> {
    let count = meta.page_streaming_states_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(offsets::FPAGE_STREAMING_STATE_STRIDE)?;
    if !is_valid_user_range(meta.page_streaming_states_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_streaming_states_ptr, &mut raw) {
        return None;
    }
    let mut states = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(offsets::FPAGE_STREAMING_STATE_STRIDE) {
        states.push(PageStreamingState::parse(chunk)?);
    }
    Some(states)
}

/// Safely reads `Nanite::FResources::HierarchyNodes` (`240` bytes per `FPackedHierarchyNode`).
pub fn read_nanite_hierarchy_nodes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
) -> Option<Vec<PackedHierarchyNode>> {
    let count = meta.hierarchy_nodes_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(offsets::FPACKED_HIERARCHY_NODE_STRIDE)?;
    if !is_valid_user_range(meta.hierarchy_nodes_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.hierarchy_nodes_ptr, &mut raw) {
        return None;
    }
    let mut nodes = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(offsets::FPACKED_HIERARCHY_NODE_STRIDE) {
        nodes.push(PackedHierarchyNode::parse(chunk)?);
    }
    Some(nodes)
}

/// Safely copies one resident root page (`root_page_index < meta.num_root_pages`) from
/// `Nanite::FResources::RootData` using `PageStreamingStates[root_page_index]`.
///
/// The returned bytes start at `FFixupChunk` (`Magic == 0x464E`) followed immediately by
/// `PageDiskData` (`PageSize` bytes), matching `ProcessNewResources` (`0x0349E200..0x0349E2E9`).
pub fn read_nanite_root_page_bytes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    root_page_index: u32,
) -> Option<Vec<u8>> {
    if !meta.has_resident_root_data() || root_page_index >= meta.num_root_pages {
        return None;
    }
    let st = states.get(root_page_index as usize)?;
    let bulk_off = st.bulk_offset as usize;
    let bulk_size = st.bulk_size as usize;
    if bulk_size == 0 || bulk_size > offsets::MAX_SAFE_PAGE_BYTES {
        return None;
    }
    let end = bulk_off.checked_add(bulk_size)?;
    if end > meta.root_data_len as usize {
        return None;
    }
    let addr = meta.root_data_ptr.checked_add(bulk_off as u64)?;
    if !is_valid_user_range(addr, bulk_size) {
        return None;
    }
    let mut buf = vec![0u8; bulk_size];
    reader.read_bytes(addr, &mut buf).then_some(buf)
}

/// Safely reads `Nanite::FResources::HierarchyRootOffsets` (`TArray<uint32>` at `+0x48`).
pub fn read_nanite_hierarchy_root_offsets(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u32>> {
    let count = meta.hierarchy_root_offsets_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(4)?;
    if !is_valid_user_range(meta.hierarchy_root_offsets_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.hierarchy_root_offsets_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// Safely reads `Nanite::FResources::PageDependencies` (`TArray<uint16>` at `+0x68`).
pub fn read_nanite_page_dependencies(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u16>> {
    let count = meta.page_dependencies_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(2)?;
    if !is_valid_user_range(meta.page_dependencies_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_dependencies_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(2) {
        out.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Some(out)
}

/// Safely reads `Nanite::FResources::PageRangeLookup` (`TArray<FPageRangeKey>` / `u32` at `+0xA8`).
/// Binary-verified @ `0x03488181`, `0x034ADAC0`.
pub fn read_nanite_page_range_lookup(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u32>> {
    let count = meta.page_range_lookup_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(4)?;
    if !is_valid_user_range(meta.page_range_lookup_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_range_lookup_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// Safely copies one CPU-resident streaming page (`page_index >= meta.num_root_pages`) from
/// `Nanite::FResources::StreamablePages` (`FByteBulkData` at `+0x10`, supporting both direct
/// bulk pointers and `FOwnedBulkDataPtr` -> `AllocatedData` / `MappedRegion->MappedPtr`).
pub fn read_nanite_streamable_page_bytes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    page_index: u32,
) -> Option<Vec<u8>> {
    if !meta.has_resident_streamable_pages() || page_index < meta.num_root_pages {
        return None;
    }
    let st = states.get(page_index as usize)?;
    let bulk_off = u64::from(st.bulk_offset);
    let bulk_size = st.bulk_size as usize;
    if bulk_size == 0 || bulk_size > offsets::MAX_SAFE_PAGE_BYTES {
        return None;
    }
    let end = bulk_off.checked_add(bulk_size as u64)?;
    if end > meta.streamable_pages_size {
        return None;
    }
    let addr = meta.streamable_pages_data_ptr.checked_add(bulk_off)?;
    if !is_valid_user_range(addr, bulk_size) {
        return None;
    }
    let mut buf = vec![0u8; bulk_size];
    reader.read_bytes(addr, &mut buf).then_some(buf)
}

/// Scans `Nanite::GStreamingManager::PendingPages` (`exe_base + 0x0DAB3490 + 0x5B0`, stride `0x28`)
/// for CPU-staged leaf pages matching `meta.runtime_resource_id` whose staging buffer begins with
/// `NANITE_FIXUP_MAGIC` (`0x464E`), verified against `InstallReadyPages` (`0x0349F826..0x0349F8DF`).
pub fn read_streaming_manager_staged_pages(
    reader: &impl MemoryReader,
    exe_base: u64,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
) -> BTreeMap<u32, Vec<u8>> {
    let mut out = BTreeMap::new();
    if exe_base == 0 || !meta.is_registered_in_streaming_manager() || states.len() <= meta.num_root_pages as usize {
        return out;
    }
    let Some(sm_ptr) = exe_base.checked_add(offsets::GSTREAMING_MANAGER_RVA) else {
        return out;
    };
    if !is_valid_user_range(sm_ptr, offsets::FSM_MIN_SIZEOF) {
        return out;
    }
    let Some(pending_hdr) = reader.read_tarray_header(sm_ptr + offsets::FSM_PENDING_PAGES) else {
        return out;
    };
    let count = (pending_hdr.num as usize).min(4_096);
    if count == 0 {
        return out;
    }
    let Some(byte_len) = count.checked_mul(offsets::FSM_PENDING_PAGE_STRIDE) else {
        return out;
    };
    if !is_valid_user_range(pending_hdr.data, byte_len) {
        return out;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(pending_hdr.data, &mut raw) {
        return out;
    }

    for entry in raw.chunks_exact(offsets::FSM_PENDING_PAGE_STRIDE) {
        let Some(res_id) = rd_u32(entry, offsets::FSM_PENDING_PAGE_RESOURCE_ID as usize) else {
            continue;
        };
        if res_id != meta.runtime_resource_id {
            continue;
        }
        let Some(page_idx) = rd_u32(entry, offsets::FSM_PENDING_PAGE_INDEX as usize) else {
            continue;
        };
        if page_idx < meta.num_root_pages || (page_idx as usize) >= states.len() {
            continue;
        }
        if out.contains_key(&page_idx) {
            continue;
        }
        let mem_handle = u64::from_le_bytes(entry[0..8].try_into().unwrap());
        if !is_valid_user_range(mem_handle, 8) {
            continue;
        }
        let Some(page_buf_ptr) = reader.read_u64(mem_handle) else {
            continue;
        };
        let st = &states[page_idx as usize];
        let bulk_size = st.bulk_size as usize;
        if bulk_size < offsets::FFIXUP_CHUNK_HEADER_SIZE
            || bulk_size > offsets::MAX_SAFE_PAGE_BYTES
            || !is_valid_user_range(page_buf_ptr, bulk_size)
        {
            continue;
        }
        if mem_read_u16(reader, page_buf_ptr) != Some(offsets::NANITE_FIXUP_MAGIC) {
            continue;
        }
        let mut buf = vec![0u8; bulk_size];
        if reader.read_bytes(page_buf_ptr, &mut buf) {
            out.insert(page_idx, buf);
        }
    }
    out
}

/// Inspects `Nanite::GStreamingManager::RegisteredResources` (`+0x10`) and
/// `RegisteredVirtualPages` (`+0x580`, `TArray<uint16>`) to list all streaming page indices
/// (`>= num_root_pages`) currently installed on the GPU (`GPUPageIndex != 0xFFFF`).
pub fn read_streaming_manager_resident_virtual_pages(
    reader: &impl MemoryReader,
    exe_base: u64,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
) -> Vec<u32> {
    let mut resident = Vec::new();
    if exe_base == 0 || !meta.is_registered_in_streaming_manager() || states.len() <= meta.num_root_pages as usize {
        return resident;
    }
    let Some(sm_ptr) = exe_base.checked_add(offsets::GSTREAMING_MANAGER_RVA) else {
        return resident;
    };
    if !is_valid_user_range(sm_ptr, offsets::FSM_MIN_SIZEOF) {
        return resident;
    }
    let Some(res_data) = reader.read_u64(sm_ptr + offsets::FSM_REGISTERED_RESOURCES_DATA) else {
        return resident;
    };
    let Some(res_num) = mem_read_u32(reader, sm_ptr + offsets::FSM_REGISTERED_RESOURCES_NUM) else {
        return resident;
    };
    let slot_idx = meta.runtime_resource_id & offsets::FSM_RESOURCE_ID_INDEX_MASK;
    if slot_idx >= res_num {
        return resident;
    }
    let Some(slot_addr) =
        res_data.checked_add(u64::from(slot_idx).saturating_mul(offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64))
    else {
        return resident;
    };
    if !is_valid_user_range(slot_addr, offsets::FSM_REGISTERED_RESOURCE_STRIDE) {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID) != Some(meta.runtime_resource_id) {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS).unwrap_or(1) & 1 != 0 {
        return resident;
    }
    let Some(vpage_start) = mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START) else {
        return resident;
    };
    let Some(vpages_hdr) = reader.read_tarray_header(sm_ptr + offsets::FSM_REGISTERED_VIRTUAL_PAGES) else {
        return resident;
    };
    let num_vpages = vpages_hdr.num as usize;
    let first_idx = vpage_start as usize + meta.num_root_pages as usize;
    let count = states.len() - meta.num_root_pages as usize;
    if first_idx.saturating_add(count) > num_vpages {
        return resident;
    }
    let Some(read_addr) = vpages_hdr.data.checked_add((first_idx as u64).saturating_mul(2)) else {
        return resident;
    };
    let byte_len = count * 2;
    if !is_valid_user_range(read_addr, byte_len) {
        return resident;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(read_addr, &mut raw) {
        return resident;
    }
    for (i, chunk) in raw.chunks_exact(2).enumerate() {
        let gpu_page = u16::from_le_bytes([chunk[0], chunk[1]]);
        if gpu_page != u16::MAX {
            resident.push(meta.num_root_pages + i as u32);
        }
    }
    resident
}

// ---------------------------------------------------------------------------
// FFixupChunk, FPageDiskHeader, FClusterDiskHeader, FPackedCluster, BitReader
// ---------------------------------------------------------------------------
