//! Opt-in D3D12 resource, descriptor, sampler, root-binding, IA vertex/index buffer tracking,
//! and `ASA_CAPTURE_PASS_FILTER` pass-matching logic (pure, offline-testable).

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Hard safety cap on tracked process-lifetime resources to keep memory bounded.
pub const MAX_TRACKED_RESOURCES: usize = 65_536;
/// Hard safety cap on tracked samplers.
pub const MAX_TRACKED_SAMPLERS: usize = 4_096;
/// Hard safety cap on recorded root bindings per pass in `manifest.json`.
pub const MAX_PASS_ROOT_BINDINGS: usize = 128;
/// `D3D12_HEAP_FLAG_SHARED` (`0x1`) bit required for zero-copy `ID3D12Device::CreateSharedHandle`.
pub const D3D12_HEAP_FLAG_SHARED_BIT: u32 = 0x1;
/// `D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER` (`0x2`): incompatible with plain shared export.
pub const D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT: u32 = 0x2;
/// `D3D12_HEAP_FLAG_DENY_BUFFERS` (`0x4`).
pub const D3D12_HEAP_FLAG_DENY_BUFFERS_BIT: u32 = 0x4;
/// `D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS` (`0x8`).
pub const D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS_BIT: u32 = 0x8;
/// `D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES` (`0x20`).
pub const D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES_BIT: u32 = 0x20;
/// `D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES` (`0x40`).
pub const D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES_BIT: u32 = 0x40;
/// `D3D12_HEAP_TYPE_DEFAULT` (`1`): the only heap type eligible for shared promotion.
pub const D3D12_HEAP_TYPE_DEFAULT: u32 = 1;
/// `D3D12_HEAP_TYPE_UPLOAD` (`2`): CPU-visible upload heaps are never promoted.
pub const D3D12_HEAP_TYPE_UPLOAD: u32 = 2;
/// `D3D12_HEAP_TYPE_READBACK` (`3`): CPU-visible readback heaps are never promoted.
pub const D3D12_HEAP_TYPE_READBACK: u32 = 3;
/// `D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET` (`0x1`).
pub const D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT: u32 = 0x1;
/// `D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL` (`0x2`).
pub const D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL_BIT: u32 = 0x2;

/// Pure eligibility predicate for opt-in `D3D12_HEAP_FLAG_SHARED` promotion.
///
/// Eligible only for `DEFAULT`-heap, non-MSAA (`sample_count` 0 or 1) `BUFFER` /
/// `TEXTURE2D` resources that are not already shared and whose existing heap flags do
/// not conflict with the resource kind (cross-adapter sharing, or `DENY_*` /
/// `ALLOW_ONLY_BUFFERS` restrictions that the promoted allocation would violate).
pub fn should_promote_shared_heap(
    heap_type: Option<u32>,
    heap_flags: u32,
    dimension: ResourceDimension,
    sample_count: u32,
    resource_flags: u32,
) -> bool {
    if heap_type != Some(D3D12_HEAP_TYPE_DEFAULT) {
        return false;
    }
    if (heap_flags & D3D12_HEAP_FLAG_SHARED_BIT) != 0 {
        return false; // already shared; nothing to promote
    }
    if (heap_flags & D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT) != 0 {
        return false;
    }
    if sample_count > 1 {
        return false; // MSAA resources are never promoted (HW interop rejects them)
    }
    match dimension {
        ResourceDimension::Buffer => (heap_flags & D3D12_HEAP_FLAG_DENY_BUFFERS_BIT) == 0,
        ResourceDimension::Texture2D => {
            if (heap_flags & D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS_BIT) != 0 {
                return false;
            }
            let is_rt_ds = (resource_flags
                & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL_BIT))
                != 0;
            if is_rt_ds {
                (heap_flags & D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES_BIT) == 0
            } else {
                (heap_flags & D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES_BIT) == 0
            }
        }
        _ => false,
    }
}

/// Returns `Some(heap_flags | SHARED)` when promotion is eligible, else `None`.
#[inline]
pub fn promoted_shared_heap_flags(
    heap_type: Option<u32>,
    heap_flags: u32,
    dimension: ResourceDimension,
    sample_count: u32,
    resource_flags: u32,
) -> Option<u32> {
    if should_promote_shared_heap(heap_type, heap_flags, dimension, sample_count, resource_flags) {
        Some(heap_flags | D3D12_HEAP_FLAG_SHARED_BIT)
    } else {
        None
    }
}

/// Heap-level eligibility for `ID3D12Device::CreateHeap` promotion: a `DEFAULT` heap
/// whose flags do not already request cross-adapter sharing. Per-resource promotion
/// inside such a heap is already covered by the heap flag, so placed resources
/// inherit `D3D12_HEAP_FLAG_SHARED` through `query_heap_flags`.
#[inline]
pub const fn should_promote_shared_heap_desc(heap_type: u32, heap_flags: u32) -> bool {
    heap_type == D3D12_HEAP_TYPE_DEFAULT
        && (heap_flags & (D3D12_HEAP_FLAG_SHARED_BIT | D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT)) == 0
}

/// Fail-safe two-attempt allocation helper: run `promoted` first; on error immediately
/// run `fallback` (the unmodified-flags attempt) so an allocation can never fail
/// solely because promotion was requested. Returns `(result, used_fallback)`.
pub fn try_promoted_then_fallback<T, E>(
    promoted: impl FnOnce() -> Result<T, E>,
    fallback: impl FnOnce() -> Result<T, E>,
) -> (Result<T, E>, bool) {
    match promoted() {
        Ok(v) => (Ok(v), false),
        Err(_) => (fallback(), true),
    }
}

// =============================================================================
// 1. Pass Filter (`ASA_CAPTURE_PASS_FILTER`)
// =============================================================================

/// Optional case-insensitive substring filter for targeted RDG pass capture & RT readback.
///
/// Supports single substring (e.g. `"BasePass"`) or comma-separated list (e.g. `"BasePass,Tonemap"`).
/// When unset/empty, `matches()` returns `true` for every pass (while RT readback still enforces
/// its own bounded per-frame cap).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PassFilter {
    raw: Option<String>,
    patterns_lower: Vec<String>,
}

impl PassFilter {
    pub fn new(raw: Option<String>) -> Self {
        let cleaned = raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let patterns_lower = cleaned
            .as_deref()
            .map(|s| {
                s.split(',')
                    .map(|tok| tok.trim().to_ascii_lowercase())
                    .filter(|tok| !tok.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if patterns_lower.is_empty() {
            Self {
                raw: None,
                patterns_lower: Vec::new(),
            }
        } else {
            Self {
                raw: cleaned,
                patterns_lower,
            }
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.raw.as_deref()
    }

    pub fn is_filtered(&self) -> bool {
        !self.patterns_lower.is_empty()
    }

    /// Returns `true` if `pass_name` or `pass_path` matches the configured substring filter
    /// (or always `true` when no filter is configured).
    pub fn matches(&self, pass_name: &str, pass_path: &str) -> bool {
        if self.patterns_lower.is_empty() {
            return true;
        }
        let name_l = pass_name.to_ascii_lowercase();
        let path_l = pass_path.to_ascii_lowercase();
        self.patterns_lower
            .iter()
            .any(|p| name_l.contains(p.as_str()) || path_l.contains(p.as_str()))
    }
}

// =============================================================================
// 2. Resource, Sampler & Descriptor View Records
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceDimension {
    Unknown,
    Buffer,
    Texture1D,
    Texture2D,
    Texture3D,
}

impl ResourceDimension {
    pub const fn from_d3d12(raw: i32) -> Self {
        match raw {
            1 => Self::Buffer,
            2 => Self::Texture1D,
            3 => Self::Texture2D,
            4 => Self::Texture3D,
            _ => Self::Unknown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Buffer => "buffer",
            Self::Texture1D => "texture1d",
            Self::Texture2D => "texture2d",
            Self::Texture3D => "texture3d",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceOrigin {
    Committed,
    Placed,
    ObservedView,
}

impl ResourceOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Placed => "placed",
            Self::ObservedView => "observed_view",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceDescRecord {
    pub resource_id: u64,
    pub ptr: usize,
    pub origin: ResourceOrigin,
    pub dimension: ResourceDimension,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub dxgi_format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub flags: u32,
    pub heap_type: Option<u32>,
    /// Raw `D3D12_HEAP_FLAGS` captured at creation or via `ID3D12Resource::GetHeapProperties`.
    pub heap_flags: u32,
    pub gpu_va_start: Option<u64>,
    pub gpu_va_size: Option<u64>,
}

impl ResourceDescRecord {
    /// Returns `true` when the resource was allocated with `D3D12_HEAP_FLAG_SHARED` and is
    /// eligible for zero-copy Win32 NT handle export via `ID3D12Device::CreateSharedHandle`.
    #[inline]
    pub const fn is_shared(&self) -> bool {
        (self.heap_flags & D3D12_HEAP_FLAG_SHARED_BIT) != 0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerDescRecord {
    pub sampler_id: u64,
    pub cpu_handle: usize,
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: [f32; 4],
    pub min_lod: f32,
    pub max_lod: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorViewKind {
    Rtv,
    Dsv,
    Srv,
    Uav,
    Cbv,
}

impl DescriptorViewKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rtv => "rtv",
            Self::Dsv => "dsv",
            Self::Srv => "srv",
            Self::Uav => "uav",
            Self::Cbv => "cbv",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorViewRecord {
    pub kind: DescriptorViewKind,
    pub cpu_handle: usize,
    pub resource_ptr: usize,
    /// Lifetime generation stamped at view registration (0 = unstamped/untracked);
    /// stale `(resource_ptr, resource_gen)` pairs fail closed after destruction or ABA reuse.
    pub resource_gen: u64,
    pub resource_id: Option<u64>,
    pub dxgi_format: u32,
    pub view_dimension: u32,
    pub mip_slice: u32,
    pub first_array_slice: u32,
    pub buffer_gpu_va: Option<u64>,
    pub buffer_size: Option<u32>,
}

// =============================================================================
// 3. Command-List Root & Input-Assembler Binding State
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RootBindKind {
    GraphicsCbv,
    GraphicsSrv,
    GraphicsUav,
    GraphicsDescriptorTable,
    Graphics32BitConstants,
    ComputeCbv,
    ComputeSrv,
    ComputeUav,
    ComputeDescriptorTable,
    Compute32BitConstants,
}

impl RootBindKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GraphicsCbv => "gfx_cbv",
            Self::GraphicsSrv => "gfx_srv",
            Self::GraphicsUav => "gfx_uav",
            Self::GraphicsDescriptorTable => "gfx_table",
            Self::Graphics32BitConstants => "gfx_32bit_consts",
            Self::ComputeCbv => "comp_cbv",
            Self::ComputeSrv => "comp_srv",
            Self::ComputeUav => "comp_uav",
            Self::ComputeDescriptorTable => "comp_table",
            Self::Compute32BitConstants => "comp_32bit_consts",
        }
    }

    pub const fn is_compute(self) -> bool {
        matches!(
            self,
            Self::ComputeCbv
                | Self::ComputeSrv
                | Self::ComputeUav
                | Self::ComputeDescriptorTable
                | Self::Compute32BitConstants
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootBindingRecord {
    pub kind: RootBindKind,
    pub root_param_index: u32,
    pub gpu_va_or_handle: u64,
    pub resource_id: Option<u64>,
    pub resource_offset: Option<u64>,
    pub const_count: u32,
    pub const_offset: u32,
    pub const_preview: [u32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexBufferBinding {
    pub slot: u32,
    pub gpu_va: u64,
    pub size_in_bytes: u32,
    pub stride_in_bytes: u32,
    pub resource_id: Option<u64>,
    pub resource_offset: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexBufferBinding {
    pub gpu_va: u64,
    pub size_in_bytes: u32,
    pub dxgi_format: u32,
    pub resource_id: Option<u64>,
    pub resource_offset: Option<u64>,
}

/// Active per-command-list resource/descriptor bindings tracked during the captured frame.
#[derive(Debug, Clone, Default)]
pub struct CmdListBindings {
    pub gfx_root_bindings: BTreeMap<u32, RootBindingRecord>,
    pub comp_root_bindings: BTreeMap<u32, RootBindingRecord>,
    pub vertex_buffers: BTreeMap<u32, VertexBufferBinding>,
    pub index_buffer: Option<IndexBufferBinding>,
}

impl CmdListBindings {
    pub fn clear(&mut self) {
        self.gfx_root_bindings.clear();
        self.comp_root_bindings.clear();
        self.vertex_buffers.clear();
        self.index_buffer = None;
    }

    pub fn set_root_va(&mut self, registry: &ResourceRegistry, kind: RootBindKind, root_param_index: u32, gpu_va: u64) {
        let (resource_id, resource_offset) = registry
            .lookup_by_gpu_va(gpu_va)
            .map(|(r, off)| (Some(r.resource_id), Some(off)))
            .unwrap_or((None, None));
        let rec = RootBindingRecord {
            kind,
            root_param_index,
            gpu_va_or_handle: gpu_va,
            resource_id,
            resource_offset,
            const_count: 0,
            const_offset: 0,
            const_preview: [0; 4],
        };
        if kind.is_compute() {
            self.comp_root_bindings.insert(root_param_index, rec);
        } else {
            self.gfx_root_bindings.insert(root_param_index, rec);
        }
    }

    pub fn set_root_descriptor_table(&mut self, kind: RootBindKind, root_param_index: u32, gpu_handle: u64) {
        let rec = RootBindingRecord {
            kind,
            root_param_index,
            gpu_va_or_handle: gpu_handle,
            resource_id: None,
            resource_offset: None,
            const_count: 0,
            const_offset: 0,
            const_preview: [0; 4],
        };
        if kind.is_compute() {
            self.comp_root_bindings.insert(root_param_index, rec);
        } else {
            self.gfx_root_bindings.insert(root_param_index, rec);
        }
    }

    pub fn set_root_32bit_constants(
        &mut self,
        kind: RootBindKind,
        root_param_index: u32,
        dest_offset_in_32bit_values: u32,
        values: &[u32],
    ) {
        let mut preview = [0u32; 4];
        for (dst, &src) in preview.iter_mut().zip(values.iter()) {
            *dst = src;
        }
        let rec = RootBindingRecord {
            kind,
            root_param_index,
            gpu_va_or_handle: 0,
            resource_id: None,
            resource_offset: None,
            const_count: values.len() as u32,
            const_offset: dest_offset_in_32bit_values,
            const_preview: preview,
        };
        if kind.is_compute() {
            self.comp_root_bindings.insert(root_param_index, rec);
        } else {
            self.gfx_root_bindings.insert(root_param_index, rec);
        }
    }

    pub fn set_vertex_buffers(&mut self, registry: &ResourceRegistry, start_slot: u32, views: &[(u64, u32, u32)]) {
        for (i, &(gpu_va, size_in_bytes, stride_in_bytes)) in views.iter().enumerate() {
            let slot = start_slot.saturating_add(i as u32);
            if gpu_va == 0 && size_in_bytes == 0 {
                self.vertex_buffers.remove(&slot);
                continue;
            }
            let (resource_id, resource_offset) = registry
                .lookup_by_gpu_va(gpu_va)
                .map(|(r, off)| (Some(r.resource_id), Some(off)))
                .unwrap_or((None, None));
            self.vertex_buffers.insert(
                slot,
                VertexBufferBinding {
                    slot,
                    gpu_va,
                    size_in_bytes,
                    stride_in_bytes,
                    resource_id,
                    resource_offset,
                },
            );
        }
    }

    pub fn set_index_buffer(&mut self, registry: &ResourceRegistry, view: Option<(u64, u32, u32)>) {
        self.index_buffer = view.and_then(|(gpu_va, size_in_bytes, dxgi_format)| {
            if gpu_va == 0 && size_in_bytes == 0 {
                return None;
            }
            let (resource_id, resource_offset) = registry
                .lookup_by_gpu_va(gpu_va)
                .map(|(r, off)| (Some(r.resource_id), Some(off)))
                .unwrap_or((None, None));
            Some(IndexBufferBinding {
                gpu_va,
                size_in_bytes,
                dxgi_format,
                resource_id,
                resource_offset,
            })
        });
    }
}

/// Aggregated per-pass resource & descriptor binding summary written to `manifest.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassBindingSummary {
    pub bound_resource_ids: BTreeSet<u64>,
    pub root_bindings: Vec<RootBindingRecord>,
    pub vertex_buffers: Vec<VertexBufferBinding>,
    pub index_buffer: Option<IndexBufferBinding>,
    pub bindings_truncated: bool,
}

impl PassBindingSummary {
    /// Absorbs the command list's currently active bindings at a draw or dispatch boundary.
    pub fn record_snapshot(
        &mut self,
        bindings: &CmdListBindings,
        is_compute: bool,
        rtv_resource_ids: &[u64],
        dsv_resource_id: Option<u64>,
    ) {
        for &rid in rtv_resource_ids {
            self.bound_resource_ids.insert(rid);
        }
        if let Some(did) = dsv_resource_id {
            self.bound_resource_ids.insert(did);
        }

        let active_roots = if is_compute {
            &bindings.comp_root_bindings
        } else {
            &bindings.gfx_root_bindings
        };
        for rec in active_roots.values() {
            if let Some(rid) = rec.resource_id {
                self.bound_resource_ids.insert(rid);
            }
            if !self.root_bindings.iter().any(|existing| {
                existing.kind == rec.kind
                    && existing.root_param_index == rec.root_param_index
                    && existing.gpu_va_or_handle == rec.gpu_va_or_handle
                    && existing.const_count == rec.const_count
                    && existing.const_offset == rec.const_offset
            }) {
                if self.root_bindings.len() < MAX_PASS_ROOT_BINDINGS {
                    self.root_bindings.push(rec.clone());
                } else {
                    self.bindings_truncated = true;
                }
            }
        }

        if !is_compute {
            for vb in bindings.vertex_buffers.values() {
                if let Some(rid) = vb.resource_id {
                    self.bound_resource_ids.insert(rid);
                }
                if !self.vertex_buffers.contains(vb) && self.vertex_buffers.len() < 32 {
                    self.vertex_buffers.push(*vb);
                }
            }
            if let Some(ib) = bindings.index_buffer {
                if let Some(rid) = ib.resource_id {
                    self.bound_resource_ids.insert(rid);
                }
                if self.index_buffer.is_none() {
                    self.index_buffer = Some(ib);
                }
            }
        }
    }
}

// =============================================================================
// 4. Process-Lifetime Resource & Descriptor Registry
// =============================================================================

/// Tracked descriptor heap start handles (GPU -> CPU descriptor resolution for root tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorHeapRecord {
    pub cpu_start: usize,
    pub gpu_start: u64,
    pub increment: u32,
    pub num_descriptors: u32,
    pub is_sampler: bool,
}

#[derive(Debug, Default)]
pub struct ResourceRegistry {
    next_resource_id: u64,
    next_sampler_id: u64,
    pub resources: BTreeMap<u64, ResourceDescRecord>,
    pub ptr_to_resource_id: HashMap<usize, u64>,
    /// Ordered `va_start -> (va_end_exclusive, resource_id)` for O(log N) buffer GPU VA resolution.
    gpu_va_map: BTreeMap<u64, (u64, u64)>,
    pub samplers: BTreeMap<u64, SamplerDescRecord>,
    pub sampler_handle_to_id: HashMap<usize, u64>,
    pub rtv_views: HashMap<usize, DescriptorViewRecord>,
    pub dsv_views: HashMap<usize, DescriptorViewRecord>,
    pub cbv_srv_uav_views: HashMap<usize, DescriptorViewRecord>,
    pub descriptor_heaps: Vec<DescriptorHeapRecord>,
    pub resource_cap_dropped: u64,
}

impl ResourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_resource(&mut self, mut rec: ResourceDescRecord) -> Option<u64> {
        if rec.ptr != 0 {
            if let Some(&existing_id) = self.ptr_to_resource_id.get(&rec.ptr) {
                // Update existing metadata in-place if newly observed with richer origin or GPU VA.
                if let Some(existing) = self.resources.get_mut(&existing_id) {
                    if rec.origin != ResourceOrigin::ObservedView && existing.origin == ResourceOrigin::ObservedView {
                        existing.origin = rec.origin;
                        existing.heap_type = rec.heap_type;
                    }
                    if rec.heap_flags != 0 {
                        existing.heap_flags |= rec.heap_flags;
                    }
                    if existing.gpu_va_start.is_none() && rec.gpu_va_start.is_some() {
                        existing.gpu_va_start = rec.gpu_va_start;
                        existing.gpu_va_size = rec.gpu_va_size;
                        if let (Some(va), Some(sz)) = (rec.gpu_va_start, rec.gpu_va_size) {
                            if va != 0 && sz > 0 {
                                self.gpu_va_map.insert(va, (va.saturating_add(sz), existing_id));
                            }
                        }
                    }
                }
                return Some(existing_id);
            }
        }
        if self.resources.len() >= MAX_TRACKED_RESOURCES {
            self.resource_cap_dropped += 1;
            return None;
        }
        self.next_resource_id += 1;
        let id = self.next_resource_id;
        rec.resource_id = id;
        if rec.ptr != 0 {
            self.ptr_to_resource_id.insert(rec.ptr, id);
        }
        if let (Some(va), Some(sz)) = (rec.gpu_va_start, rec.gpu_va_size) {
            if va != 0 && sz > 0 {
                self.gpu_va_map.insert(va, (va.saturating_add(sz), id));
            }
        }
        self.resources.insert(id, rec);
        Some(id)
    }

    pub fn lookup_by_ptr(&self, ptr: usize) -> Option<&ResourceDescRecord> {
        let id = self.ptr_to_resource_id.get(&ptr)?;
        self.resources.get(id)
    }

    pub fn lookup_id_by_ptr(&self, ptr: usize) -> Option<u64> {
        self.ptr_to_resource_id.get(&ptr).copied()
    }

    /// Resolves any GPU virtual address inside a tracked buffer's `[va_start, va_end)` range,
    /// returning `(resource_record, byte_offset_within_buffer)`.
    pub fn lookup_by_gpu_va(&self, gpu_va: u64) -> Option<(&ResourceDescRecord, u64)> {
        if gpu_va == 0 {
            return None;
        }
        let (&va_start, &(va_end, id)) = self.gpu_va_map.range(..=gpu_va).next_back()?;
        if gpu_va < va_end {
            let rec = self.resources.get(&id)?;
            Some((rec, gpu_va - va_start))
        } else {
            None
        }
    }

    pub fn register_sampler(&mut self, mut rec: SamplerDescRecord) -> Option<u64> {
        if rec.cpu_handle != 0 {
            if let Some(&existing_id) = self.sampler_handle_to_id.get(&rec.cpu_handle) {
                rec.sampler_id = existing_id;
                self.samplers.insert(existing_id, rec);
                return Some(existing_id);
            }
        }
        if self.samplers.len() >= MAX_TRACKED_SAMPLERS {
            return None;
        }
        self.next_sampler_id += 1;
        let id = self.next_sampler_id;
        rec.sampler_id = id;
        if rec.cpu_handle != 0 {
            self.sampler_handle_to_id.insert(rec.cpu_handle, id);
        }
        self.samplers.insert(id, rec);
        Some(id)
    }

    pub fn register_view(&mut self, mut view: DescriptorViewRecord) {
        if view.cpu_handle == 0 {
            return;
        }
        if view.resource_ptr != 0 && view.resource_gen == 0 {
            view.resource_gen = super::lifetime::live_resource_generation(view.resource_ptr).unwrap_or(0);
        }
        if view.resource_id.is_none() && view.resource_ptr != 0 {
            view.resource_id = self.lookup_id_by_ptr(view.resource_ptr);
        }
        if view.resource_id.is_none() {
            if let Some(va) = view.buffer_gpu_va {
                view.resource_id = self.lookup_by_gpu_va(va).map(|(r, _)| r.resource_id);
            }
        }
        match view.kind {
            DescriptorViewKind::Rtv => {
                self.rtv_views.insert(view.cpu_handle, view);
            }
            DescriptorViewKind::Dsv => {
                self.dsv_views.insert(view.cpu_handle, view);
            }
            DescriptorViewKind::Srv | DescriptorViewKind::Uav | DescriptorViewKind::Cbv => {
                self.cbv_srv_uav_views.insert(view.cpu_handle, view);
            }
        }
    }

    /// Removes any view record for `cpu_handle` across all view maps (null-resource
    /// `Create*View` overwrites clear the stale mapping instead of resurrecting it).
    pub fn remove_view(&mut self, cpu_handle: usize) {
        self.rtv_views.remove(&cpu_handle);
        self.dsv_views.remove(&cpu_handle);
        self.cbv_srv_uav_views.remove(&cpu_handle);
    }

    /// Drops every view bound to `(resource_ptr, resource_gen)`; `resource_gen == 0`
    /// matches any generation for that pointer. Returns the number removed. (The dump
    /// path also fail-closed-skips stale views lazily via the generation gate.)
    pub fn invalidate_resource_views(&mut self, resource_ptr: usize, resource_gen: u64) -> usize {
        let matches = |v: &DescriptorViewRecord| {
            v.resource_ptr == resource_ptr && (resource_gen == 0 || v.resource_gen == resource_gen)
        };
        let rtv_before = self.rtv_views.len();
        self.rtv_views.retain(|_, v| !matches(v));
        let dsv_before = self.dsv_views.len();
        self.dsv_views.retain(|_, v| !matches(v));
        let cbv_before = self.cbv_srv_uav_views.len();
        self.cbv_srv_uav_views.retain(|_, v| !matches(v));
        (rtv_before - self.rtv_views.len())
            + (dsv_before - self.dsv_views.len())
            + (cbv_before - self.cbv_srv_uav_views.len())
    }

    pub fn lookup_rtv(&self, cpu_handle: usize) -> Option<&DescriptorViewRecord> {
        self.rtv_views.get(&cpu_handle)
    }

    pub fn lookup_dsv(&self, cpu_handle: usize) -> Option<&DescriptorViewRecord> {
        self.dsv_views.get(&cpu_handle)
    }

    pub fn lookup_uav(&self, cpu_handle: usize) -> Option<&DescriptorViewRecord> {
        self.cbv_srv_uav_views
            .get(&cpu_handle)
            .filter(|v| v.kind == DescriptorViewKind::Uav)
    }

    pub fn lookup_uav_by_resource_ptr(&self, resource_ptr: usize) -> Option<&DescriptorViewRecord> {
        self.cbv_srv_uav_views
            .values()
            .filter(|v| v.kind == DescriptorViewKind::Uav && v.resource_ptr == resource_ptr)
            .min_by_key(|v| v.cpu_handle)
    }

    /// Records a descriptor heap's CPU/GPU starts + per-type increment + descriptor
    /// count (deduped by CPU start). `num_descriptors` bounds GPU-handle resolution.
    pub fn register_descriptor_heap(
        &mut self,
        cpu_start: usize,
        gpu_start: u64,
        increment: u32,
        num_descriptors: u32,
        is_sampler: bool,
    ) {
        if cpu_start == 0 || increment == 0 {
            return;
        }
        if let Some(existing) = self.descriptor_heaps.iter_mut().find(|h| h.cpu_start == cpu_start) {
            existing.gpu_start = gpu_start;
            existing.increment = increment;
            existing.num_descriptors = num_descriptors;
            existing.is_sampler = is_sampler;
            return;
        }
        self.descriptor_heaps.push(DescriptorHeapRecord {
            cpu_start,
            gpu_start,
            increment,
            num_descriptors,
            is_sampler,
        });
    }

    /// Resolves a GPU descriptor handle inside a tracked heap to `(cpu_handle, increment)`.
    /// Fail-closed upper bound: `offset < num_descriptors * increment` and aligned, so a
    /// handle past one heap can never match the next heap (or fall into a stale UAV scan).
    pub fn resolve_gpu_descriptor(&self, gpu_handle: u64) -> Option<(usize, u32)> {
        for heap in &self.descriptor_heaps {
            if heap.increment == 0 || heap.num_descriptors == 0 || gpu_handle < heap.gpu_start {
                continue;
            }
            let offset = gpu_handle - heap.gpu_start;
            let inc = u64::from(heap.increment);
            let max_span = u64::from(heap.num_descriptors).saturating_mul(inc);
            if offset < max_span && offset % inc == 0 {
                return Some((heap.cpu_start.checked_add(offset as usize)?, heap.increment));
            }
        }
        None
    }

    pub fn lookup_cpu_handle(&self, gpu_handle: u64) -> Option<usize> {
        self.resolve_gpu_descriptor(gpu_handle).map(|(cpu, _)| cpu)
    }

    /// Per-descriptor increment of the tracked heap containing `cpu_handle`
    /// (aligned, strictly inside `[cpu_start, cpu_start + num*increment)`).
    pub fn descriptor_increment_for_cpu(&self, cpu_handle: usize) -> Option<u32> {
        for heap in &self.descriptor_heaps {
            if heap.increment == 0 || cpu_handle < heap.cpu_start {
                continue;
            }
            let offset = cpu_handle - heap.cpu_start;
            let span = (heap.num_descriptors as usize).saturating_mul(heap.increment as usize);
            if offset < span && offset % heap.increment as usize == 0 {
                return Some(heap.increment);
            }
        }
        None
    }

    /// Clones the view record at `src_handle` onto `dst_handle` (preserving
    /// `resource_gen`/format/resource), for `CopyDescriptors{,Simple}` mirrors:
    /// UE RDG copies RTV descriptors into a contiguous OM range, and those
    /// destination handles have no `Create*View` record of their own.
    /// Returns `false` when no source view exists (fail closed, invent nothing).
    pub fn mirror_view_at(&mut self, src_handle: usize, dst_handle: usize) -> bool {
        if src_handle == 0 || dst_handle == 0 || src_handle == dst_handle {
            return false;
        }
        let src = self
            .rtv_views
            .get(&src_handle)
            .cloned()
            .or_else(|| self.dsv_views.get(&src_handle).cloned())
            .or_else(|| self.cbv_srv_uav_views.get(&src_handle).cloned());
        let Some(mut view) = src else { return false };
        view.cpu_handle = dst_handle;
        match view.kind {
            DescriptorViewKind::Rtv => {
                self.rtv_views.insert(dst_handle, view);
            }
            DescriptorViewKind::Dsv => {
                self.dsv_views.insert(dst_handle, view);
            }
            DescriptorViewKind::Srv | DescriptorViewKind::Uav | DescriptorViewKind::Cbv => {
                self.cbv_srv_uav_views.insert(dst_handle, view);
            }
        }
        true
    }

    /// Mirrors `count` contiguous descriptors from `src_base` to `dst_base`
    /// spaced by `increment`; returns how many destinations gained a record.
    pub fn mirror_descriptor_range(
        &mut self,
        src_base: usize,
        dst_base: usize,
        count: usize,
        increment: usize,
    ) -> usize {
        if increment == 0 || count == 0 {
            return 0;
        }
        let mut mirrored = 0;
        for i in 0..count {
            if self.mirror_view_at(
                src_base.saturating_add(i * increment),
                dst_base.saturating_add(i * increment),
            ) {
                mirrored += 1;
            }
        }
        mirrored
    }
}

// =============================================================================
// 5. Win32 D3D12 Descriptor Extraction Helpers (`#[cfg(windows)]`)
// =============================================================================

#[cfg(windows)]
pub(crate) mod win_res {
    use std::ffi::c_void;

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_DSV_DIMENSION_TEXTURE2D,
        D3D12_DSV_DIMENSION_TEXTURE2DARRAY, D3D12_HEAP_FLAGS, D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RESOURCE_DESC,
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
        D3D12_SAMPLER_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_UAV_DIMENSION_TEXTURE2D,
        D3D12_UAV_DIMENSION_TEXTURE2DARRAY, D3D12_UAV_DIMENSION_TEXTURE3D, D3D12_UNORDERED_ACCESS_VIEW_DESC,
        ID3D12Heap, ID3D12Resource,
    };
    use windows_core::{IUnknown, Interface};

    use super::{
        DescriptorViewKind, DescriptorViewRecord, ResourceDescRecord, ResourceDimension, ResourceOrigin,
        ResourceRegistry, SamplerDescRecord,
    };

    pub(crate) fn resource_record_from_desc(
        ptr: usize,
        origin: ResourceOrigin,
        desc: &D3D12_RESOURCE_DESC,
        heap_type: Option<u32>,
        heap_flags: u32,
        gpu_va: Option<u64>,
    ) -> ResourceDescRecord {
        let dim = ResourceDimension::from_d3d12(desc.Dimension.0);
        let va_size = if dim == ResourceDimension::Buffer && gpu_va.is_some() {
            Some(desc.Width)
        } else {
            None
        };
        ResourceDescRecord {
            resource_id: 0,
            ptr,
            origin,
            dimension: dim,
            width: desc.Width,
            height: desc.Height,
            depth_or_array_size: desc.DepthOrArraySize,
            mip_levels: desc.MipLevels,
            dxgi_format: desc.Format.0 as u32,
            sample_count: desc.SampleDesc.Count,
            sample_quality: desc.SampleDesc.Quality,
            flags: desc.Flags.0 as u32,
            heap_type,
            heap_flags,
            gpu_va_start: gpu_va,
            gpu_va_size: va_size,
        }
    }

    /// Queries `ID3D12Heap::GetDesc().Flags` for placed resources (`0` if unavailable).
    pub(crate) unsafe fn query_heap_flags(p_heap: *mut c_void) -> u32 {
        if (p_heap as usize) < 0x1_0000 {
            return 0;
        }
        let borrowed = core::mem::ManuallyDrop::new(unsafe { IUnknown::from_raw(p_heap) });
        let Ok(heap) = borrowed.cast::<ID3D12Heap>() else {
            return 0;
        };
        unsafe { heap.GetDesc().Flags.0 as u32 }
    }

    /// Queries `GetGPUVirtualAddress()` for buffers only (D3D12 forbids calling it on textures).
    pub(crate) unsafe fn query_buffer_gpu_va(res_ptr: *mut c_void, desc: &D3D12_RESOURCE_DESC) -> Option<u64> {
        if res_ptr.is_null() || desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
            return None;
        }
        let borrowed = core::mem::ManuallyDrop::new(unsafe { IUnknown::from_raw(res_ptr) });
        let Ok(res) = borrowed.cast::<ID3D12Resource>() else {
            return None;
        };
        let va = unsafe { res.GetGPUVirtualAddress() };
        (va != 0).then_some(va)
    }

    /// Lazily registers a live `ID3D12Resource*` observed via a view creation hook if it was
    /// allocated before capture hooks attached.
    pub(crate) unsafe fn ensure_resource_tracked(registry: &mut ResourceRegistry, res_ptr: *mut c_void) -> Option<u64> {
        let ptr_addr = res_ptr as usize;
        if ptr_addr < 0x1_0000 {
            return None;
        }
        let _ = unsafe { super::super::lifetime::mark_resource_live(res_ptr) };
        if let Some(id) = registry.lookup_id_by_ptr(ptr_addr) {
            return Some(id);
        }
        let borrowed = core::mem::ManuallyDrop::new(unsafe { IUnknown::from_raw(res_ptr) });
        let Ok(res) = borrowed.cast::<ID3D12Resource>() else {
            return None;
        };
        let desc = unsafe { res.GetDesc() };
        let mut heap_flags_out = D3D12_HEAP_FLAGS(0);
        let heap_flags = if unsafe { res.GetHeapProperties(None, Some(&mut heap_flags_out)) }.is_ok() {
            heap_flags_out.0 as u32
        } else {
            0
        };
        let gpu_va = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            let va = unsafe { res.GetGPUVirtualAddress() };
            (va != 0).then_some(va)
        } else {
            None
        };
        let rec = resource_record_from_desc(ptr_addr, ResourceOrigin::ObservedView, &desc, None, heap_flags, gpu_va);
        registry.register_resource(rec)
    }

    pub(crate) fn sampler_from_win32(cpu_handle: usize, desc: &D3D12_SAMPLER_DESC) -> SamplerDescRecord {
        SamplerDescRecord {
            sampler_id: 0,
            cpu_handle,
            filter: desc.Filter.0 as u32,
            address_u: desc.AddressU.0 as u32,
            address_v: desc.AddressV.0 as u32,
            address_w: desc.AddressW.0 as u32,
            mip_lod_bias: desc.MipLODBias,
            max_anisotropy: desc.MaxAnisotropy,
            comparison_func: desc.ComparisonFunc.0 as u32,
            border_color: desc.BorderColor,
            min_lod: desc.MinLOD,
            max_lod: desc.MaxLOD,
        }
    }

    pub(crate) unsafe fn rtv_view_from_win32(
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        p_desc: *const D3D12_RENDER_TARGET_VIEW_DESC,
        fallback_format: u32,
    ) -> DescriptorViewRecord {
        let (dxgi_format, view_dimension, mip_slice, first_array_slice) = if !p_desc.is_null() {
            let d = unsafe { &*p_desc };
            let fmt = if d.Format.0 != 0 {
                d.Format.0 as u32
            } else {
                fallback_format
            };
            let (mip, slice) = if d.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2D {
                let t2d = unsafe { d.Anonymous.Texture2D };
                (t2d.MipSlice, 0)
            } else if d.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2DARRAY {
                let t2da = unsafe { d.Anonymous.Texture2DArray };
                (t2da.MipSlice, t2da.FirstArraySlice)
            } else {
                (0, 0)
            };
            (fmt, d.ViewDimension.0 as u32, mip, slice)
        } else {
            (fallback_format, 0, 0, 0)
        };
        DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle,
            resource_ptr,
            resource_gen: 0,
            resource_id,
            dxgi_format,
            view_dimension,
            mip_slice,
            first_array_slice,
            buffer_gpu_va: None,
            buffer_size: None,
        }
    }

    pub(crate) unsafe fn dsv_view_from_win32(
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        p_desc: *const D3D12_DEPTH_STENCIL_VIEW_DESC,
        fallback_format: u32,
    ) -> DescriptorViewRecord {
        let (dxgi_format, view_dimension, mip_slice, first_array_slice) = if !p_desc.is_null() {
            let d = unsafe { &*p_desc };
            let fmt = if d.Format.0 != 0 {
                d.Format.0 as u32
            } else {
                fallback_format
            };
            let (mip, slice) = if d.ViewDimension == D3D12_DSV_DIMENSION_TEXTURE2D {
                (unsafe { d.Anonymous.Texture2D.MipSlice }, 0)
            } else if d.ViewDimension == D3D12_DSV_DIMENSION_TEXTURE2DARRAY {
                let a = unsafe { d.Anonymous.Texture2DArray };
                (a.MipSlice, a.FirstArraySlice)
            } else {
                (0, 0)
            };
            (fmt, d.ViewDimension.0 as u32, mip, slice)
        } else {
            (fallback_format, 0, 0, 0)
        };
        DescriptorViewRecord {
            kind: DescriptorViewKind::Dsv,
            cpu_handle,
            resource_ptr,
            resource_gen: 0,
            resource_id,
            dxgi_format,
            view_dimension,
            mip_slice,
            first_array_slice,
            buffer_gpu_va: None,
            buffer_size: None,
        }
    }

    pub(crate) unsafe fn srv_view_from_win32(
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        p_desc: *const D3D12_SHADER_RESOURCE_VIEW_DESC,
    ) -> DescriptorViewRecord {
        let (dxgi_format, view_dimension) = if !p_desc.is_null() {
            let d = unsafe { &*p_desc };
            (d.Format.0 as u32, d.ViewDimension.0 as u32)
        } else {
            (0, 0)
        };
        DescriptorViewRecord {
            kind: DescriptorViewKind::Srv,
            cpu_handle,
            resource_ptr,
            resource_gen: 0,
            resource_id,
            dxgi_format,
            view_dimension,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        }
    }

    pub(crate) unsafe fn uav_view_from_win32(
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        p_desc: *const D3D12_UNORDERED_ACCESS_VIEW_DESC,
    ) -> DescriptorViewRecord {
        let (dxgi_format, view_dimension, mip_slice, first_array_slice) = if !p_desc.is_null() {
            let d = unsafe { &*p_desc };
            let (mip, slice) = if d.ViewDimension == D3D12_UAV_DIMENSION_TEXTURE2D
                || d.ViewDimension == D3D12_UAV_DIMENSION_TEXTURE3D
            {
                // Texture2D/Texture3D UAV unions share the leading MipSlice field.
                (unsafe { d.Anonymous.Texture2D.MipSlice }, 0)
            } else if d.ViewDimension == D3D12_UAV_DIMENSION_TEXTURE2DARRAY {
                let a = unsafe { d.Anonymous.Texture2DArray };
                (a.MipSlice, a.FirstArraySlice)
            } else {
                (0, 0)
            };
            (d.Format.0 as u32, d.ViewDimension.0 as u32, mip, slice)
        } else {
            (0, 0, 0, 0)
        };
        DescriptorViewRecord {
            kind: DescriptorViewKind::Uav,
            cpu_handle,
            resource_ptr,
            resource_gen: 0,
            resource_id,
            dxgi_format,
            view_dimension,
            mip_slice,
            first_array_slice,
            buffer_gpu_va: None,
            buffer_size: None,
        }
    }

    pub(crate) fn cbv_view_from_win32(
        cpu_handle: usize,
        desc: &D3D12_CONSTANT_BUFFER_VIEW_DESC,
    ) -> DescriptorViewRecord {
        DescriptorViewRecord {
            kind: DescriptorViewKind::Cbv,
            cpu_handle,
            resource_ptr: 0,
            resource_gen: 0,
            resource_id: None,
            dxgi_format: 0,
            view_dimension: 1,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: (desc.BufferLocation != 0).then_some(desc.BufferLocation),
            buffer_size: Some(desc.SizeInBytes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_filter_handles_empty_single_case_insensitive_and_comma_list() {
        let all = PassFilter::new(None);
        assert!(!all.is_filtered());
        assert!(all.matches("BasePass", "Scene/BasePass"));
        assert!(all.matches("LumenGI", "Scene/LumenGI"));

        let blank = PassFilter::new(Some("   ,  ".into()));
        assert!(!blank.is_filtered());
        assert!(blank.matches("Anything", "Anything"));

        let single = PassFilter::new(Some("basepass".into()));
        assert!(single.is_filtered());
        assert_eq!(single.as_str(), Some("basepass"));
        assert!(single.matches("BasePass", "Scene/BasePass"));
        assert!(single.matches("Opaque", "Scene/BasePass/Opaque"));
        assert!(!single.matches("LumenGI", "Scene/LumenGI"));

        let multi = PassFilter::new(Some("Tonemap, ShadowDepths".into()));
        assert!(multi.matches("Tonemap", "PostProcessing/Tonemap"));
        assert!(multi.matches("ShadowDepths", "Scene/ShadowDepths"));
        assert!(!multi.matches("BasePass", "Scene/BasePass"));
    }

    #[test]
    fn resource_registry_tracks_committed_placed_gpu_va_samplers_and_views() {
        let mut reg = ResourceRegistry::new();

        // 1. Committed 2D color RT texture
        let rt_id = reg
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0x1000_0000,
                origin: ResourceOrigin::Committed,
                dimension: ResourceDimension::Texture2D,
                width: 1920,
                height: 1080,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 10, // R16G16B16A16_FLOAT
                sample_count: 1,
                sample_quality: 0,
                flags: 1, // ALLOW_RENDER_TARGET
                heap_type: Some(1),
                heap_flags: 0,
                gpu_va_start: None,
                gpu_va_size: None,
            })
            .expect("rt registered");

        // 2. Placed constant/vertex buffer with GPU VA range [0x8000_0000, 0x8001_0000)
        let buf_id = reg
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0x2000_0000,
                origin: ResourceOrigin::Placed,
                dimension: ResourceDimension::Buffer,
                width: 65_536,
                height: 1,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 0,
                sample_count: 1,
                sample_quality: 0,
                flags: 0,
                heap_type: None,
                heap_flags: 0,
                gpu_va_start: Some(0x8000_0000),
                gpu_va_size: Some(65_536),
            })
            .expect("buf registered");

        assert_eq!(reg.lookup_by_ptr(0x1000_0000).unwrap().width, 1920);
        assert_eq!(reg.lookup_by_ptr(0x1000_0000).unwrap().mip_levels, 1);

        // GPU VA resolution inside buffer + out-of-range miss
        let (hit, off) = reg.lookup_by_gpu_va(0x8000_0400).expect("va inside buffer");
        assert_eq!(hit.resource_id, buf_id);
        assert_eq!(off, 0x400);
        assert!(reg.lookup_by_gpu_va(0x8001_0000).is_none());
        assert!(reg.lookup_by_gpu_va(0x7FFF_FFFF).is_none());

        // Sampler registration
        let samp_id = reg
            .register_sampler(SamplerDescRecord {
                sampler_id: 0,
                cpu_handle: 0x3000_0010,
                filter: 0x15, // MIN_MAG_MIP_LINEAR
                address_u: 1,
                address_v: 1,
                address_w: 1,
                mip_lod_bias: 0.0,
                max_anisotropy: 16,
                comparison_func: 1,
                border_color: [0.0; 4],
                min_lod: 0.0,
                max_lod: 16.0,
            })
            .expect("sampler");
        assert_eq!(reg.samplers.get(&samp_id).unwrap().max_anisotropy, 16);

        // RTV view links CPU descriptor handle -> rt_id
        reg.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0x4000_0100,
            resource_ptr: 0x1000_0000,
            resource_gen: 0,
            resource_id: None,
            dxgi_format: 10,
            view_dimension: 4,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        let rtv = reg.lookup_rtv(0x4000_0100).expect("rtv view");
        assert_eq!(rtv.resource_id, Some(rt_id));
        assert_eq!(rtv.dxgi_format, 10);

        // CBV view resolves resource_id via GPU VA automatically
        reg.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Cbv,
            cpu_handle: 0x5000_0200,
            resource_ptr: 0,
            resource_gen: 0,
            resource_id: None,
            dxgi_format: 0,
            view_dimension: 1,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: Some(0x8000_0100),
            buffer_size: Some(256),
        });
        assert_eq!(
            reg.cbv_srv_uav_views.get(&0x5000_0200).unwrap().resource_id,
            Some(buf_id)
        );
    }

    #[test]
    fn command_list_root_and_ia_bindings_snapshot_into_pass_summary() {
        let mut reg = ResourceRegistry::new();
        let cb_id = reg
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0x1010,
                origin: ResourceOrigin::Committed,
                dimension: ResourceDimension::Buffer,
                width: 4096,
                height: 1,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 0,
                sample_count: 1,
                sample_quality: 0,
                flags: 0,
                heap_type: Some(2),
                heap_flags: 0,
                gpu_va_start: Some(0x9000_0000),
                gpu_va_size: Some(4096),
            })
            .unwrap();
        let vb_id = reg
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0x1020,
                origin: ResourceOrigin::Placed,
                dimension: ResourceDimension::Buffer,
                width: 8192,
                height: 1,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 0,
                sample_count: 1,
                sample_quality: 0,
                flags: 0,
                heap_type: None,
                heap_flags: 0,
                gpu_va_start: Some(0xA000_0000),
                gpu_va_size: Some(8192),
            })
            .unwrap();

        let mut cl = CmdListBindings::default();
        cl.set_root_va(&reg, RootBindKind::GraphicsCbv, 0, 0x9000_0200);
        cl.set_root_descriptor_table(RootBindKind::GraphicsDescriptorTable, 1, 0x7777_0000);
        cl.set_root_32bit_constants(RootBindKind::Graphics32BitConstants, 2, 0, &[11, 22, 33]);
        cl.set_vertex_buffers(&reg, 0, &[(0xA000_0100, 1024, 32)]);
        cl.set_index_buffer(&reg, Some((0xA000_1000, 512, 42))); // R32_UINT

        let mut pass_summary = PassBindingSummary::default();
        pass_summary.record_snapshot(&cl, false, &[99], Some(100));

        assert!(pass_summary.bound_resource_ids.contains(&cb_id));
        assert!(pass_summary.bound_resource_ids.contains(&vb_id));
        assert!(pass_summary.bound_resource_ids.contains(&99));
        assert!(pass_summary.bound_resource_ids.contains(&100));
        assert_eq!(pass_summary.root_bindings.len(), 3);
        assert_eq!(pass_summary.root_bindings[0].resource_offset, Some(0x200));
        assert_eq!(pass_summary.root_bindings[2].const_count, 3);
        assert_eq!(pass_summary.root_bindings[2].const_preview, [11, 22, 33, 0]);
        assert_eq!(pass_summary.vertex_buffers.len(), 1);
        assert_eq!(pass_summary.vertex_buffers[0].resource_id, Some(vb_id));
        assert_eq!(pass_summary.vertex_buffers[0].stride_in_bytes, 32);
        let ib = pass_summary.index_buffer.expect("index buffer");
        assert_eq!(ib.resource_id, Some(vb_id));
        assert_eq!(ib.resource_offset, Some(0x1000));
        assert_eq!(ib.dxgi_format, 42);

        // Compute bindings stay isolated from graphics bindings
        cl.set_root_va(&reg, RootBindKind::ComputeSrv, 0, 0x9000_0000);
        let mut comp_summary = PassBindingSummary::default();
        comp_summary.record_snapshot(&cl, true, &[], None);
        assert_eq!(comp_summary.root_bindings.len(), 1);
        assert_eq!(comp_summary.root_bindings[0].kind, RootBindKind::ComputeSrv);
        assert!(comp_summary.vertex_buffers.is_empty());
        assert!(comp_summary.index_buffer.is_none());
    }

    #[test]
    fn should_promote_shared_heap_accepts_default_buffers_and_2d_rts_only() {
        // Buffers and non-MSAA 2D textures (RT/DSV or plain sampled) on DEFAULT heaps.
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Buffer,
            1,
            0
        ));
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Buffer,
            0,
            0
        ));
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture2D,
            1,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT,
        ));
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture2D,
            1,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL_BIT,
        ));
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture2D,
            1,
            0
        ));
        // DENY_NON_RT_DS_TEXTURES does not block an RT texture; ALLOW_ONLY_BUFFERS blocks buffers' textures only when set.
        assert!(should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES_BIT,
            ResourceDimension::Texture2D,
            1,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT,
        ));
        assert_eq!(
            promoted_shared_heap_flags(Some(D3D12_HEAP_TYPE_DEFAULT), 0x10, ResourceDimension::Buffer, 1, 0),
            Some(0x10 | D3D12_HEAP_FLAG_SHARED_BIT),
        );
    }

    #[test]
    fn should_promote_shared_heap_rejects_msaa_upload_readback_and_conflicts() {
        // MSAA rejection.
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture2D,
            4,
            1
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Buffer,
            2,
            0
        ));
        // Upload / Readback / Custom / unknown heap rejection.
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_UPLOAD),
            0,
            ResourceDimension::Buffer,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_READBACK),
            0,
            ResourceDimension::Texture2D,
            1,
            1
        ));
        assert!(!should_promote_shared_heap(Some(4), 0, ResourceDimension::Buffer, 1, 0));
        assert!(!should_promote_shared_heap(None, 0, ResourceDimension::Buffer, 1, 0));
        // Already shared / cross-adapter rejection (no double-promotion).
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_SHARED_BIT,
            ResourceDimension::Buffer,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT,
            ResourceDimension::Texture2D,
            1,
            1,
        ));
        // DENY_* / ALLOW_ONLY_BUFFERS conflicts.
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_DENY_BUFFERS_BIT,
            ResourceDimension::Buffer,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS_BIT,
            ResourceDimension::Texture2D,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES_BIT,
            ResourceDimension::Texture2D,
            1,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET_BIT,
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES_BIT,
            ResourceDimension::Texture2D,
            1,
            0,
        ));
        // Non-buffer/non-2D dimensions.
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture1D,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Texture3D,
            1,
            0
        ));
        assert!(!should_promote_shared_heap(
            Some(D3D12_HEAP_TYPE_DEFAULT),
            0,
            ResourceDimension::Unknown,
            1,
            0
        ));
        assert_eq!(
            promoted_shared_heap_flags(Some(D3D12_HEAP_TYPE_UPLOAD), 0, ResourceDimension::Buffer, 1, 0),
            None
        );
        // Heap-desc predicate mirrors the same DEFAULT-only rule.
        assert!(should_promote_shared_heap_desc(D3D12_HEAP_TYPE_DEFAULT, 0));
        assert!(!should_promote_shared_heap_desc(D3D12_HEAP_TYPE_UPLOAD, 0));
        assert!(!should_promote_shared_heap_desc(
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_HEAP_FLAG_SHARED_BIT
        ));
        assert!(!should_promote_shared_heap_desc(
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER_BIT
        ));
    }

    #[test]
    fn promoted_then_fallback_retries_with_original_on_error() {
        // Promoted attempt succeeds: fallback never runs.
        let (res, used_fb) = try_promoted_then_fallback(|| Ok::<u32, i32>(7), || panic!("fallback must not run"));
        assert_eq!(res, Ok(7));
        assert!(!used_fb);
        // Promoted attempt fails: fallback runs exactly once with the original flags.
        let mut calls = 0u32;
        let (res, used_fb) = try_promoted_then_fallback(
            || Err::<u32, i32>(-1),
            || {
                calls += 1;
                Ok(9)
            },
        );
        assert_eq!(res, Ok(9));
        assert!(used_fb);
        assert_eq!(calls, 1);
        // Both fail: error propagates (caller sees the fallback/original error, never a promotion-only failure).
        let (res, used_fb) = try_promoted_then_fallback(|| Err::<u32, i32>(-1), || Err(-2));
        assert_eq!(res, Err(-2));
        assert!(used_fb);
    }

    #[test]
    fn resolve_gpu_descriptor_enforces_heap_upper_bound() {
        let mut reg = ResourceRegistry::new();
        reg.register_descriptor_heap(0x1000, 0x1_0000, 32, 4, false);
        assert_eq!(reg.resolve_gpu_descriptor(0x1_0000), Some((0x1000, 32)));
        assert_eq!(reg.resolve_gpu_descriptor(0x1_0060), Some((0x1060, 32)));
        // First handle past the heap must not match this (or any adjacent) heap.
        assert_eq!(reg.resolve_gpu_descriptor(0x1_0080), None);
        assert_eq!(reg.resolve_gpu_descriptor(0x1_0008), None, "unaligned offset rejected");
        assert_eq!(reg.resolve_gpu_descriptor(0xFFFF), None);
    }

    #[test]
    fn null_resource_overwrite_and_invalidation_remove_stale_views() {
        let mut reg = ResourceRegistry::new();
        reg.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0x4000,
            resource_ptr: 0x1000_0000,
            resource_gen: 7,
            resource_id: None,
            dxgi_format: 87,
            view_dimension: 0,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        assert!(reg.lookup_rtv(0x4000).is_some());
        // Null-resource Create*View path (hooks): remove_view clears the stale entry.
        reg.remove_view(0x4000);
        assert!(reg.lookup_rtv(0x4000).is_none());
        // Generation-scoped invalidation drops only matching views.
        reg.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0x4000,
            resource_ptr: 0x1000_0000,
            resource_gen: 7,
            resource_id: None,
            dxgi_format: 87,
            view_dimension: 0,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        assert_eq!(reg.invalidate_resource_views(0x1000_0000, 8), 0);
        assert!(reg.lookup_rtv(0x4000).is_some());
        assert_eq!(reg.invalidate_resource_views(0x1000_0000, 7), 1);
        assert!(reg.lookup_rtv(0x4000).is_none());
    }
}
