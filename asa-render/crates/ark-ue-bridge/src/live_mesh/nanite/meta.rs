//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::f16_to_f32;
use super::{format::*, streaming::*};
use crate::extract::{is_valid_user_range, MemoryReader};

/// `FBoxSphereBounds3f` (`28` bytes at `Nanite::FResources + 0xB8`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NaniteBounds {
    pub origin: [f32; 3],
    pub box_extent: [f32; 3],
    pub sphere_radius: f32,
}

/// Safe, probe-guarded snapshot of UE 5.8.3 `Nanite::FResources` header metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NaniteResourcesMeta {
    pub render_data_ptr: u64,
    pub resources_ptr: u64,
    pub root_data_ptr: u64,
    pub root_data_len: u32,
    pub streamable_pages_ptr: u64,
    pub streamable_pages_data_ptr: u64,
    pub streamable_pages_size: u64,
    pub streamable_pages_flags: u32,
    pub hierarchy_nodes_ptr: u64,
    pub hierarchy_nodes_num: u32,
    pub hierarchy_root_offsets_ptr: u64,
    pub hierarchy_root_offsets_num: u32,
    pub page_streaming_states_ptr: u64,
    pub page_streaming_states_num: u32,
    pub page_dependencies_ptr: u64,
    pub page_dependencies_num: u32,
    pub page_range_lookup_ptr: u64,
    pub page_range_lookup_num: u32,
    pub mesh_bounds: NaniteBounds,
    pub num_root_pages: u32,
    pub position_precision: i32,
    pub normal_precision: i32,
    pub tangent_precision: i32,
    pub num_input_triangles: u32,
    pub num_clusters: u32,
    pub num_input_vertices: u32,
    pub num_input_meshes: u16,
    pub num_input_texcoords: u16,
    pub resource_flags: u32,
    pub voxel_materials_mask: u64,
    pub runtime_resource_id: u32,
    pub hierarchy_offset: i32,
    pub root_page_index: i32,
    pub num_resident_clusters: u32,
    pub persistent_hash: u32,
}

impl NaniteResourcesMeta {
    /// Mirrors UE 5.8.3 `Nanite::FResources::HasValidData()` (verified @ `0x03648A77..0x03648A7F`
    /// & `0x034876B6`): non-empty `PageStreamingStates`, `NumRootPages > 0`, and either CPU-resident
    /// `RootData` or registered/streamable Nanite pages (UE5 frees `RootData` after GPU upload unless retained).
    #[inline]
    pub const fn has_nanite_data(&self) -> bool {
        self.resources_ptr != 0
            && self.page_streaming_states_num > 0
            && self.num_root_pages > 0
            && (self.root_data_len > 0
                || self.streamable_pages_size > 0
                || self.num_resident_clusters > 0
                || self.runtime_resource_id != u32::MAX)
    }

    /// True if CPU-resident `RootData` bytes can be read directly from `root_data_ptr`.
    #[inline]
    pub fn has_resident_root_data(&self) -> bool {
        self.has_nanite_data()
            && self.root_data_len > 0
            && (self.root_data_len as usize) <= offsets::MAX_SAFE_ROOT_DATA_BYTES
            && is_valid_user_range(self.root_data_ptr, self.root_data_len as usize)
    }

    /// True if CPU-resident `StreamablePages` (`FByteBulkData` direct or `FOwnedBulkDataPtr`)
    /// holds readable streaming pages (`page_streaming_states_num > num_root_pages`).
    #[inline]
    pub fn has_resident_streamable_pages(&self) -> bool {
        self.has_nanite_data()
            && self.page_streaming_states_num > self.num_root_pages
            && self.streamable_pages_data_ptr != 0
            && self.streamable_pages_size > 0
            && self.streamable_pages_size <= offsets::MAX_SAFE_STREAMABLE_BULK_BYTES
            && is_valid_user_range(
                self.streamable_pages_data_ptr,
                (self.streamable_pages_size as usize).min(offsets::MAX_SAFE_PAGE_BYTES),
            )
    }

    /// True if `NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC` (bit 0) is set.
    #[inline]
    pub const fn is_streaming_data_in_ddc(&self) -> bool {
        (self.resource_flags & offsets::NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC) != 0
    }

    /// True if `FStreamingManager::Add` has registered this resource (`RuntimeResourceID != 0xFFFFFFFF`).
    #[inline]
    pub const fn is_registered_in_streaming_manager(&self) -> bool {
        self.runtime_resource_id != u32::MAX && self.root_page_index >= 0
    }

    /// Exact first reason this header cannot yield CPU-resident Nanite geometry, or `None` when
    /// resident root or streamable pages exist. Pure metadata check (no memory reads): distinguishes
    /// classic/never-streamed meshes (`NoNaniteData`) from DDC/`.ucas`-only payloads whose
    /// `RootData` was released after GPU upload (`NoResidentPages`, incl. verbatim bulk flags).
    pub fn diagnose_missing_data(&self) -> Option<NaniteFallbackReason> {
        if self.resources_ptr == 0 {
            return Some(NaniteFallbackReason::NaniteResourcesPtrNull);
        }
        if !self.has_nanite_data() {
            return Some(no_nanite_data_reason(self));
        }
        if !self.has_resident_root_data() && !self.has_resident_streamable_pages() {
            return Some(no_resident_pages_reason(self));
        }
        None
    }
}

/// Binary-verified UE 5.8.3 `FPageStreamingState` (`20` bytes = `0x14`, `0x03487510`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageStreamingState {
    pub bulk_offset: u32,
    pub bulk_size: u32,
    pub page_size: u32,
    pub dependencies_start: u32,
    pub dependencies_num: u16,
    pub max_hierarchy_depth: u8,
    pub flags: u8,
}

impl PageStreamingState {
    /// Parse a single 20-byte `FPageStreamingState` from little-endian bytes.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < offsets::FPAGE_STREAMING_STATE_STRIDE {
            return None;
        }
        Some(Self {
            bulk_offset: rd_u32(raw, 0x00)?,
            bulk_size: rd_u32(raw, 0x04)?,
            page_size: rd_u32(raw, 0x08)?,
            dependencies_start: rd_u32(raw, 0x0C)?,
            dependencies_num: rd_u16(raw, 0x10)?,
            max_hierarchy_depth: raw[0x12],
            flags: raw[0x13],
        })
    }

    /// True if `NANITE_PAGE_FLAG_RELATIVE_ENCODING` is set (`0x0349FA87`).
    #[inline]
    pub const fn is_relative_encoding(&self) -> bool {
        (self.flags & offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING) != 0
    }
}

/// One of 4 child slices inside a UE 5.8.3 `FPackedHierarchyNode` (`240` bytes, `0x034871E0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HierarchyNodeSlice {
    pub lod_bounds: [f32; 4],
    pub box_bounds_center: [f32; 3],
    pub box_bounds_extent: [f32; 3],
    pub min_lod_error: f32,
    pub max_parent_lod_error: f32,
    pub child_start_reference: u32,
    pub resource_page_range_key: u32,
    pub misc2_word1: u32,
    pub misc2_word2: u32,
}

impl HierarchyNodeSlice {
    /// True if this slice points to a resident leaf cluster group rather than an internal BVH node.
    /// In UE 5.8.3 (`ApplyFixups` `0x0349C6BC..0x0349C6DA`), a leaf slice encodes
    /// `child_start_reference = (page_index << 8) | first_cluster_in_page` and has `is_leaf` bit set in `misc2`.
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.child_start_reference != u32::MAX && self.box_bounds_extent[0] >= 0.0
    }

    /// Decodes leaf `(page_index, first_cluster_in_page)` using `NANITE_MAX_CLUSTERS_PER_PAGE_BITS = 8`
    /// (verified @ `0x0349C6D7`).
    #[inline]
    pub const fn leaf_page_and_cluster(&self) -> (u32, u32) {
        let page = self.child_start_reference >> offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS;
        let cluster = self.child_start_reference & ((1 << offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS) - 1);
        (page, cluster)
    }

    /// Leaf cluster count (when bit 0 of `misc2_word1` indicates leaf group part, low bits store count).
    #[inline]
    pub const fn is_leaf(&self) -> bool {
        (self.misc2_word1 & 1) != 0
    }

    /// Number of clusters in a leaf group part (`(misc2_word1 >> 1) & 0x7F`, clamped to `>= 1`).
    #[inline]
    pub const fn leaf_cluster_count(&self) -> u32 {
        let count = (self.misc2_word1 >> 1) & 0x7F;
        if count == 0 {
            1
        } else {
            count
        }
    }
}

/// Binary-verified UE 5.8.3 `FPackedHierarchyNode` (`240` bytes = `0xF0`, 4 child slices).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedHierarchyNode {
    pub children: [HierarchyNodeSlice; offsets::FPACKED_HIERARCHY_NODE_FANOUT],
}

impl PackedHierarchyNode {
    /// Parse a 240-byte `FPackedHierarchyNode` matching `0x034871E0..0x034874F3`.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < offsets::FPACKED_HIERARCHY_NODE_STRIDE {
            return None;
        }
        let mut children = [HierarchyNodeSlice {
            lod_bounds: [0.0; 4],
            box_bounds_center: [0.0; 3],
            box_bounds_extent: [0.0; 3],
            min_lod_error: 0.0,
            max_parent_lod_error: 0.0,
            child_start_reference: u32::MAX,
            resource_page_range_key: 0,
            misc2_word1: 0,
            misc2_word2: 0,
        }; offsets::FPACKED_HIERARCHY_NODE_FANOUT];

        for (i, child) in children.iter_mut().enumerate() {
            let b0 = i * 16;
            let m0 = 0x40 + i * 16;
            let m1 = 0x80 + i * 16;
            let m2 = 0xC0 + i * 12;

            let lod_bounds = [
                rd_f32(raw, b0)?,
                rd_f32(raw, b0 + 4)?,
                rd_f32(raw, b0 + 8)?,
                rd_f32(raw, b0 + 12)?,
            ];
            let box_bounds_center = [rd_f32(raw, m0)?, rd_f32(raw, m0 + 4)?, rd_f32(raw, m0 + 8)?];
            let err_packed = rd_u32(raw, m0 + 12)?;
            let min_lod_error = f16_to_f32((err_packed & 0xFFFF) as u16);
            let max_parent_lod_error = f16_to_f32(((err_packed >> 16) & 0xFFFF) as u16);

            let box_bounds_extent = [rd_f32(raw, m1)?, rd_f32(raw, m1 + 4)?, rd_f32(raw, m1 + 8)?];
            let child_start_reference = rd_u32(raw, m1 + 12)?;

            let resource_page_range_key = rd_u32(raw, m2)?;
            let misc2_word1 = rd_u32(raw, m2 + 4)?;
            let misc2_word2 = rd_u32(raw, m2 + 8)?;

            *child = HierarchyNodeSlice {
                lod_bounds,
                box_bounds_center,
                box_bounds_extent,
                min_lod_error,
                max_parent_lod_error,
                child_start_reference,
                resource_page_range_key,
                misc2_word1,
                misc2_word2,
            };
        }

        Some(Self { children })
    }
}

/// Cluster selection target produced by traversing `FPackedHierarchyNode` for a LOD error budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HierarchyClusterRef {
    pub page_index: u32,
    pub first_cluster: u32,
    pub num_clusters: u32,
    pub min_lod_error: f32,
    pub max_parent_lod_error: f32,
}

/// Traverse `FPackedHierarchyNode` BVH starting at `root_node_index` to collect leaf cluster
/// groups satisfying `target_lod_error` without double-selecting parent & child levels.
pub fn select_hierarchy_clusters(
    nodes: &[PackedHierarchyNode],
    root_node_index: usize,
    target_lod_error: f32,
) -> Vec<HierarchyClusterRef> {
    let mut out = Vec::new();
    if root_node_index >= nodes.len() {
        return out;
    }
    let threshold = target_lod_error.max(0.0);
    let mut stack = Vec::with_capacity(64);
    stack.push(root_node_index);
    // Hard visited guard against cyclic/corrupted hierarchy indices in live memory.
    let mut visited = 0usize;
    let max_visits = nodes.len().min(65_536);

    while let Some(node_idx) = stack.pop() {
        if visited >= max_visits {
            break;
        }
        visited += 1;
        let Some(node) = nodes.get(node_idx) else {
            continue;
        };
        for child in &node.children {
            if !child.is_enabled() {
                continue;
            }
            if child.is_leaf() {
                // Accept leaf if its parent error exceeds our budget (or budget is 0 = full detail).
                let parent_too_coarse =
                    threshold <= 0.0 || child.max_parent_lod_error > threshold || child.max_parent_lod_error <= 0.0;
                if parent_too_coarse {
                    let (page_index, first_cluster) = child.leaf_page_and_cluster();
                    out.push(HierarchyClusterRef {
                        page_index,
                        first_cluster,
                        num_clusters: child.leaf_cluster_count(),
                        min_lod_error: child.min_lod_error,
                        max_parent_lod_error: child.max_parent_lod_error,
                    });
                }
            } else {
                // Descend into internal node if its finest child can still improve on `threshold`.
                let next_idx = child.child_start_reference as usize;
                if next_idx < nodes.len() && (threshold <= 0.0 || child.max_parent_lod_error > threshold) {
                    stack.push(next_idx);
                }
            }
        }
    }
    out
}

/// Safely reads UE 5.8.3 `Nanite::FResources` header metadata from a `FStaticMeshRenderData*`.
///
/// Returns `None` if `render_data_ptr` is invalid, `NaniteResourcesPtr` (`+0x40`) is null/unmapped,
/// or the `Nanite::FResources` struct cannot be safely read. For classic non-Nanite static meshes
/// whose `NaniteResourcesPtr` points to an empty `Nanite::FResources`, returns `Some(meta)` with
/// `meta.has_nanite_data() == false` so callers can distinguish classic meshes cleanly.
pub fn read_nanite_resources_header(reader: &impl MemoryReader, render_data_ptr: u64) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(render_data_ptr, 0x48) {
        return None;
    }
    let res_ptr =
        reader.read_u64(render_data_ptr.checked_add(offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR)?)?;
    if !is_valid_user_range(res_ptr, offsets::FRESOURCES_SIZEOF) {
        return None;
    }
    read_nanite_resources_at(reader, render_data_ptr, res_ptr)
}

/// Convenience wrapper reading `UStaticMesh::RenderData` (`+0xF0`) -> `NaniteResourcesPtr` (`+0x40`).
pub fn read_static_mesh_nanite_header(reader: &impl MemoryReader, static_mesh_ptr: u64) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(static_mesh_ptr, (offsets::USTATIC_MESH_RENDER_DATA + 8) as usize) {
        return None;
    }
    let render_data_ptr = reader.read_u64(static_mesh_ptr.checked_add(offsets::USTATIC_MESH_RENDER_DATA)?)?;
    read_nanite_resources_header(reader, render_data_ptr)
}

/// Stepwise diagnosis for when [`read_static_mesh_nanite_header`] returned `None`: re-walks the
/// `UStaticMesh -> RenderData (+0xF0) -> NaniteResourcesPtr (+0x40) -> FResources` chain and
/// reports the first unreadable link. If every link is readable, the failure is inside
/// [`read_nanite_resources_at`] field reads and collapses to `ResourcesHeaderUnreadable`.
pub fn diagnose_static_mesh_nanite_header(reader: &impl MemoryReader, static_mesh_ptr: u64) -> NaniteFallbackReason {
    if !is_valid_user_range(static_mesh_ptr, (offsets::USTATIC_MESH_RENDER_DATA + 8) as usize) {
        return NaniteFallbackReason::StaticMeshPtrOutOfRange { addr: static_mesh_ptr };
    }
    let Some(render_data_ptr) = static_mesh_ptr
        .checked_add(offsets::USTATIC_MESH_RENDER_DATA)
        .and_then(|a| reader.read_u64(a))
    else {
        return NaniteFallbackReason::RenderDataUnreadable { static_mesh_ptr };
    };
    if !is_valid_user_range(render_data_ptr, 0x48) {
        return NaniteFallbackReason::RenderDataPtrInvalid { render_data_ptr };
    }
    let Some(resources_ptr) = render_data_ptr
        .checked_add(offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR)
        .and_then(|a| reader.read_u64(a))
    else {
        return NaniteFallbackReason::NaniteResourcesPtrUnreadable { render_data_ptr };
    };
    if resources_ptr == 0 {
        return NaniteFallbackReason::NaniteResourcesPtrNull;
    }
    if !is_valid_user_range(resources_ptr, offsets::FRESOURCES_SIZEOF) {
        return NaniteFallbackReason::NaniteResourcesPtrInvalid { resources_ptr };
    }
    NaniteFallbackReason::ResourcesHeaderUnreadable
}

/// Pure-metadata diagnosis mirroring [`read_nanite_root_page_bytes`] guards (no memory reads).
pub(crate) fn diagnose_root_page_bytes(
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    root_page_index: u32,
) -> NaniteFallbackReason {
    let st = states.get(root_page_index as usize);
    let (bulk_offset, bulk_size) = st.map(|s| (s.bulk_offset, s.bulk_size)).unwrap_or((0, 0));
    if !meta.has_resident_root_data()
        || st.is_none()
        || bulk_size == 0
        || (bulk_size as usize) > offsets::MAX_SAFE_PAGE_BYTES
        || (bulk_offset as usize).saturating_add(bulk_size as usize) > meta.root_data_len as usize
        || meta
            .root_data_ptr
            .checked_add(u64::from(bulk_offset))
            .is_none_or(|a| !is_valid_user_range(a, bulk_size as usize))
    {
        return NaniteFallbackReason::RootPageBytesUnavailable {
            page_index: root_page_index,
            bulk_offset,
            bulk_size,
            root_data_len: meta.root_data_len,
            root_data_ptr: meta.root_data_ptr,
        };
    }
    NaniteFallbackReason::PageReadFailed {
        page_index: root_page_index,
    }
}

/// Pure-metadata diagnosis mirroring [`read_nanite_streamable_page_bytes`] guards (no memory reads);
/// preserves `StreamablePages` bulk flags verbatim for the audit trail.
pub(crate) fn diagnose_streamable_page_bytes(
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    page_index: u32,
) -> NaniteFallbackReason {
    let st = states.get(page_index as usize);
    let (bulk_offset, bulk_size) = st.map(|s| (s.bulk_offset, s.bulk_size)).unwrap_or((0, 0));
    if !meta.has_resident_streamable_pages()
        || page_index < meta.num_root_pages
        || st.is_none()
        || bulk_size == 0
        || (bulk_size as usize) > offsets::MAX_SAFE_PAGE_BYTES
        || u64::from(bulk_offset).saturating_add(u64::from(bulk_size)) > meta.streamable_pages_size
        || meta
            .streamable_pages_data_ptr
            .checked_add(u64::from(bulk_offset))
            .is_none_or(|a| !is_valid_user_range(a, bulk_size as usize))
    {
        return NaniteFallbackReason::StreamablePageBytesUnavailable {
            page_index,
            bulk_offset,
            bulk_size,
            streamable_pages_size: meta.streamable_pages_size,
            streamable_pages_data_ptr: meta.streamable_pages_data_ptr,
            streamable_pages_flags: meta.streamable_pages_flags,
        };
    }
    NaniteFallbackReason::PageReadFailed { page_index }
}

/// Reads `Nanite::FResources` directly from a verified `resources_ptr` (shared by StaticMesh and SkeletalMesh).
pub fn read_nanite_resources_at(
    reader: &impl MemoryReader,
    render_data_ptr: u64,
    res_ptr: u64,
) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(res_ptr, offsets::FRESOURCES_SIZEOF) {
        return None;
    }
    let root_data = read_byte_tarray_header(reader, res_ptr + offsets::FRESOURCES_ROOT_DATA)?;
    let (streamable_pages_ptr, streamable_pages_data_ptr, streamable_pages_size, streamable_pages_flags) =
        resolve_byte_bulk_data(reader, res_ptr + offsets::FRESOURCES_STREAMABLE_PAGES)?;
    let hierarchy_nodes = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_HIERARCHY_NODES)?;
    let hierarchy_roots = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_HIERARCHY_ROOT_OFFSETS)?;
    let page_states = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_STREAMING_STATES)?;
    let page_deps = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_DEPENDENCIES)?;
    let page_ranges = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_RANGE_LOOKUP)?;

    let bounds_base = res_ptr + offsets::FRESOURCES_MESH_BOUNDS;
    let origin = [
        reader.read_f32(bounds_base)?,
        reader.read_f32(bounds_base + 4)?,
        reader.read_f32(bounds_base + 8)?,
    ];
    let box_extent = [
        reader.read_f32(bounds_base + 12)?,
        reader.read_f32(bounds_base + 16)?,
        reader.read_f32(bounds_base + 20)?,
    ];
    let sphere_radius = reader.read_f32(bounds_base + 24)?;

    let num_root_pages = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_ROOT_PAGES)?;
    let position_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_POSITION_PRECISION)?;
    let normal_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_NORMAL_PRECISION)?;
    let tangent_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_TANGENT_PRECISION)?;
    let num_input_triangles = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TRIANGLES)?;
    let num_clusters = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_CLUSTERS)?;
    let num_input_vertices = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_VERTICES)?;
    let num_input_meshes = mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_MESHES)?;
    let num_input_texcoords = mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS)?;
    let resource_flags = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RESOURCE_FLAGS)?;
    let voxel_materials_mask = reader.read_u64(res_ptr + offsets::FRESOURCES_VOXEL_MATERIALS_MASK)?;
    let runtime_resource_id = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RUNTIME_RESOURCE_ID)?;
    let hierarchy_offset = reader.read_i32(res_ptr + offsets::FRESOURCES_HIERARCHY_OFFSET)?;
    let root_page_index = reader.read_i32(res_ptr + offsets::FRESOURCES_ROOT_PAGE_INDEX)?;
    let num_resident_clusters = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_RESIDENT_CLUSTERS)?;
    let persistent_hash = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_PERSISTENT_HASH)?;

    // Sanity-check precision ranges when Nanite data claims to be valid.
    if page_states.num > 0
        && num_root_pages > 0
        && (num_root_pages > page_states.num
            || position_precision < offsets::NANITE_MIN_POSITION_PRECISION * 2
            || position_precision > offsets::NANITE_MAX_POSITION_PRECISION * 2)
    {
        return None;
    }

    Some(NaniteResourcesMeta {
        render_data_ptr,
        resources_ptr: res_ptr,
        root_data_ptr: root_data.0,
        root_data_len: root_data.1,
        streamable_pages_ptr,
        streamable_pages_data_ptr,
        streamable_pages_size,
        streamable_pages_flags,
        hierarchy_nodes_ptr: hierarchy_nodes.data,
        hierarchy_nodes_num: hierarchy_nodes.num,
        hierarchy_root_offsets_ptr: hierarchy_roots.data,
        hierarchy_root_offsets_num: hierarchy_roots.num,
        page_streaming_states_ptr: page_states.data,
        page_streaming_states_num: page_states.num,
        page_dependencies_ptr: page_deps.data,
        page_dependencies_num: page_deps.num,
        page_range_lookup_ptr: page_ranges.data,
        page_range_lookup_num: page_ranges.num,
        mesh_bounds: NaniteBounds {
            origin,
            box_extent,
            sphere_radius,
        },
        num_root_pages,
        position_precision,
        normal_precision,
        tangent_precision,
        num_input_triangles,
        num_clusters,
        num_input_vertices,
        num_input_meshes,
        num_input_texcoords,
        resource_flags,
        voxel_materials_mask,
        runtime_resource_id,
        hierarchy_offset,
        root_page_index,
        num_resident_clusters,
        persistent_hash,
    })
}
