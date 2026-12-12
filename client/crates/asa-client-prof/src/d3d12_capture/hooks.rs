//! Windows D3D12 COM vtable hooks & `FD3D12Viewport::PresentChecked` frame driver (`#[cfg(windows)]`).
//!
//! Zero overhead when `ASA_CAPTURE_D3D12_FRAME != "1"` (installs zero detours and zero vtable patches).
//! Every patched COM vtable slot is restored atomically in reverse order during `detach()`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ark_ue_bridge::hooks::ENGINE_GET_CURRENT_PLAY_WORLD;
use ark_ue_bridge::{MemoryReader, RawProcessMemory, globals};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_VALUE, D3D12_COMMAND_LIST_FLAGS, D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CONSTANT_BUFFER_VIEW_DESC,
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_DEPTH_STENCIL_VIEW_DESC,
    D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, D3D12_FENCE_FLAG_NONE, D3D12_GPU_DESCRIPTOR_HANDLE,
    D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_READBACK, D3D12_INDEX_BUFFER_VIEW, D3D12_MEMORY_POOL_UNKNOWN, D3D12_PIPELINE_STATE_STREAM_DESC,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SAMPLER_DESC, D3D12_SHADER_BYTECODE, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_VERTEX_BUFFER_VIEW, ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12CommandQueue_Vtbl,
    ID3D12DescriptorHeap, ID3D12Device, ID3D12Device_Vtbl, ID3D12Device2, ID3D12Device2_Vtbl, ID3D12Device4,
    ID3D12Device4_Vtbl, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList_Vtbl,
    ID3D12GraphicsCommandList6, ID3D12GraphicsCommandList6_Vtbl, ID3D12Resource,
};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use super::dump::win_readback::{ReadbackQueueState, finish_rt_readbacks_with_fence, record_rt_readback};
use super::dump::{dxgi_format_bpp, unpack_rt_to_rgba8};
use super::pso_stream::win_abi::{blend_from_win32, depth_stencil_from_win32, rasterizer_from_win32};
use super::readback_aov::{
    AovBinding, AovKind, claim_lut_readback, expand_single_handle_range, is_lut_capture_transition, lut_slot_label,
    resolve_aov_bindings,
};
use super::resources::win_res::{
    cbv_view_from_win32, dsv_view_from_win32, ensure_resource_tracked, query_buffer_gpu_va, query_heap_flags,
    resource_record_from_desc, rtv_view_from_win32, sampler_from_win32, srv_view_from_win32, uav_view_from_win32,
};
use super::resources::{ResourceDimension, promoted_shared_heap_flags, should_promote_shared_heap_desc};
use super::{
    CaptureConfig, CaptureStore, CapturedFrame, ClVtableHookPlan, DrawOpKind, FrameTriggerMachine, PsoKind, PsoRecord,
    ResourceOrigin, RootBindKind, SampleDescSummary, SeenVtableSet, TriggerTransition, VtableMemoryKind,
    VtableOrigTable, classify_vtable_memory, decode_pipeline_state_stream, decode_pix_event_name, flush_capture_atomic,
    plan_cl_vtable_hook, vtable_needs_virtual_protect, vtable_should_restore_on_detach, vtable_slots_all_hooked,
};
use crate::host_abi::ClientHostApi;

macro_rules! vslot {
    ($vt:ty, $field:ident) => {
        offset_of!($vt, $field) / size_of::<usize>()
    };
}

// Verified `ArkAscended.exe` (98.15, TS 0x8B49AECB) `FD3D12Viewport::PresentChecked` & struct offsets.
const FD3D12_VIEWPORT_PRESENT_CHECKED_RVA: u32 = 0x0499_A9A0;
const FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE: &[u8] = &[
    0x40, 0x53, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x59, 0x10, 0x48, 0x8B, 0xF9,
];
const VIEWPORT_ADAPTER_OFF: u64 = 0x70;
const ADAPTER_DEVICE0_OFF: u64 = 0x7E8;
const DEVICE_DIRECT_QUEUE_OFF: u64 = 0xB50;
const PAGE_READWRITE: u32 = 0x04;
const MAX_SHADER_BLOB_BYTES: usize = 64 * 1024 * 1024;
const MAX_ROOTSIG_BLOB_BYTES: usize = 16 * 1024 * 1024;
const MAX_STREAM_BYTES: usize = 64 * 1024;
const MAX_PIX_EVENT_BYTES: usize = 4096;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(addr: *const c_void, sz: usize, new_prot: u32, old_prot: *mut u32) -> i32;
    fn VirtualQuery(addr: *const c_void, buf: *mut MemoryBasicInformation, len: usize) -> usize;
    #[link_name = "LoadLibraryW"]
    fn LoadLibraryWRaw(lp_file_name: *const u16) -> *mut c_void;
    #[link_name = "GetProcAddress"]
    fn GetProcAddressRaw(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
}

/// Win32 `MEMORY_BASIC_INFORMATION` (x64 layout, 48 bytes) for vtable memory classification.
#[repr(C)]
struct MemoryBasicInformation {
    base_address: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    partition_id: u16,
    _pad0: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    ty: u32,
    _pad1: u32,
}

/// Classifies the memory backing `vtable` via `VirtualQuery` (`Other` when the query fails).
fn vtable_memory_kind(vtable: *mut usize) -> VtableMemoryKind {
    if vtable.is_null() {
        return VtableMemoryKind::Other;
    }
    let mut mbi: MemoryBasicInformation = unsafe { std::mem::zeroed() };
    let queried = unsafe { VirtualQuery(vtable.cast(), &mut mbi, size_of::<MemoryBasicInformation>()) };
    if queried == 0 {
        return VtableMemoryKind::Other;
    }
    classify_vtable_memory(mbi.protect, mbi.ty, mbi.state)
}

type PresentCheckedFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type GetWorldFn = unsafe extern "system" fn(u64) -> u64;
type CreateRootSigFn =
    unsafe extern "system" fn(*mut c_void, u32, *const c_void, usize, *const GUID, *mut *mut c_void) -> i32;
type CreateGraphicsPsoFn = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type CreateComputePsoFn = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type CreatePipelineStateFn = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_PIPELINE_STATE_STREAM_DESC,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type CreateRtvFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const D3D12_RENDER_TARGET_VIEW_DESC,
    D3D12_CPU_DESCRIPTOR_HANDLE,
);
type CreateDsvFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const D3D12_DEPTH_STENCIL_VIEW_DESC,
    D3D12_CPU_DESCRIPTOR_HANDLE,
);
type CreateCbvFn =
    unsafe extern "system" fn(*mut c_void, *const D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE);
type CreateSrvFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_CPU_DESCRIPTOR_HANDLE,
);
type CreateUavFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_CPU_DESCRIPTOR_HANDLE,
);
type CreateSamplerFn = unsafe extern "system" fn(*mut c_void, *const D3D12_SAMPLER_DESC, D3D12_CPU_DESCRIPTOR_HANDLE);
type CreateCommittedResFn = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_FLAGS,
    *const D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_STATES,
    *const D3D12_CLEAR_VALUE,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type CreateHeapFn =
    unsafe extern "system" fn(*mut c_void, *const D3D12_HEAP_DESC, *const GUID, *mut *mut c_void) -> HRESULT;
type CreateDeviceFn = unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT;
type CreatePlacedResFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_STATES,
    *const D3D12_CLEAR_VALUE,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type CreateCommandListFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    *mut c_void,
    *mut c_void,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type CreateCommandList1Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    D3D12_COMMAND_LIST_FLAGS,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type CreateDescriptorHeapFn =
    unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const GUID, *mut *mut c_void) -> HRESULT;
type QueueExecuteCommandListsFn = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);
type CopyDescriptorsFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
    *const u32,
    u32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
    *const u32,
    windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
);
type CopyDescriptorsSimpleFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_CPU_DESCRIPTOR_HANDLE,
    windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
);

type ClCloseFn = unsafe extern "system" fn(*mut c_void) -> i32;
type ClResetFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;
type ClDrawInstancedFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32);
type ClDrawIndexedFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32);
type ClDispatchFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32);
type ClSetPtrFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type ClSetRootVaFn = unsafe extern "system" fn(*mut c_void, u32, u64);
type ClSetRootTableFn = unsafe extern "system" fn(*mut c_void, u32, D3D12_GPU_DESCRIPTOR_HANDLE);
type ClSetRootConstFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32);
type ClSetRootConstsFn = unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void, u32);
type ClIaSetIbFn = unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW);
type ClIaSetVbFn = unsafe extern "system" fn(*mut c_void, u32, u32, *const D3D12_VERTEX_BUFFER_VIEW);
type ClOmSetRtsFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
    i32,
    *const D3D12_CPU_DESCRIPTOR_HANDLE,
);
type ClExecuteIndirectFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64);
type ClBeginEventFn = unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32);
type ClEndEventFn = unsafe extern "system" fn(*mut c_void);
type ClResourceBarrierFn = unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER);

thread_local! {
    static IN_CAPTURE_HOOK: Cell<u32> = const { Cell::new(0) };
}

struct ReentrancyGuard;
impl ReentrancyGuard {
    #[inline]
    fn try_enter() -> Option<Self> {
        IN_CAPTURE_HOOK.with(|c| {
            if c.get() > 0 {
                None
            } else {
                c.set(1);
                Some(Self)
            }
        })
    }
}
impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        IN_CAPTURE_HOOK.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

macro_rules! decl_orig_statics {
    (
        singles: [$($single:ident),* $(,)?],
        tables: [$($table:ident),* $(,)?] $(,)?
    ) => {
        $(static $single: AtomicUsize = AtomicUsize::new(0);)*
        $(static $table: VtableOrigTable = VtableOrigTable::new();)*
        fn reset_all_orig_statics() {
            $($single.store(0, Ordering::Release);)*
            $($table.reset();)*
        }
    };
}

static ATTACHED: AtomicBool = AtomicBool::new(false);
static CAPTURING_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRESENT_CHECKED: AtomicUsize = AtomicUsize::new(0);

decl_orig_statics!(
    singles: [
        ORIG_CREATE_ROOT_SIG, ORIG_CREATE_GRAPHICS_PSO, ORIG_CREATE_COMPUTE_PSO, ORIG_CREATE_PIPELINE_STATE,
        ORIG_CREATE_RTV, ORIG_CREATE_DSV, ORIG_CREATE_CBV, ORIG_CREATE_SRV, ORIG_CREATE_UAV,
        ORIG_CREATE_SAMPLER, ORIG_CREATE_COMMITTED_RES, ORIG_CREATE_PLACED_RES, ORIG_CREATE_HEAP,
        ORIG_CREATE_DESCRIPTOR_HEAP, ORIG_CREATE_DEVICE, ORIG_COPY_DESCRIPTORS, ORIG_COPY_DESCRIPTORS_SIMPLE,
        ORIG_CREATE_COMMAND_LIST, ORIG_CREATE_COMMAND_LIST1,
    ],
    tables: [
        ORIG_QUEUE_EXECUTE_CMD_LISTS,
        ORIG_CL_CLOSE, ORIG_CL_RESET, ORIG_CL_DRAW_INSTANCED, ORIG_CL_DRAW_INDEXED, ORIG_CL_DISPATCH, ORIG_CL_DISPATCH_MESH,
        ORIG_CL_SET_PSO, ORIG_CL_SET_COMP_RS, ORIG_CL_SET_GFX_RS, ORIG_CL_SET_COMP_TABLE, ORIG_CL_SET_GFX_TABLE,
        ORIG_CL_SET_COMP_CONST, ORIG_CL_SET_GFX_CONST, ORIG_CL_SET_COMP_CONSTS, ORIG_CL_SET_GFX_CONSTS,
        ORIG_CL_SET_COMP_CBV, ORIG_CL_SET_GFX_CBV, ORIG_CL_SET_COMP_SRV, ORIG_CL_SET_GFX_SRV,
        ORIG_CL_SET_COMP_UAV, ORIG_CL_SET_GFX_UAV, ORIG_CL_IA_SET_IB, ORIG_CL_IA_SET_VB,
        ORIG_CL_OM_SET_RTS, ORIG_CL_EXECUTE_INDIRECT, ORIG_CL_BEGIN_EVENT, ORIG_CL_END_EVENT, ORIG_CL_RESOURCE_BARRIER,
    ],
);

/// Vtables already fully hooked (template + per-instance heap copies whose `Reset` was copied
/// pre-hooked from the patched template). Fast gate for `ensure_cl_vtable_hooked_raw`; always
/// paired with a live-slot check so freed-address reuse re-hooks instead of skipping.
static SEEN_CL_VTABLES: SeenVtableSet = SeenVtableSet::new();

/// Device vtable hooks installed (either early via `D3D12CreateDevice` or at first present).
static DEVICE_VTABLES_HOOKED: AtomicBool = AtomicBool::new(false);
/// `on_d3d12_device_ready` (exporter binding) already notified for the live device.
static DEVICE_READY_NOTIFIED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct PatchedSlot {
    vtable: usize,
    slot: usize,
    orig_fn: usize,
    /// Memory backing the vtable at patch time; only `ImageBacked` slots are restored on detach.
    kind: VtableMemoryKind,
}

struct CaptureRuntime {
    config: CaptureConfig,
    trigger: FrameTriggerMachine,
    store: CaptureStore,
    frame: CapturedFrame,
    patched_slots: Vec<PatchedSlot>,
    device: Option<ID3D12Device>,
    direct_queue: Option<ID3D12CommandQueue>,
    readback_queue: ReadbackQueueState,
    present_counter: u64,
}

// D3D12 device/queue/resource COM interfaces are free-threaded.
unsafe impl Send for CaptureRuntime {}

static CAPTURE_STATE: Mutex<Option<CaptureRuntime>> = Mutex::new(None);

#[inline]
fn with_rt_lock<F: FnOnce(&mut CaptureRuntime)>(f: F) {
    if let Ok(mut guard) = CAPTURE_STATE.lock() {
        if let Some(rt) = guard.as_mut() {
            f(rt);
        }
    }
}

#[inline]
fn with_rt_trylock<F: FnOnce(&mut CaptureRuntime)>(f: F) {
    if let Ok(mut guard) = CAPTURE_STATE.try_lock() {
        if let Some(rt) = guard.as_mut() {
            f(rt);
        }
    }
}

#[inline]
unsafe fn read_com_vtable(obj: *mut c_void) -> usize {
    if obj.is_null() {
        0
    } else {
        unsafe { *(obj as *const usize) }
    }
}

unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, new_fn: usize, kind: VtableMemoryKind) -> Option<usize> {
    if vtable.is_null() || new_fn == 0 {
        return None;
    }
    let entry = unsafe { vtable.add(slot) };
    if !vtable_needs_virtual_protect(kind) {
        // Writable heap vtable: direct atomic write only. `VirtualProtect` here flips page
        // protection on live heap pages and forces TLB shootdowns on every core — the churn
        // that, repeated per `Reset`, stalled map load (see `SeenVtableSet` fast gate).
        let prev = unsafe { &*(entry as *const AtomicUsize) }.swap(new_fn, Ordering::AcqRel);
        return Some(prev);
    }
    let mut old_prot = 0u32;
    if unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old_prot) } == 0 {
        return None;
    }
    let prev = unsafe { &*(entry as *const AtomicUsize) }.swap(new_fn, Ordering::AcqRel);
    let mut ignored = 0u32;
    unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), old_prot, &mut ignored) };
    Some(prev)
}

fn install_slot_once(
    patched: &mut Vec<PatchedSlot>,
    vtable: *mut usize,
    slot: usize,
    detour: usize,
    orig_atomic: &AtomicUsize,
    kind: VtableMemoryKind,
) -> bool {
    if vtable.is_null() {
        return false;
    }
    let current = unsafe { *vtable.add(slot) };
    if current == detour {
        return false;
    }
    // Publish original BEFORE patching so concurrent callers never observe 0.
    let _ = orig_atomic.compare_exchange(0, current, Ordering::AcqRel, Ordering::Acquire);
    if let Some(prev) = unsafe { patch_vtable_slot(vtable, slot, detour, kind) } {
        if prev != current {
            orig_atomic.store(prev, Ordering::Release);
        }
        patched.push(PatchedSlot {
            vtable: vtable as usize,
            slot,
            orig_fn: prev,
            kind,
        });
        true
    } else {
        false
    }
}

fn install_vtable_slot_once(
    patched: &mut Vec<PatchedSlot>,
    vtable: *mut usize,
    slot: usize,
    detour: usize,
    orig_table: &VtableOrigTable,
    kind: VtableMemoryKind,
) -> bool {
    if vtable.is_null() {
        return false;
    }
    let current = unsafe { *vtable.add(slot) };
    if current == detour {
        // Per-instance heap copies inherit detours from the patched template. Record this
        // vtable under the shared original (uniform tables only — never guess on mixed
        // tables) so `lookup_exact` hits and the vtable is recorded exactly once instead of
        // re-entering the slow path on every call.
        if orig_table.is_uniform() {
            let known = orig_table.lookup(vtable as usize);
            let _ = orig_table.record_prehooked(vtable as usize, known);
        }
        return false;
    }
    // Fail closed on invalid pointers; always register the original BEFORE patching the vtable.
    // `VtableOrigTable` is unlimited (zero saturation), so every valid COM vtable is retained.
    if !orig_table.insert(vtable as usize, current) {
        return false;
    }
    if let Some(prev) = unsafe { patch_vtable_slot(vtable, slot, detour, kind) } {
        if prev != current {
            let _ = orig_table.upsert(vtable as usize, prev);
        }
        patched.push(PatchedSlot {
            vtable: vtable as usize,
            slot,
            orig_fn: prev,
            kind,
        });
        true
    } else {
        false
    }
}

fn cl_vtable_hooks() -> [(usize, usize, &'static VtableOrigTable); 27] {
    [
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, Close),
            detour_cl_close as *const () as usize,
            &ORIG_CL_CLOSE,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, Reset),
            detour_cl_reset as *const () as usize,
            &ORIG_CL_RESET,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, DrawInstanced),
            detour_cl_draw_instanced as *const () as usize,
            &ORIG_CL_DRAW_INSTANCED,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, DrawIndexedInstanced),
            detour_cl_draw_indexed_instanced as *const () as usize,
            &ORIG_CL_DRAW_INDEXED,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, Dispatch),
            detour_cl_dispatch as *const () as usize,
            &ORIG_CL_DISPATCH,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetPipelineState),
            detour_cl_set_pipeline_state as *const () as usize,
            &ORIG_CL_SET_PSO,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootSignature),
            detour_cl_set_compute_root_signature as *const () as usize,
            &ORIG_CL_SET_COMP_RS,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootSignature),
            detour_cl_set_graphics_root_signature as *const () as usize,
            &ORIG_CL_SET_GFX_RS,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootDescriptorTable),
            detour_cl_set_comp_table as *const () as usize,
            &ORIG_CL_SET_COMP_TABLE,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootDescriptorTable),
            detour_cl_set_gfx_table as *const () as usize,
            &ORIG_CL_SET_GFX_TABLE,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRoot32BitConstant),
            detour_cl_set_comp_const as *const () as usize,
            &ORIG_CL_SET_COMP_CONST,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRoot32BitConstant),
            detour_cl_set_gfx_const as *const () as usize,
            &ORIG_CL_SET_GFX_CONST,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRoot32BitConstants),
            detour_cl_set_comp_consts as *const () as usize,
            &ORIG_CL_SET_COMP_CONSTS,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRoot32BitConstants),
            detour_cl_set_gfx_consts as *const () as usize,
            &ORIG_CL_SET_GFX_CONSTS,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootConstantBufferView),
            detour_cl_set_comp_cbv as *const () as usize,
            &ORIG_CL_SET_COMP_CBV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootConstantBufferView),
            detour_cl_set_gfx_cbv as *const () as usize,
            &ORIG_CL_SET_GFX_CBV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootShaderResourceView),
            detour_cl_set_comp_srv as *const () as usize,
            &ORIG_CL_SET_COMP_SRV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootShaderResourceView),
            detour_cl_set_gfx_srv as *const () as usize,
            &ORIG_CL_SET_GFX_SRV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootUnorderedAccessView),
            detour_cl_set_comp_uav as *const () as usize,
            &ORIG_CL_SET_COMP_UAV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootUnorderedAccessView),
            detour_cl_set_gfx_uav as *const () as usize,
            &ORIG_CL_SET_GFX_UAV,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, IASetIndexBuffer),
            detour_cl_ia_set_index_buffer as *const () as usize,
            &ORIG_CL_IA_SET_IB,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, IASetVertexBuffers),
            detour_cl_ia_set_vertex_buffers as *const () as usize,
            &ORIG_CL_IA_SET_VB,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, OMSetRenderTargets),
            detour_cl_om_set_render_targets as *const () as usize,
            &ORIG_CL_OM_SET_RTS,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, ExecuteIndirect),
            detour_cl_execute_indirect as *const () as usize,
            &ORIG_CL_EXECUTE_INDIRECT,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, BeginEvent),
            detour_cl_begin_event as *const () as usize,
            &ORIG_CL_BEGIN_EVENT,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, EndEvent),
            detour_cl_end_event as *const () as usize,
            &ORIG_CL_END_EVENT,
        ),
        (
            vslot!(ID3D12GraphicsCommandList_Vtbl, ResourceBarrier),
            detour_cl_resource_barrier as *const () as usize,
            &ORIG_CL_RESOURCE_BARRIER,
        ),
    ]
}

/// `true` when every base command-list slot of `vt` currently holds its detour. Pure reads of
/// live vtable memory (the object is alive at every call site); this is what makes a recorded
/// seen vtable safe to skip even if its heap address was freed and reused.
fn cl_vtable_fully_hooked(vt: usize) -> bool {
    if vt <= 1 {
        return false;
    }
    let mut slots = [0usize; 27];
    let mut detours = [0usize; 27];
    for (i, (slot, detour, _)) in cl_vtable_hooks().iter().enumerate() {
        slots[i] = unsafe { *(vt as *const usize).add(*slot) };
        detours[i] = *detour;
    }
    vtable_slots_all_hooked(&slots, &detours)
}

/// Hooks all command-list slots (plus `ID3D12GraphicsCommandList6::DispatchMesh`) on `cl`'s
/// current COM vtable. Returns `(cl_vt_addr, newly_patched_slots)`.
fn hook_command_list_vtable(rt: &mut CaptureRuntime, cl: &ID3D12GraphicsCommandList) -> (usize, usize) {
    let cl_vt = unsafe { *(cl.as_raw() as *const *mut usize) };
    let vt_addr = cl_vt as usize;
    let seen = SEEN_CL_VTABLES.contains(vt_addr);
    if plan_cl_vtable_hook(seen, seen && cl_vtable_fully_hooked(vt_addr)) == ClVtableHookPlan::SkipAlreadyHooked {
        return (vt_addr, 0);
    }
    let kind = vtable_memory_kind(cl_vt);
    let mut newly_patched = 0usize;
    for (slot, detour, orig_table) in cl_vtable_hooks() {
        if install_vtable_slot_once(&mut rt.patched_slots, cl_vt, slot, detour, orig_table, kind) {
            newly_patched += 1;
        }
    }
    if let Ok(cl6) = cl.cast::<ID3D12GraphicsCommandList6>() {
        let cl6_vt = unsafe { *(cl6.as_raw() as *const *mut usize) };
        let cl6_kind = vtable_memory_kind(cl6_vt);
        if install_vtable_slot_once(
            &mut rt.patched_slots,
            cl6_vt,
            vslot!(ID3D12GraphicsCommandList6_Vtbl, DispatchMesh),
            detour_cl6_dispatch_mesh as *const () as usize,
            &ORIG_CL_DISPATCH_MESH,
            cl6_kind,
        ) {
            newly_patched += 1;
        }
    }
    // Record seen ONLY once every base slot verifiably holds its detour, so a partially
    // patched (or address-reused) vtable always re-enters the slow path.
    if cl_vtable_fully_hooked(vt_addr) {
        let _ = SEEN_CL_VTABLES.insert_new(vt_addr);
    }
    (vt_addr, newly_patched)
}

/// Fast lock-free check + slow-path dynamic hook for any distinct command-list vtable discovered
/// at runtime via `CreateCommandList`, `CreateCommandList1`, `Reset`, `Close`, or `ExecuteCommandLists`.
fn ensure_cl_vtable_hooked_raw(cl_raw: *mut c_void, source: &str) {
    if cl_raw.is_null() || !HOOKS_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let vt = unsafe { read_com_vtable(cl_raw) };
    if vt <= 1 {
        return;
    }
    // Fast path: heap vtables copied from the patched template are recorded seen on first
    // hook (even though their Reset already pointed at our detour), so repeat Reset/Close/
    // ExecuteCommandLists calls skip QueryInterface, the blocking runtime lock, and any
    // VirtualProtect. The live-slot check guards against freed-address reuse.
    let seen = SEEN_CL_VTABLES.contains(vt);
    if plan_cl_vtable_hook(seen, seen && cl_vtable_fully_hooked(vt)) == ClVtableHookPlan::SkipAlreadyHooked {
        return;
    }
    if ORIG_CL_RESET.lookup_exact(vt).is_some() {
        let _ = SEEN_CL_VTABLES.insert_new(vt);
        if cl_vtable_fully_hooked(vt) {
            return;
        }
    }
    let Some(_g) = ReentrancyGuard::try_enter() else {
        return;
    };
    let borrowed = ManuallyDrop::new(unsafe { IUnknown::from_raw(cl_raw) });
    let Ok(cl) = borrowed.cast::<ID3D12GraphicsCommandList>() else {
        return;
    };
    let cl_vt = unsafe { *(cl.as_raw() as *const *mut usize) } as usize;
    if cl_vt <= 1 {
        return;
    }
    let seen = SEEN_CL_VTABLES.contains(cl_vt);
    if plan_cl_vtable_hook(seen, seen && cl_vtable_fully_hooked(cl_vt)) == ClVtableHookPlan::SkipAlreadyHooked {
        return;
    }
    with_rt_lock(|rt| {
        // Re-check under the lock: a concurrent thread may have hooked this vtable already.
        let seen = SEEN_CL_VTABLES.contains(cl_vt);
        if plan_cl_vtable_hook(seen, seen && cl_vtable_fully_hooked(cl_vt)) == ClVtableHookPlan::SkipAlreadyHooked {
            return;
        }
        let (hooked_vt, added) = hook_command_list_vtable(rt, &cl);
        if added > 0 {
            let cl_vtables = ORIG_CL_RESET.len();
            if super::should_log_dynamic_cl_vtable(cl_vtables) {
                eprintln!(
                    "asa-client-prof d3d12_capture: dynamically hooked CL vtable 0x{hooked_vt:x} via {source} (+{added} slots, cl_vtables={cl_vtables}, uniform_orig={}, total_slots={})",
                    ORIG_CL_RESET.is_uniform(),
                    rt.patched_slots.len(),
                );
            }
        }
    });
}

/// Opt-in initialization invoked from `asa_payload_attach` (zero overhead when both
/// `ASA_CAPTURE_D3D12_FRAME` and `ASA_REAL_SHADER_CUTOVER` are inactive).
pub fn attach(host: Option<&ClientHostApi>) -> bool {
    let cfg = CaptureConfig::from_env();
    let real_shader_active = crate::real_shader_cutover::is_active();
    if !cfg.enabled && !real_shader_active {
        return false;
    }
    let Some(host_api) = host else {
        eprintln!("asa-client-prof d3d12_capture: skipped (no ClientHostApi)");
        return false;
    };
    if ATTACHED.swap(true, Ordering::AcqRel) {
        return true;
    }

    let base = host_api.exe_base as u64;
    EXE_BASE.store(host_api.exe_base, Ordering::Release);

    let reader = RawProcessMemory;
    let mut buf = [0u8; 16];
    let plen = FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.len();
    if !reader.read_bytes(base + u64::from(FD3D12_VIEWPORT_PRESENT_CHECKED_RVA), &mut buf[..plen])
        || &buf[..plen] != FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE
    {
        ATTACHED.store(false, Ordering::Release);
        eprintln!("asa-client-prof d3d12_capture: PresentChecked prologue mismatch -> disabled");
        return false;
    }

    if let Ok(mut guard) = CAPTURE_STATE.lock() {
        let mut frame = CapturedFrame::new();
        frame.set_pass_filter(cfg.pass_filter.clone());
        *guard = Some(CaptureRuntime {
            trigger: FrameTriggerMachine::with_min_world_frames(cfg.trigger_frame_index, cfg.min_world_frames),
            config: cfg.clone(),
            store: CaptureStore::new(),
            frame,
            patched_slots: Vec::with_capacity(128),
            device: None,
            direct_queue: None,
            readback_queue: ReadbackQueueState::new(),
            present_counter: 0,
        });
    }

    let rc = unsafe {
        (host_api.hook_detour)(
            (base + u64::from(FD3D12_VIEWPORT_PRESENT_CHECKED_RVA)) as usize,
            FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.as_ptr(),
            plen,
            detour_present_checked as *const () as usize,
            &ORIG_PRESENT_CHECKED,
        )
    };
    if rc != 0 {
        detach();
        eprintln!("asa-client-prof d3d12_capture: hook_detour(PresentChecked) failed rc={rc}");
        return false;
    }
    // Early device hook so shared-heap promotion covers UE pools created before frame 1.
    let _ = try_install_create_device_hook(host_api);

    eprintln!(
        "asa-client-prof d3d12_capture: armed (capture={}, real_shader_cutover={}, frame_index={:?}, min_world_frames={}, out={}, pass_filter={:?}, rt_readback={})",
        cfg.enabled,
        real_shader_active,
        cfg.trigger_frame_index,
        cfg.min_world_frames,
        cfg.out_dir.display(),
        cfg.pass_filter.as_str(),
        cfg.rt_readback
    );
    true
}

/// Cleanly disarms capture, releases all D3D12 staging/COM refs, and restores COM vtables.
pub fn detach() {
    CAPTURING_ACTIVE.store(false, Ordering::Release);
    HOOKS_INSTALLED.store(false, Ordering::Release);
    DEVICE_VTABLES_HOOKED.store(false, Ordering::Release);
    DEVICE_READY_NOTIFIED.store(false, Ordering::Release);
    if !ATTACHED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut guard) = CAPTURE_STATE.lock() {
        if let Some(mut rt) = guard.take() {
            rt.readback_queue.clear();
            rt.device = None;
            rt.direct_queue = None;
            for p in rt.patched_slots.into_iter().rev() {
                // Only image-backed static vtables are restored. Heap vtables may already be
                // freed/reused by detach time and must never be written back to.
                if vtable_should_restore_on_detach(p.kind) {
                    let _ = unsafe { patch_vtable_slot(p.vtable as *mut usize, p.slot, p.orig_fn, p.kind) };
                }
            }
        }
    }
    SEEN_CL_VTABLES.reset();
    super::lifetime::clear_live_resources();
    reset_all_orig_statics();
}

fn is_world_active() -> bool {
    let base = EXE_BASE.load(Ordering::Acquire) as u64;
    if base < 0x1_0000 {
        return false;
    }
    let Some(engine) = RawProcessMemory
        .read_u64(base + u64::from(globals::GENGINE_RVA))
        .filter(|&p| p >= 0x1_0000)
    else {
        return false;
    };
    let get_world: GetWorldFn =
        unsafe { std::mem::transmute((base + u64::from(ENGINE_GET_CURRENT_PLAY_WORLD.rva)) as usize) };
    unsafe { get_world(engine) != 0 }
}

/// Installs every `ID3D12Device`(+2/+4) detour on `device`'s current vtable (idempotent:
/// `install_slot_once` skips slots already holding detours). Shared by the early
/// `D3D12CreateDevice` path (catches UE pool `CreateHeap` calls made before first present)
/// and the `PresentChecked` fallback. Returns `(dev_vt_addr, newly_installed_slots)`.
fn install_device_vtable_hooks(rt: &mut CaptureRuntime, device: &ID3D12Device) -> (usize, usize) {
    let dev_vt = unsafe { *(device.as_raw() as *const *mut usize) };
    let mut dev_slots = 0usize;
    let dev_hooks: [(usize, usize, &AtomicUsize); 16] = [
        (
            vslot!(ID3D12Device_Vtbl, CreateRootSignature),
            detour_create_root_signature as *const () as usize,
            &ORIG_CREATE_ROOT_SIG,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateGraphicsPipelineState),
            detour_create_graphics_pso as *const () as usize,
            &ORIG_CREATE_GRAPHICS_PSO,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateComputePipelineState),
            detour_create_compute_pso as *const () as usize,
            &ORIG_CREATE_COMPUTE_PSO,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateCommandList),
            detour_create_command_list as *const () as usize,
            &ORIG_CREATE_COMMAND_LIST,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateRenderTargetView),
            detour_create_rtv as *const () as usize,
            &ORIG_CREATE_RTV,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateDepthStencilView),
            detour_create_dsv as *const () as usize,
            &ORIG_CREATE_DSV,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateConstantBufferView),
            detour_create_cbv as *const () as usize,
            &ORIG_CREATE_CBV,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateShaderResourceView),
            detour_create_srv as *const () as usize,
            &ORIG_CREATE_SRV,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateUnorderedAccessView),
            detour_create_uav as *const () as usize,
            &ORIG_CREATE_UAV,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateSampler),
            detour_create_sampler as *const () as usize,
            &ORIG_CREATE_SAMPLER,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateCommittedResource),
            detour_create_committed_resource as *const () as usize,
            &ORIG_CREATE_COMMITTED_RES,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreatePlacedResource),
            detour_create_placed_resource as *const () as usize,
            &ORIG_CREATE_PLACED_RES,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateHeap),
            detour_create_heap as *const () as usize,
            &ORIG_CREATE_HEAP,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CreateDescriptorHeap),
            detour_create_descriptor_heap as *const () as usize,
            &ORIG_CREATE_DESCRIPTOR_HEAP,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CopyDescriptors),
            detour_copy_descriptors as *const () as usize,
            &ORIG_COPY_DESCRIPTORS,
        ),
        (
            vslot!(ID3D12Device_Vtbl, CopyDescriptorsSimple),
            detour_copy_descriptors_simple as *const () as usize,
            &ORIG_COPY_DESCRIPTORS_SIMPLE,
        ),
    ];
    // CopyDescriptors{,Simple} ARE hooked solely to mirror `DescriptorViewRecord`s
    // onto destination CPU handles (UE RDG builds contiguous OM RTV ranges by
    // copying scattered RTVs; those destinations never see a `Create*View` call).
    let dev_kind = vtable_memory_kind(dev_vt);
    for (slot, detour, orig) in dev_hooks {
        if install_slot_once(&mut rt.patched_slots, dev_vt, slot, detour, orig, dev_kind) {
            dev_slots += 1;
        }
    }
    if let Ok(dev2) = device.cast::<ID3D12Device2>() {
        let dev2_vt = unsafe { *(dev2.as_raw() as *const *mut usize) };
        if install_slot_once(
            &mut rt.patched_slots,
            dev2_vt,
            vslot!(ID3D12Device2_Vtbl, CreatePipelineState),
            detour_create_pipeline_state as *const () as usize,
            &ORIG_CREATE_PIPELINE_STATE,
            vtable_memory_kind(dev2_vt),
        ) {
            dev_slots += 1;
        }
    }
    if let Ok(dev4) = device.cast::<ID3D12Device4>() {
        let dev4_vt = unsafe { *(dev4.as_raw() as *const *mut usize) };
        if install_slot_once(
            &mut rt.patched_slots,
            dev4_vt,
            vslot!(ID3D12Device4_Vtbl, CreateCommandList1),
            detour_create_command_list1 as *const () as usize,
            &ORIG_CREATE_COMMAND_LIST1,
            vtable_memory_kind(dev4_vt),
        ) {
            dev_slots += 1;
        }
    }
    DEVICE_VTABLES_HOOKED.store(true, Ordering::Release);
    (dev_vt as usize, dev_slots)
}

fn try_install_d3d12_vtables(viewport_addr: u64, rt: &mut CaptureRuntime) {
    if HOOKS_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let r = RawProcessMemory;
    let Some(adapter_ptr) = r
        .read_u64(viewport_addr + VIEWPORT_ADAPTER_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };
    let Some(dev0_ptr) = r.read_u64(adapter_ptr + ADAPTER_DEVICE0_OFF).filter(|&p| p >= 0x1_0000) else {
        return;
    };
    let Some(queue_ptr) = r
        .read_u64(dev0_ptr + DEVICE_DIRECT_QUEUE_OFF)
        .filter(|&p| p >= 0x1_0000)
    else {
        return;
    };

    let queue: ID3D12CommandQueue = unsafe {
        let b = core::mem::ManuallyDrop::new(IUnknown::from_raw(queue_ptr as *mut c_void));
        let Ok(q) = b.cast::<ID3D12CommandQueue>() else { return };
        q
    };
    let mut dev_opt: Option<ID3D12Device> = None;
    if unsafe { queue.GetDevice(&mut dev_opt) }.is_err() {
        return;
    }
    let Some(device) = dev_opt else { return };

    let (dev_vt, dev_slots) = install_device_vtable_hooks(rt, &device);

    let queue_vt = unsafe { *(queue.as_raw() as *const *mut usize) };
    let queue_slots = usize::from(install_vtable_slot_once(
        &mut rt.patched_slots,
        queue_vt,
        vslot!(ID3D12CommandQueue_Vtbl, ExecuteCommandLists),
        detour_queue_execute_command_lists as *const () as usize,
        &ORIG_QUEUE_EXECUTE_CMD_LISTS,
        vtable_memory_kind(queue_vt),
    ));

    let mut cl_diag: Vec<String> = Vec::new();
    for (cl_label, cl_type) in [
        ("direct", D3D12_COMMAND_LIST_TYPE_DIRECT),
        ("compute", D3D12_COMMAND_LIST_TYPE_COMPUTE),
    ] {
        let Ok(alloc) = (unsafe { device.CreateCommandAllocator::<ID3D12CommandAllocator>(cl_type) }) else {
            continue;
        };
        let Ok(cl): Result<ID3D12GraphicsCommandList, _> =
            (unsafe { device.CreateCommandList(0, cl_type, &alloc, None) })
        else {
            continue;
        };
        // CRITICAL: Read and hook the OPEN command-list vtable BEFORE cl.Close() swaps the COM vtable!
        let (open_vt, open_slots) = hook_command_list_vtable(rt, &cl);
        cl_diag.push(format!("{cl_label}_open@0x{open_vt:x}({open_slots})"));
        let _ = unsafe { cl.Close() };
        let closed_vt = unsafe { *(cl.as_raw() as *const *mut usize) } as usize;
        if closed_vt != open_vt {
            let (_, closed_slots) = hook_command_list_vtable(rt, &cl);
            cl_diag.push(format!("{cl_label}_closed@0x{closed_vt:x}({closed_slots})"));
        }
    }

    rt.device = Some(device);
    rt.direct_queue = Some(queue);
    HOOKS_INSTALLED.store(true, Ordering::Release);
    eprintln!(
        "asa-client-prof d3d12_capture: hooked {} D3D12 COM vtable slots (dev@0x{:x}={}, queue@0x{:x}={}, distinct_cl_vtables={}, cl_vtables=[{}])",
        rt.patched_slots.len(),
        dev_vt as usize,
        dev_slots,
        queue_vt as usize,
        queue_slots,
        ORIG_CL_RESET.len(),
        cl_diag.join(", "),
    );
}

unsafe extern "system" fn detour_present_checked(viewport: *mut c_void, sync_interval: i32) -> i32 {
    if ATTACHED.load(Ordering::Acquire) && !viewport.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(_guard) = ReentrancyGuard::try_enter() else {
                return;
            };
            let world_active = is_world_active();
            let mut newly_bound_device: Option<ID3D12Device> = None;
            let mut present_frame: Option<u64> = None;
            with_rt_lock(|rt| {
                let was_installed = HOOKS_INSTALLED.load(Ordering::Acquire);
                if !was_installed {
                    try_install_d3d12_vtables(viewport as u64, rt);
                    if HOOKS_INSTALLED.load(Ordering::Acquire) {
                        newly_bound_device = rt.device.clone();
                    }
                }
                if !HOOKS_INSTALLED.load(Ordering::Acquire) {
                    return;
                }
                rt.present_counter = rt.present_counter.saturating_add(1);
                present_frame = Some(rt.present_counter);
                if rt.config.enabled {
                    match rt.trigger.on_present(world_active) {
                        TriggerTransition::Noop => {}
                        TriggerTransition::StartCapture { frame_index } => {
                            rt.frame.reset();
                            rt.readback_queue.clear();
                            CAPTURING_ACTIVE.store(true, Ordering::Release);
                            eprintln!(
                                "asa-client-prof d3d12_capture: recording frame {frame_index} (world_active={world_active})"
                            );
                        }
                        TriggerTransition::FinishAndFlush {
                            frame_index,
                            world_active: w_active,
                        } => {
                            CAPTURING_ACTIVE.store(false, Ordering::Release);
                            if let (Some(dev), Some(q)) = (rt.device.as_ref(), rt.direct_queue.as_ref()) {
                                unsafe {
                                    finish_rt_readbacks_with_fence(dev, q, &mut rt.readback_queue, &mut rt.frame)
                                };
                            } else {
                                rt.readback_queue.clear();
                            }
                            match flush_capture_atomic(&rt.config.out_dir, frame_index, w_active, &rt.store, &rt.frame)
                            {
                                Ok(rep) => eprintln!(
                                    "asa-client-prof d3d12_capture: flushed frame {frame_index} -> {} (passes={}, draws={}, dispatches={}, shaders={}w/{}r, rootsigs={}w/{}r, psos={}, rt_pngs={})",
                                    rep.manifest_path.display(),
                                    rep.pass_count,
                                    rep.total_draws,
                                    rep.total_dispatches,
                                    rep.shaders_written,
                                    rep.shaders_reused,
                                    rep.rootsigs_written,
                                    rep.rootsigs_reused,
                                    rep.pso_count,
                                    rep.rt_readbacks_written
                                ),
                                Err(err) => eprintln!("asa-client-prof d3d12_capture: atomic flush failed: {err}"),
                            }
                        }
                    }
                }
            });
            if let Some(dev) = newly_bound_device {
                crate::real_shader_cutover::on_d3d12_device_ready(&dev);
            }
            if let Some(fidx) = present_frame {
                if crate::real_shader_cutover::is_active() {
                    // Cross-API sync: prove D3D12 GPU-quiet once per Present
                    // (bounded) so next frame's shadow draws may proceed.
                    flush_d3d12_sync_at_present();
                    crate::real_shader_cutover::on_present_frame(fidx, world_active);
                }
            }
            // Finish staged native shadow readbacks (bounded fence wait).
            {
                let mut dq: Option<(ID3D12Device, ID3D12CommandQueue)> = None;
                with_rt_trylock(|rt| {
                    if let (Some(d), Some(q)) = (rt.device.as_ref(), rt.direct_queue.as_ref()) {
                        dq = Some((d.clone(), q.clone()));
                    }
                });
                if let Some((dev, queue)) = dq {
                    unsafe { finish_pending_native_readbacks(&dev, &queue) };
                }
            }
        }));
    }

    let orig_addr = ORIG_PRESENT_CHECKED.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: PresentCheckedFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(viewport, sync_interval) }
    } else {
        0
    }
}

// =============================================================================
// Device Creation & Descriptor View COM Detours
// =============================================================================

fn register_d3d_bytecode(
    store: &mut CaptureStore,
    stage: &str,
    bc: &D3D12_SHADER_BYTECODE,
    out: &mut BTreeMap<String, String>,
) {
    if bc.pShaderBytecode.is_null() || bc.BytecodeLength == 0 || bc.BytecodeLength > MAX_SHADER_BLOB_BYTES {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(bc.pShaderBytecode.cast::<u8>(), bc.BytecodeLength) };
    if let Ok(hash) = store.register_shader_blob(bytes) {
        out.insert(stage.to_owned(), hash);
    }
}

fn build_real_shader_pso_input(
    store: &CaptureStore,
    pso_ptr: usize,
    pso_hash: &str,
) -> Option<crate::real_shader_cutover::PsoRegistrationInput> {
    let rec = store.psos.get(pso_hash)?;
    let primary_stage = match rec.kind {
        PsoKind::Compute => "CS",
        PsoKind::Mesh => "MS",
        PsoKind::Graphics => "VS",
    };
    let primary_hash = rec.shaders.get(primary_stage).cloned().unwrap_or_default();
    let vs_or_cs_dxil = store
        .shaders
        .get(&primary_hash)
        .map(|s| s.bytes.clone())
        .unwrap_or_default();
    let ps_hash = rec.shaders.get("PS").cloned().unwrap_or_default();
    let ps_dxil = if ps_hash.is_empty() {
        Vec::new()
    } else {
        store.shaders.get(&ps_hash).map(|s| s.bytes.clone()).unwrap_or_default()
    };
    let shader_sha256 = if rec.kind == PsoKind::Graphics && !primary_hash.is_empty() && !ps_hash.is_empty() {
        crate::real_shader_cutover::combine_stage_hashes(&[("VS", &primary_hash), ("PS", &ps_hash)])
    } else {
        primary_hash
    };
    let root_sig_rts0 = rec
        .root_signature_sha256
        .as_ref()
        .and_then(|h| store.root_sigs.get(h))
        .map(|rs| rs.bytes.clone())
        .unwrap_or_default();
    Some(crate::real_shader_cutover::PsoRegistrationInput {
        pso_ptr,
        pso_hash: pso_hash.to_owned(),
        kind: rec.kind,
        rt_formats: rec.rt_formats.clone(),
        dsv_format: rec.dsv_format,
        sample_count: rec.sample_desc.map_or(1, |sd| sd.count.max(1)),
        shader_sha256,
        vs_or_cs_dxil,
        ps_dxil,
        root_sig_rts0,
    })
}

unsafe extern "system" fn detour_create_root_signature(
    dev: *mut c_void,
    node: u32,
    p_blob: *const c_void,
    len: usize,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    let orig: CreateRootSigFn = unsafe { std::mem::transmute(ORIG_CREATE_ROOT_SIG.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, node, p_blob, len, riid, ppv) };
    if hr >= 0
        && ATTACHED.load(Ordering::Acquire)
        && !p_blob.is_null()
        && len > 0
        && len <= MAX_ROOTSIG_BLOB_BYTES
        && !ppv.is_null()
    {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let rs_ptr = unsafe { *ppv } as usize;
            let bytes = unsafe { std::slice::from_raw_parts(p_blob.cast::<u8>(), len) };
            with_rt_lock(|rt| {
                let _ = rt.store.register_root_signature(rs_ptr, bytes);
            });
            if crate::real_shader_cutover::is_active() {
                crate::real_shader_cutover::on_track_root_signature(rs_ptr, bytes);
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_graphics_pso(
    dev: *mut c_void,
    p_desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    riid: *const GUID,
    pp_pso: *mut *mut c_void,
) -> i32 {
    let orig: CreateGraphicsPsoFn = unsafe { std::mem::transmute(ORIG_CREATE_GRAPHICS_PSO.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, p_desc, riid, pp_pso) };
    if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let (pso_ptr, desc) = (unsafe { *pp_pso } as usize, unsafe { &*p_desc });
            let mut pso_fwd = None;
            with_rt_lock(|rt| {
                let mut shaders = BTreeMap::new();
                for (st, bc) in [
                    ("VS", &desc.VS),
                    ("PS", &desc.PS),
                    ("DS", &desc.DS),
                    ("HS", &desc.HS),
                    ("GS", &desc.GS),
                ] {
                    register_d3d_bytecode(&mut rt.store, st, bc, &mut shaders);
                }
                let rs_ptr = desc.pRootSignature.as_ref().map(|rs| rs.as_raw() as usize).unwrap_or(0);
                let rs_hash = rt.store.lookup_rs_hash(rs_ptr).map(str::to_owned);
                let num_rts = (desc.NumRenderTargets as usize).min(8);
                let rt_formats = desc.RTVFormats[..num_rts].iter().map(|f| f.0 as u32).collect();
                let record = PsoRecord {
                    pso_hash: String::new(),
                    kind: PsoKind::Graphics,
                    root_signature_sha256: rs_hash,
                    shaders,
                    rt_formats,
                    dsv_format: (desc.DSVFormat.0 != 0).then_some(desc.DSVFormat.0 as u32),
                    sample_desc: Some(SampleDescSummary {
                        count: desc.SampleDesc.Count,
                        quality: desc.SampleDesc.Quality,
                    }),
                    blend: Some(blend_from_win32(&desc.BlendState)),
                    rasterizer: Some(rasterizer_from_win32(&desc.RasterizerState)),
                    depth_stencil: Some(depth_stencil_from_win32(&desc.DepthStencilState)),
                    primitive_topology_type: Some(desc.PrimitiveTopologyType.0 as u32),
                    sample_mask: Some(desc.SampleMask),
                };
                let hash = rt.store.register_pso(pso_ptr, record);
                if crate::real_shader_cutover::is_active() {
                    pso_fwd = build_real_shader_pso_input(&rt.store, pso_ptr, &hash);
                }
            });
            if let Some(input) = pso_fwd {
                crate::real_shader_cutover::on_create_pso(input);
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_compute_pso(
    dev: *mut c_void,
    p_desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    riid: *const GUID,
    pp_pso: *mut *mut c_void,
) -> i32 {
    let orig: CreateComputePsoFn = unsafe { std::mem::transmute(ORIG_CREATE_COMPUTE_PSO.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, p_desc, riid, pp_pso) };
    if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let (pso_ptr, desc) = (unsafe { *pp_pso } as usize, unsafe { &*p_desc });
            let mut pso_fwd = None;
            with_rt_lock(|rt| {
                let mut shaders = BTreeMap::new();
                register_d3d_bytecode(&mut rt.store, "CS", &desc.CS, &mut shaders);
                let rs_ptr = desc.pRootSignature.as_ref().map(|rs| rs.as_raw() as usize).unwrap_or(0);
                let record = PsoRecord {
                    pso_hash: String::new(),
                    kind: PsoKind::Compute,
                    root_signature_sha256: rt.store.lookup_rs_hash(rs_ptr).map(str::to_owned),
                    shaders,
                    rt_formats: Vec::new(),
                    dsv_format: None,
                    sample_desc: None,
                    blend: None,
                    rasterizer: None,
                    depth_stencil: None,
                    primitive_topology_type: None,
                    sample_mask: None,
                };
                let hash = rt.store.register_pso(pso_ptr, record);
                if crate::real_shader_cutover::is_active() {
                    pso_fwd = build_real_shader_pso_input(&rt.store, pso_ptr, &hash);
                }
            });
            if let Some(input) = pso_fwd {
                crate::real_shader_cutover::on_create_pso(input);
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_pipeline_state(
    dev: *mut c_void,
    p_desc: *const D3D12_PIPELINE_STATE_STREAM_DESC,
    riid: *const GUID,
    pp_pso: *mut *mut c_void,
) -> i32 {
    let orig: CreatePipelineStateFn =
        unsafe { std::mem::transmute(ORIG_CREATE_PIPELINE_STATE.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, p_desc, riid, pp_pso) };
    if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let (pso_ptr, desc) = (unsafe { *pp_pso } as usize, unsafe { &*p_desc });
            if !desc.pPipelineStateSubobjectStream.is_null()
                && desc.SizeInBytes > 0
                && desc.SizeInBytes <= MAX_STREAM_BYTES
            {
                let bytes = unsafe {
                    std::slice::from_raw_parts(desc.pPipelineStateSubobjectStream.cast::<u8>(), desc.SizeInBytes)
                };
                if let Ok(dec) = decode_pipeline_state_stream(bytes) {
                    let mut pso_fwd = None;
                    with_rt_lock(|rt| {
                        let mut shaders = BTreeMap::new();
                        for (st, opt_ref) in [
                            ("VS", dec.vs),
                            ("PS", dec.ps),
                            ("DS", dec.ds),
                            ("HS", dec.hs),
                            ("GS", dec.gs),
                            ("CS", dec.cs),
                            ("AS", dec.as_shader),
                            ("MS", dec.ms),
                        ] {
                            if let Some(sref) = opt_ref.filter(|s| s.ptr >= 0x1_0000 && s.len <= MAX_SHADER_BLOB_BYTES)
                            {
                                let b = unsafe { std::slice::from_raw_parts(sref.ptr as *const u8, sref.len) };
                                if let Ok(hash) = rt.store.register_shader_blob(b) {
                                    shaders.insert(st.to_owned(), hash);
                                }
                            }
                        }
                        let kind = if dec.cs.is_some() {
                            PsoKind::Compute
                        } else if dec.ms.is_some() || dec.as_shader.is_some() {
                            PsoKind::Mesh
                        } else {
                            PsoKind::Graphics
                        };
                        let rs_hash = dec
                            .root_signature_ptr
                            .and_then(|p| rt.store.lookup_rs_hash(p as usize))
                            .map(str::to_owned);
                        let record = PsoRecord {
                            pso_hash: String::new(),
                            kind,
                            root_signature_sha256: rs_hash,
                            shaders,
                            rt_formats: dec.rt_formats,
                            dsv_format: dec.dsv_format.filter(|&f| f != 0),
                            sample_desc: dec.sample_desc,
                            blend: dec.blend,
                            rasterizer: dec.rasterizer,
                            depth_stencil: dec.depth_stencil,
                            primitive_topology_type: dec.primitive_topology_type,
                            sample_mask: dec.sample_mask,
                        };
                        let hash = rt.store.register_pso(pso_ptr, record);
                        if crate::real_shader_cutover::is_active() {
                            pso_fwd = build_real_shader_pso_input(&rt.store, pso_ptr, &hash);
                        }
                    });
                    if let Some(input) = pso_fwd {
                        crate::real_shader_cutover::on_create_pso(input);
                    }
                }
            }
        }
    }
    hr
}

/// Early `d3d12.dll!D3D12CreateDevice` detour: installs the device vtable hooks the
/// moment UE creates its device, so RDG transient-pool `CreateHeap` /
/// `CreatePlacedResource` calls made before the first `PresentChecked` are already
/// subject to shared-heap promotion. Fail-safe: any doubt falls through to `orig`.
unsafe extern "system" fn detour_create_device(
    adapter: *mut c_void,
    feature_level: i32,
    riid: *const GUID,
    pp_device: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateDeviceFn = unsafe { std::mem::transmute(ORIG_CREATE_DEVICE.load(Ordering::Acquire)) };
    let hr = unsafe { orig(adapter, feature_level, riid, pp_device) };
    if hr.is_ok() && ATTACHED.load(Ordering::Acquire) && !pp_device.is_null() {
        let raw = unsafe { *pp_device };
        if !raw.is_null() {
            let borrowed = ManuallyDrop::new(unsafe { IUnknown::from_raw(raw) });
            if let Ok(device) = borrowed.cast::<ID3D12Device>() {
                with_rt_lock(|rt| {
                    let (dev_vt, added) = install_device_vtable_hooks(rt, &device);
                    if rt.device.is_none() {
                        rt.device = Some(device.clone());
                    }
                    if added > 0 {
                        eprintln!(
                            "asa-client-prof d3d12_capture: early-hooked ID3D12Device vtable 0x{dev_vt:x} via D3D12CreateDevice (+{added} slots)"
                        );
                    }
                });
                if !DEVICE_READY_NOTIFIED.swap(true, Ordering::AcqRel) {
                    crate::real_shader_cutover::on_d3d12_device_ready(&device);
                }
            }
        }
    }
    hr
}

/// Attempts the early `D3D12CreateDevice` detour at attach time (system `d3d12.dll` may
/// need loading first). Returns `false` (keeping the `PresentChecked` path) on any
/// mismatch: unknown prologue, unsupported prefix, or loader refusal.
fn try_install_create_device_hook(host_api: &ClientHostApi) -> bool {
    let wide: Vec<u16> = "d3d12.dll".encode_utf16().chain(std::iter::once(0)).collect();
    let module = unsafe { LoadLibraryWRaw(wide.as_ptr()) };
    if module.is_null() {
        eprintln!("asa-client-prof d3d12_capture: LoadLibraryW(d3d12.dll) failed, early device hook skipped");
        return false;
    }
    let fn_ptr = unsafe { GetProcAddressRaw(module, b"D3D12CreateDevice\0".as_ptr()) };
    if fn_ptr.is_null() {
        eprintln!("asa-client-prof d3d12_capture: D3D12CreateDevice export missing, early device hook skipped");
        return false;
    }
    let mut bytes = [0u8; 32];
    unsafe {
        std::ptr::copy_nonoverlapping(fn_ptr.cast::<u8>(), bytes.as_mut_ptr(), bytes.len());
    }
    let Some(prefix) = super::d3d12_create_device_prologue_prefix(&bytes) else {
        eprintln!("asa-client-prof d3d12_capture: D3D12CreateDevice prologue unsupported, early device hook skipped");
        return false;
    };
    let expected = &bytes[..prefix.len];
    let rc = if let (Some(disp_off), Some(insn_end)) = (prefix.rip_disp_off, prefix.rip_insn_end) {
        unsafe {
            (host_api.hook_detour_rip)(
                fn_ptr as usize,
                expected.as_ptr(),
                expected.len(),
                disp_off,
                insn_end,
                detour_create_device as *const () as usize,
                &ORIG_CREATE_DEVICE as *const AtomicUsize,
            )
        }
    } else {
        unsafe {
            (host_api.hook_detour)(
                fn_ptr as usize,
                expected.as_ptr(),
                expected.len(),
                detour_create_device as *const () as usize,
                &ORIG_CREATE_DEVICE as *const AtomicUsize,
            )
        }
    };
    if rc != 0 {
        eprintln!(
            "asa-client-prof d3d12_capture: hook_detour(D3D12CreateDevice) failed rc={rc}, PresentChecked fallback kept"
        );
        return false;
    }
    eprintln!(
        "asa-client-prof d3d12_capture: early-hooked D3D12CreateDevice@0x{:x} (prefix {} bytes)",
        fn_ptr as usize, prefix.len
    );
    true
}

/// Resolves the descriptor increment for `heap_type` at `cpu_base`: tracked-heap
/// record first, device query as fallback (0 = unknown, fail closed).
fn copy_descriptor_increment(
    dev: *mut c_void,
    heap_type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
    cpu_base: usize,
) -> usize {
    let mut increment = 0usize;
    with_rt_trylock(|rt| {
        increment = rt
            .store
            .resources
            .descriptor_increment_for_cpu(cpu_base)
            .map(|v| v as usize)
            .unwrap_or(0);
    });
    if increment == 0 && !dev.is_null() {
        let dev_iface = ManuallyDrop::new(unsafe { ID3D12Device::from_raw(dev) });
        increment = unsafe { dev_iface.GetDescriptorHandleIncrementSize(heap_type) } as usize;
    }
    increment
}

unsafe extern "system" fn detour_copy_descriptors_simple(
    dev: *mut c_void,
    num_descriptors: u32,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
    src: D3D12_CPU_DESCRIPTOR_HANDLE,
    heap_type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
) {
    let orig: CopyDescriptorsSimpleFn =
        unsafe { std::mem::transmute(ORIG_COPY_DESCRIPTORS_SIMPLE.load(Ordering::Acquire)) };
    unsafe { orig(dev, num_descriptors, dest, src, heap_type) };
    if !ATTACHED.load(Ordering::Acquire) || num_descriptors == 0 || dest.ptr == 0 || src.ptr == 0 {
        return;
    }
    let increment = copy_descriptor_increment(dev, heap_type, src.ptr);
    if increment == 0 {
        return;
    }
    if let Some(_g) = ReentrancyGuard::try_enter() {
        with_rt_trylock(|rt| {
            rt.store
                .resources
                .mirror_descriptor_range(src.ptr, dest.ptr, num_descriptors as usize, increment);
        });
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn detour_copy_descriptors(
    dev: *mut c_void,
    num_dest_ranges: u32,
    dest_starts: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    dest_sizes: *const u32,
    num_src_ranges: u32,
    src_starts: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    src_sizes: *const u32,
    heap_type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE,
) {
    let orig: CopyDescriptorsFn = unsafe { std::mem::transmute(ORIG_COPY_DESCRIPTORS.load(Ordering::Acquire)) };
    unsafe {
        orig(
            dev,
            num_dest_ranges,
            dest_starts,
            dest_sizes,
            num_src_ranges,
            src_starts,
            src_sizes,
            heap_type,
        )
    };
    if !ATTACHED.load(Ordering::Acquire)
        || dest_starts.is_null()
        || src_starts.is_null()
        || num_dest_ranges == 0
        || num_src_ranges == 0
    {
        return;
    }
    let first_src = unsafe { (*src_starts).ptr };
    let increment = copy_descriptor_increment(dev, heap_type, first_src);
    if increment == 0 {
        return;
    }
    if let Some(_g) = ReentrancyGuard::try_enter() {
        with_rt_trylock(|rt| {
            // Sequential walk: dest elements consume src elements in range order.
            let (mut src_range, mut src_off) = (0u32, 0u32);
            let src_len = |r: u32| -> usize {
                if src_sizes.is_null() {
                    // Null sizes = one contiguous src range (single-range form).
                    usize::MAX
                } else {
                    (unsafe { *src_sizes.add(r as usize) }) as usize
                }
            };
            for r in 0..num_dest_ranges {
                let dst_base = unsafe { (*dest_starts.add(r as usize)).ptr };
                let dst_count = if dest_sizes.is_null() {
                    0
                } else {
                    (unsafe { *dest_sizes.add(r as usize) }) as usize
                };
                for k in 0..dst_count {
                    while src_range < num_src_ranges && (src_off as usize) >= src_len(src_range) {
                        src_range += 1;
                        src_off = 0;
                    }
                    if src_range >= num_src_ranges {
                        return;
                    }
                    let src_base = unsafe { (*src_starts.add(src_range as usize)).ptr };
                    let s = src_base.saturating_add(src_off as usize * increment);
                    let _ = rt
                        .store
                        .resources
                        .mirror_view_at(s, dst_base.saturating_add(k * increment));
                    src_off += 1;
                }
            }
        });
    }
}

unsafe extern "system" fn detour_create_descriptor_heap(
    dev: *mut c_void,
    p_desc: *const D3D12_DESCRIPTOR_HEAP_DESC,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateDescriptorHeapFn =
        unsafe { std::mem::transmute(ORIG_CREATE_DESCRIPTOR_HEAP.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, p_desc, riid, ppv) };
    if hr.is_ok()
        && (ATTACHED.load(Ordering::Acquire) || crate::real_shader_cutover::is_active())
        && !p_desc.is_null()
        && !ppv.is_null()
    {
        let heap_ptr = unsafe { *ppv } as usize;
        if heap_ptr != 0 {
            let desc = unsafe { &*p_desc };
            let is_sampler = desc.Type == D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER;
            // Query CPU start + increment via the heap + device vtables.
            unsafe {
                let heap_iface = ManuallyDrop::new(ID3D12DescriptorHeap::from_raw(heap_ptr as *mut c_void));
                let cpu_start = heap_iface.GetCPUDescriptorHandleForHeapStart().ptr;
                let gpu_start = heap_iface.GetGPUDescriptorHandleForHeapStart().ptr as usize;
                let dev_iface = ManuallyDrop::new(ID3D12Device::from_raw(dev));
                let increment = dev_iface.GetDescriptorHandleIncrementSize(desc.Type);
                if cpu_start != 0 && increment != 0 {
                    if ATTACHED.load(Ordering::Acquire) {
                        with_rt_trylock(|rt| {
                            rt.store.resources.register_descriptor_heap(
                                cpu_start,
                                gpu_start as u64,
                                increment,
                                desc.NumDescriptors,
                                is_sampler,
                            );
                        });
                    }
                    if crate::real_shader_cutover::is_active() {
                        crate::real_shader_cutover::on_track_descriptor_heap(
                            heap_ptr, cpu_start, gpu_start, increment, is_sampler,
                        );
                    }
                }
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_heap(
    dev: *mut c_void,
    p_desc: *const D3D12_HEAP_DESC,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateHeapFn = unsafe { std::mem::transmute(ORIG_CREATE_HEAP.load(Ordering::Acquire)) };
    // Opt-in shared promotion for DEFAULT heaps (placed resources inherit its flags via
    // `query_heap_flags`). Fail-safe: any error retries with the original descriptor so
    // heap creation can never fail solely because promotion was requested.
    if crate::real_shader_cutover::is_shared_heap_promotion_active() && !p_desc.is_null() {
        let desc = unsafe { &*p_desc };
        let heap_type = desc.Properties.Type.0 as u32;
        let heap_flags = desc.Flags.0 as u32;
        if should_promote_shared_heap_desc(heap_type, heap_flags) {
            let promoted = D3D12_HEAP_DESC {
                Flags: D3D12_HEAP_FLAGS((heap_flags | 0x1) as i32),
                ..*desc
            };
            let hr = unsafe { orig(dev, &promoted, riid, ppv) };
            if hr.is_ok() {
                crate::real_shader_cutover::note_shared_heap_promotion(false);
                return hr;
            }
            crate::real_shader_cutover::note_shared_heap_promotion(true);
            return unsafe { orig(dev, p_desc, riid, ppv) };
        }
    }
    unsafe { orig(dev, p_desc, riid, ppv) }
}

unsafe extern "system" fn detour_create_committed_resource(
    dev: *mut c_void,
    p_hp: *const D3D12_HEAP_PROPERTIES,
    hf: D3D12_HEAP_FLAGS,
    p_desc: *const D3D12_RESOURCE_DESC,
    st: D3D12_RESOURCE_STATES,
    p_clr: *const D3D12_CLEAR_VALUE,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateCommittedResFn = unsafe { std::mem::transmute(ORIG_CREATE_COMMITTED_RES.load(Ordering::Acquire)) };
    // Opt-in `D3D12_HEAP_FLAG_SHARED` promotion (only while real-shader cutover is active
    // AND `ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS=1`). Fail-safe retry with the original
    // unmodified flags on any error, so 0 UE5 allocations can fail from promotion.
    let mut effective_hf = hf;
    let mut hr;
    let promoted =
        if crate::real_shader_cutover::is_shared_heap_promotion_active() && !p_hp.is_null() && !p_desc.is_null() {
            let desc = unsafe { &*p_desc };
            promoted_shared_heap_flags(
                Some(unsafe { (*p_hp).Type.0 as u32 }),
                hf.0 as u32,
                ResourceDimension::from_d3d12(desc.Dimension.0),
                desc.SampleDesc.Count,
                desc.Flags.0 as u32,
            )
        } else {
            None
        };
    if let Some(promoted_flags) = promoted {
        let promoted_hf = D3D12_HEAP_FLAGS(promoted_flags as i32);
        hr = unsafe { orig(dev, p_hp, promoted_hf, p_desc, st, p_clr, riid, ppv) };
        if hr.is_ok() {
            effective_hf = promoted_hf;
            crate::real_shader_cutover::note_shared_heap_promotion(false);
        } else {
            crate::real_shader_cutover::note_shared_heap_promotion(true);
            hr = unsafe { orig(dev, p_hp, hf, p_desc, st, p_clr, riid, ppv) };
        }
    } else {
        hr = unsafe { orig(dev, p_hp, hf, p_desc, st, p_clr, riid, ppv) };
    }
    if hr.is_ok() && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !ppv.is_null() {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let res_ptr = unsafe { *ppv };
            if !res_ptr.is_null() {
                let desc = unsafe { &*p_desc };
                let ht = (!p_hp.is_null()).then(|| unsafe { (*p_hp).Type.0 as u32 });
                let gpu_va = unsafe { query_buffer_gpu_va(res_ptr, desc) };
                let mut rec = resource_record_from_desc(
                    res_ptr as usize,
                    ResourceOrigin::Committed,
                    desc,
                    ht,
                    effective_hf.0 as u32,
                    gpu_va,
                );
                let _ = unsafe { super::lifetime::mark_resource_live(res_ptr) };
                with_rt_trylock(|rt| {
                    if let Some(id) = rt.store.resources.register_resource(rec.clone()) {
                        rec.resource_id = id;
                    }
                });
                if crate::real_shader_cutover::is_active() {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_placed_resource(
    dev: *mut c_void,
    p_heap: *mut c_void,
    off: u64,
    p_desc: *const D3D12_RESOURCE_DESC,
    st: D3D12_RESOURCE_STATES,
    p_clr: *const D3D12_CLEAR_VALUE,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreatePlacedResFn = unsafe { std::mem::transmute(ORIG_CREATE_PLACED_RES.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, p_heap, off, p_desc, st, p_clr, riid, ppv) };
    if hr.is_ok() && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !ppv.is_null() {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let res_ptr = unsafe { *ppv };
            if !res_ptr.is_null() {
                let desc = unsafe { &*p_desc };
                let heap_flags = unsafe { query_heap_flags(p_heap) };

                let gpu_va = unsafe { query_buffer_gpu_va(res_ptr, desc) };
                let mut rec =
                    resource_record_from_desc(res_ptr as usize, ResourceOrigin::Placed, desc, None, heap_flags, gpu_va);
                let _ = unsafe { super::lifetime::mark_resource_live(res_ptr) };
                with_rt_trylock(|rt| {
                    if let Some(id) = rt.store.resources.register_resource(rec.clone()) {
                        rec.resource_id = id;
                    }
                });
                if crate::real_shader_cutover::is_active() {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
            }
        }
    }
    hr
}

unsafe extern "system" fn detour_create_rtv(
    dev: *mut c_void,
    p_res: *mut c_void,
    p_desc: *const D3D12_RENDER_TARGET_VIEW_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && dest.ptr != 0 {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let mut view_res_id: Option<u64> = None;
            let mut view_fmt: u32 = 0;
            let mut res_rec_fwd = None;
            with_rt_trylock(|rt| {
                if p_res.is_null() {
                    rt.store.resources.remove_view(dest.ptr);
                    rt.store.rtv_handle_to_format.remove(&dest.ptr);
                    return;
                }
                let resource_gen = unsafe { super::lifetime::mark_resource_live(p_res) }.unwrap_or(0);
                let res_id = unsafe { ensure_resource_tracked(&mut rt.store.resources, p_res) };
                let tracked_rec = res_id.and_then(|id| rt.store.resources.resources.get(&id));
                let fb = tracked_rec.map(|r| r.dxgi_format).unwrap_or(0);
                if crate::real_shader_cutover::is_active() {
                    res_rec_fwd = tracked_rec.cloned();
                }
                let mut view = unsafe { rtv_view_from_win32(dest.ptr, p_res as usize, res_id, p_desc, fb) };
                view.resource_gen = resource_gen;
                view_res_id = res_id;
                view_fmt = view.dxgi_format;
                if view.dxgi_format != 0 {
                    rt.store.rtv_handle_to_format.insert(dest.ptr, view.dxgi_format);
                }
                rt.store.resources.register_view(view);
            });
            if crate::real_shader_cutover::is_active() {
                if let Some(rec) = res_rec_fwd {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
                if !p_res.is_null() || view_fmt != 0 {
                    crate::real_shader_cutover::on_track_view_handle_meta(
                        dest.ptr,
                        p_res as usize,
                        view_res_id,
                        view_fmt,
                        false,
                    );
                }
            }
        }
    }
    let orig: CreateRtvFn = unsafe { std::mem::transmute(ORIG_CREATE_RTV.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_res, p_desc, dest) };
}

unsafe extern "system" fn detour_create_dsv(
    dev: *mut c_void,
    p_res: *mut c_void,
    p_desc: *const D3D12_DEPTH_STENCIL_VIEW_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && dest.ptr != 0 {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let mut view_res_id: Option<u64> = None;
            let mut view_fmt: u32 = 0;
            let mut res_rec_fwd = None;
            with_rt_trylock(|rt| {
                if p_res.is_null() {
                    rt.store.resources.remove_view(dest.ptr);
                    rt.store.dsv_handle_to_format.remove(&dest.ptr);
                    return;
                }
                let resource_gen = unsafe { super::lifetime::mark_resource_live(p_res) }.unwrap_or(0);
                let res_id = unsafe { ensure_resource_tracked(&mut rt.store.resources, p_res) };
                let tracked_rec = res_id.and_then(|id| rt.store.resources.resources.get(&id));
                let fb = tracked_rec.map(|r| r.dxgi_format).unwrap_or(0);
                if crate::real_shader_cutover::is_active() {
                    res_rec_fwd = tracked_rec.cloned();
                }
                let mut view = unsafe { dsv_view_from_win32(dest.ptr, p_res as usize, res_id, p_desc, fb) };
                view.resource_gen = resource_gen;
                view_res_id = res_id;
                view_fmt = view.dxgi_format;
                if view.dxgi_format != 0 {
                    rt.store.dsv_handle_to_format.insert(dest.ptr, view.dxgi_format);
                }
                rt.store.resources.register_view(view);
            });
            if crate::real_shader_cutover::is_active() {
                if let Some(rec) = res_rec_fwd {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
                if !p_res.is_null() || view_fmt != 0 {
                    crate::real_shader_cutover::on_track_view_handle_meta(
                        dest.ptr,
                        p_res as usize,
                        view_res_id,
                        view_fmt,
                        true,
                    );
                }
            }
        }
    }
    let orig: CreateDsvFn = unsafe { std::mem::transmute(ORIG_CREATE_DSV.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_res, p_desc, dest) };
}

unsafe extern "system" fn detour_create_cbv(
    dev: *mut c_void,
    p_desc: *const D3D12_CONSTANT_BUFFER_VIEW_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && dest.ptr != 0 {
        with_rt_trylock(|rt| {
            rt.store
                .resources
                .register_view(cbv_view_from_win32(dest.ptr, unsafe { &*p_desc }))
        });
        if crate::real_shader_cutover::is_active() {
            let d = unsafe { &*p_desc };
            crate::real_shader_cutover::on_track_cbv_srv_uav_handle(
                dest.ptr,
                0,
                None,
                0,
                Some(d.BufferLocation),
                Some(d.SizeInBytes),
            );
        }
    }
    let orig: CreateCbvFn = unsafe { std::mem::transmute(ORIG_CREATE_CBV.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_desc, dest) };
}

unsafe extern "system" fn detour_create_srv(
    dev: *mut c_void,
    p_res: *mut c_void,
    p_desc: *const D3D12_SHADER_RESOURCE_VIEW_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && dest.ptr != 0 {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let mut res_id_fwd: Option<u64> = None;
            let mut res_rec_fwd = None;
            with_rt_trylock(|rt| {
                if p_res.is_null() {
                    rt.store.resources.remove_view(dest.ptr);
                    return;
                }
                let resource_gen = unsafe { super::lifetime::mark_resource_live(p_res) }.unwrap_or(0);
                let res_id = unsafe { ensure_resource_tracked(&mut rt.store.resources, p_res) };
                let mut view = unsafe { srv_view_from_win32(dest.ptr, p_res as usize, res_id, p_desc) };
                view.resource_gen = resource_gen;
                res_id_fwd = res_id;
                if crate::real_shader_cutover::is_active() {
                    res_rec_fwd = res_id.and_then(|id| rt.store.resources.resources.get(&id).cloned());
                }
                rt.store.resources.register_view(view);
            });
            if crate::real_shader_cutover::is_active() {
                if let Some(rec) = res_rec_fwd {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
                crate::real_shader_cutover::on_track_cbv_srv_uav_handle(
                    dest.ptr,
                    p_res as usize,
                    res_id_fwd,
                    0,
                    None,
                    None,
                );
            }
        }
    }
    let orig: CreateSrvFn = unsafe { std::mem::transmute(ORIG_CREATE_SRV.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_res, p_desc, dest) };
}

unsafe extern "system" fn detour_create_uav(
    dev: *mut c_void,
    p_res: *mut c_void,
    p_ctr: *mut c_void,
    p_desc: *const D3D12_UNORDERED_ACCESS_VIEW_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && dest.ptr != 0 {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            let mut res_id_fwd: Option<u64> = None;
            let mut res_rec_fwd = None;
            with_rt_trylock(|rt| {
                if p_res.is_null() {
                    rt.store.resources.remove_view(dest.ptr);
                    return;
                }
                let resource_gen = unsafe { super::lifetime::mark_resource_live(p_res) }.unwrap_or(0);
                let res_id = unsafe { ensure_resource_tracked(&mut rt.store.resources, p_res) };
                let mut view = unsafe { uav_view_from_win32(dest.ptr, p_res as usize, res_id, p_desc) };
                view.resource_gen = resource_gen;
                res_id_fwd = res_id;
                if crate::real_shader_cutover::is_active() {
                    res_rec_fwd = res_id.and_then(|id| rt.store.resources.resources.get(&id).cloned());
                }
                rt.store.resources.register_view(view);
            });
            if crate::real_shader_cutover::is_active() {
                if let Some(rec) = res_rec_fwd {
                    crate::real_shader_cutover::on_track_resource(&rec);
                }
                crate::real_shader_cutover::on_track_cbv_srv_uav_handle(
                    dest.ptr,
                    p_res as usize,
                    res_id_fwd,
                    0,
                    None,
                    None,
                );
            }
        }
    }
    let orig: CreateUavFn = unsafe { std::mem::transmute(ORIG_CREATE_UAV.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_res, p_ctr, p_desc, dest) };
}

unsafe extern "system" fn detour_create_sampler(
    dev: *mut c_void,
    p_desc: *const D3D12_SAMPLER_DESC,
    dest: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && dest.ptr != 0 {
        with_rt_trylock(|rt| {
            let _ = rt
                .store
                .resources
                .register_sampler(sampler_from_win32(dest.ptr, unsafe { &*p_desc }));
        });
    }
    let orig: CreateSamplerFn = unsafe { std::mem::transmute(ORIG_CREATE_SAMPLER.load(Ordering::Acquire)) };
    unsafe { orig(dev, p_desc, dest) };
}

unsafe extern "system" fn detour_create_command_list(
    dev: *mut c_void,
    node_mask: u32,
    cl_type: D3D12_COMMAND_LIST_TYPE,
    p_alloc: *mut c_void,
    p_init_pso: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateCommandListFn = unsafe { std::mem::transmute(ORIG_CREATE_COMMAND_LIST.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, node_mask, cl_type, p_alloc, p_init_pso, riid, ppv) };
    if hr.is_ok() && ATTACHED.load(Ordering::Acquire) && !ppv.is_null() {
        let cl_raw = unsafe { *ppv };
        ensure_cl_vtable_hooked_raw(cl_raw, "CreateCommandList");
    }
    hr
}

unsafe extern "system" fn detour_create_command_list1(
    dev: *mut c_void,
    node_mask: u32,
    cl_type: D3D12_COMMAND_LIST_TYPE,
    flags: D3D12_COMMAND_LIST_FLAGS,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: CreateCommandList1Fn = unsafe { std::mem::transmute(ORIG_CREATE_COMMAND_LIST1.load(Ordering::Acquire)) };
    let hr = unsafe { orig(dev, node_mask, cl_type, flags, riid, ppv) };
    if hr.is_ok() && ATTACHED.load(Ordering::Acquire) && !ppv.is_null() {
        let cl_raw = unsafe { *ppv };
        ensure_cl_vtable_hooked_raw(cl_raw, "CreateCommandList1");
    }
    hr
}

/// Cross-API sync registry: one fence per `ID3D12CommandQueue` seen by the
/// `ExecuteCommandLists` detour. Shadow Vulkan executes synchronously at
/// D3D12 command-list *recording* time (draw detours), while previously
/// submitted D3D12 work may still be in flight on the GPU writing the very
/// imported resources the Vulkan seed copy (`copy_image_mip0`) and sampled
/// bindings then read. There is no implicit cross-API synchronization for
/// shared heaps, so unsynchronized reads race live writers (intermittent
/// `ERROR_DEVICE_LOST` / driver hangs on NVIDIA). The execute detour
/// signals `pending_value` after every submission; the draw gate below
/// waits (bounded) until every queue's completed value reaches its pending
/// value — i.e. the D3D12 GPU is provably quiet — before any Vulkan work
/// may touch imported resources. No registered/signalled queue, or a
/// bounded-wait timeout, fails closed to native D3D12 for that draw.
struct D3d12QueueSync {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    pending_value: u64,
}

static D3D12_QUEUE_SYNCS: Mutex<Vec<D3d12QueueSync>> = Mutex::new(Vec::new());
static SYNC_GATE_SKIP_LOG: AtomicUsize = AtomicUsize::new(0);

/// Bounded wait for D3D12 GPU quiescence: far beyond a frame's GPU work at
/// 60 FPS, far below any submission watchdog.
const D3D12_FLUSH_WAIT_TIMEOUT_MS: u32 = 250;

/// Pure quiescence predicate: a queue is quiet only once a signalled value
/// exists (`pending > 0`) and the GPU completed at least that value.
fn queue_sync_quiet(pending_value: u64, completed_value: u64) -> bool {
    pending_value > 0 && completed_value >= pending_value
}

/// Pure gate decision mirrored by the coordinator's in-routing check:
/// Vulkan may proceed only when no execution is possible this draw, or a
/// Present-time flush positively proved the D3D12 GPU quiet.
#[cfg(test)]
fn sync_gate_allows(vulkan_may_execute: bool, flush_quiet: Option<bool>) -> bool {
    !vulkan_may_execute || flush_quiet == Some(true)
}

/// Registers `queue` (idempotent by COM pointer) with a fresh fence.
/// # Safety: `queue_raw` must be a live `ID3D12CommandQueue`.
unsafe fn register_d3d12_queue_sync(queue_raw: *mut c_void) {
    if queue_raw.is_null() {
        return;
    }
    let queue_key = queue_raw as usize;
    {
        let guard = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
        if guard.iter().any(|e| e.queue.as_raw() as usize == queue_key) {
            return;
        }
    }
    let borrowed = ManuallyDrop::new(unsafe { IUnknown::from_raw(queue_raw) });
    let Ok(queue) = borrowed.cast::<ID3D12CommandQueue>() else {
        return;
    };
    let mut dev_opt: Option<ID3D12Device> = None;
    if unsafe { queue.GetDevice(&mut dev_opt) }.is_err() {
        return;
    }
    let Some(device) = dev_opt else { return };
    let Ok(fence) = (unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }) else {
        return;
    };
    let mut guard = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|e| e.queue.as_raw() as usize == queue_key) {
        guard.push(D3d12QueueSync {
            queue,
            fence,
            pending_value: 0,
        });
    }
}

/// Signals the next fence value on `queue` after a submission, marking all
/// work queued up to this execute as the pending quiescence target, and
/// raises the coordinator's zero-lock not-quiet flag (see
/// `real_shader_cutover::note_d3d12_sync_pending`).
fn signal_d3d12_queue_sync(queue_raw: *mut c_void) {
    let queue_key = queue_raw as usize;
    let mut guard = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.iter_mut().find(|e| e.queue.as_raw() as usize == queue_key) {
        entry.pending_value = entry.pending_value.saturating_add(1);
        let _ = unsafe { entry.queue.Signal(&entry.fence, entry.pending_value) };
        crate::real_shader_cutover::note_d3d12_sync_pending(true);
    }
}

/// Bounded-wait until every registered D3D12 queue is GPU-quiet. Returns
/// `false` (fail closed) when no queue has been registered/signalled yet or
/// any queue does not complete within [`D3D12_FLUSH_WAIT_TIMEOUT_MS`].
fn flush_d3d12_queues_quiet() -> bool {
    let snapshot: Vec<(ID3D12CommandQueue, ID3D12Fence, u64)> = {
        let guard = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .map(|e| (e.queue.clone(), e.fence.clone(), e.pending_value))
            .collect()
    };
    if snapshot.is_empty() {
        return false;
    }
    for (_queue, fence, pending) in &snapshot {
        if queue_sync_quiet(*pending, unsafe { fence.GetCompletedValue() }) {
            continue;
        }
        if *pending == 0 {
            return false;
        }
        let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if ev.is_null() {
            return false;
        }
        let wait_ok = unsafe { fence.SetEventOnCompletion(*pending, windows::Win32::Foundation::HANDLE(ev)) }.is_ok()
            && unsafe { WaitForSingleObject(ev, D3D12_FLUSH_WAIT_TIMEOUT_MS) } == 0;
        unsafe { CloseHandle(ev) };
        if !wait_ok {
            return false;
        }
    }
    true
}

/// Present-time cross-API flush: once per Present, bounded-wait until the
/// D3D12 GPU is quiet so the next frame's shadow draws may read imported
/// resources safely. Clears the coordinator's not-quiet flag on success;
/// on timeout leaves it set (routing fails closed natively) and retries
/// next Present. Never blocks Present beyond
/// [`D3D12_FLUSH_WAIT_TIMEOUT_MS`].
/// Phase 2 · Track 3e per-pass cross-API proof: bounded-wait until every
/// registered D3D12 queue is GPU-quiet *now* (mid-frame), clearing the
/// coordinator's not-quiet flag on success. The coordinator calls this from
/// `submit_pass` when the Present-time gate is closed, so a mid-frame
/// `ExecuteCommandLists` no longer holds every later pass native until the
/// next Present: the flush snapshot waits exactly the fence values signalled
/// up to this draw. Returns `false` (fail closed to native) on any timeout
/// or when no queue has been signalled yet.
pub fn prove_d3d12_queues_quiet_now() -> bool {
    if flush_d3d12_queues_quiet() {
        crate::real_shader_cutover::note_d3d12_sync_pending(false);
        true
    } else {
        false
    }
}

fn flush_d3d12_sync_at_present() {
    if !crate::real_shader_cutover::is_active() {
        return;
    }
    if flush_d3d12_queues_quiet() {
        crate::real_shader_cutover::note_d3d12_sync_pending(false);
    } else {
        let n = SYNC_GATE_SKIP_LOG.fetch_add(1, Ordering::AcqRel);
        if n < 16 {
            eprintln!("asa-client-prof: D3D12 GPU not proven quiet at Present (#{n}); shadow held native");
        }
    }
}

/// Phase 2 · Track 3d — spec-legal D3D12 `RENDER_TARGET`/`DEPTH_WRITE` ->
/// `COMMON` decompression of shadow attachments before Vulkan reads them.
///
/// Root cause (proven by T3c `8976573`): mid-frame, UE5's bound RTV0 lives in
/// `D3D12_RESOURCE_STATE_RENDER_TARGET` with NVIDIA DCC (delta color
/// compression) enabled. Reading that shared heap from Vulkan
/// (`copy_image_mip0` seed / native PNG readback in `live_bridge.rs`) without
/// first transitioning to `D3D12_RESOURCE_STATE_COMMON` (`0`, which
/// decompresses DCC) and flushing the D3D12 queue violates D3D12/Vulkan
/// interop and kills the NVIDIA device (`ERROR_DEVICE_LOST` inside
/// `copy_image_mip0` on `rt_R10G10B10A2_UNORM_934` at rung `seq=0..5`).
/// Sampled/SRV resources need no such barrier: their promotable states decay
/// to `COMMON` already. Only the non-promotable attachment states
/// (`RENDER_TARGET`, `DEPTH_WRITE`) are transitioned here.
///
/// Hazard discipline:
/// - Barriers NEVER go into UE's open recording command list (host-side
///   barriers there desync UE RDG state tracking and crashed the client —
///   see `append_pending_native_readbacks`). A dedicated list is submitted
///   on the same registered DIRECT queue. Queue FIFO ordering makes this
///   race-free: UE's not-yet-submitted open CL executes strictly after our
///   restore barrier, and previously submitted work is proven quiet before
///   the coordinator calls us (T3c Present-time gate, or the T3e per-pass
///   `prove_d3d12_queues_quiet_now` flush when mid-frame submissions closed
///   the Present-time gate).
/// - Submission bypasses our own `ExecuteCommandLists` detour (original fn
///   pointer) so decompress/restore does not trip the sync gate's
///   not-quiet flag and starve later shadow passes this frame.
/// - Bounded fence wait (`D3D12_FLUSH_WAIT_TIMEOUT_MS`) after both
///   directions; any failure fails closed to native D3D12 (coordinator
///   holds the pass native) and a best-effort restore is always attempted
///   so no resource is ever left in `COMMON` under UE.
pub struct DccDecompressGuard {
    items: Vec<(ID3D12Resource, D3D12_RESOURCE_STATES)>,
}

/// Pure attachment plan: deduplicated `(resource_ptr, D3D12 state before)`
/// pairs — color RTs are bound in `RENDER_TARGET`, the DSV in
/// `DEPTH_WRITE`. Null/tiny pointers are dropped.
fn dcc_attach_plan(rt_ptrs: &[usize], dsv_ptr: Option<usize>) -> Vec<(usize, D3D12_RESOURCE_STATES)> {
    let mut out: Vec<(usize, D3D12_RESOURCE_STATES)> = Vec::new();
    for &ptr in rt_ptrs {
        if ptr >= 0x1_0000 && !out.iter().any(|&(p, _)| p == ptr) {
            out.push((ptr, D3D12_RESOURCE_STATE_RENDER_TARGET));
        }
    }
    if let Some(ptr) = dsv_ptr.filter(|&p| p >= 0x1_0000) {
        if !out.iter().any(|&(p, _)| p == ptr) {
            out.push((ptr, D3D12_RESOURCE_STATE_DEPTH_WRITE));
        }
    }
    out
}

struct DccBarrierExecutor {
    queue: ID3D12CommandQueue,
    device: ID3D12Device,
    fence: ID3D12Fence,
    next_value: u64,
}

static DCC_BARRIER_EXECUTOR: Mutex<Option<DccBarrierExecutor>> = Mutex::new(None);

/// Bounded fence wait shared by both transition directions.
fn dcc_wait_fence(fence: &ID3D12Fence, value: u64) -> bool {
    if unsafe { fence.GetCompletedValue() } >= value {
        return true;
    }
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if ev.is_null() {
        return false;
    }
    let ok = unsafe { fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE(ev)) }.is_ok()
        && unsafe { WaitForSingleObject(ev, D3D12_FLUSH_WAIT_TIMEOUT_MS) } == 0;
    unsafe { CloseHandle(ev) };
    ok
}

impl DccBarrierExecutor {
    fn create(queue: ID3D12CommandQueue, device: ID3D12Device) -> Option<Self> {
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Self {
            queue,
            device,
            fence,
            next_value: 0,
        })
    }

    /// Executes one barrier-only list on the DIRECT queue and bounded-waits
    /// its fence. Returns `true` only when the GPU completed the barriers.
    ///
    /// A FRESH allocator+list is created per run and never Reset: our list's
    /// vtable is hooked, and `detour_cl_reset` re-enters the coordinator
    /// (`on_cl_reset` locks `GLOBAL_COORDINATOR`) — but the draw path calling
    /// us already holds that exact mutex, so Reset deadlocks the render
    /// thread (proven live: GameThread 120 s timeout after submit#0
    /// EXECUTED, restore never returned). Create/Close/ResourceBarrier
    /// detours are coordinator-free and proven safe. The bounded fence wait
    /// makes dropping the allocator/list right after submission safe.
    fn run_barriers(&mut self, items: &[(ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)]) -> bool {
        if items.is_empty() {
            return true;
        }
        let allocator = unsafe {
            self.device
                .CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        };
        let Ok(allocator) = allocator else { return false };
        let list = unsafe {
            self.device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        };
        let Ok(list) = list else { return false };
        for (res, before, after) in items {
            unsafe { emit_native_transition(&list, res, *before, *after) };
        }
        if unsafe { list.Close() }.is_err() {
            return false;
        }
        // Submit via the ORIGINAL ExecuteCommandLists (bypass our detour so
        // the T3c sync gate does not latch not-quiet for this frame).
        let queue_raw = self.queue.as_raw();
        let vt = unsafe { *(queue_raw as *const *mut usize) };
        let orig_addr = ORIG_QUEUE_EXECUTE_CMD_LISTS.lookup(vt as usize);
        if orig_addr == 0 {
            // No original captured for this queue's vtable: fail closed
            // BEFORE any state change (barriers were only recorded host-side).
            return false;
        }
        let mut list_raw = list.as_raw();
        let orig: QueueExecuteCommandListsFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(queue_raw, 1, &mut list_raw) };
        self.next_value = self.next_value.saturating_add(1);
        let value = self.next_value;
        if unsafe { self.queue.Signal(&self.fence, value) }.is_err() {
            return false;
        }
        dcc_wait_fence(&self.fence, value)
    }
}

/// Returns the cached barrier executor for the registered DIRECT queue
/// (creating allocator/list/fence on first use or queue change).
fn with_dcc_barrier_executor<R>(f: impl FnOnce(&mut DccBarrierExecutor) -> R) -> Option<R> {
    let mut guard = DCC_BARRIER_EXECUTOR.lock().unwrap_or_else(|e| e.into_inner());
    let need_create = match guard.as_ref() {
        None => true,
        Some(ex) => {
            // DIRECT queue only: graphics CLs (and their RT writes) run there.
            let queue_type = unsafe { ex.queue.GetDesc() }.Type;
            queue_type != D3D12_COMMAND_LIST_TYPE_DIRECT
        }
    };
    if need_create {
        let queue = {
            let syncs = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
            syncs
                .iter()
                .find(|e| (unsafe { e.queue.GetDesc() }.Type) == D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map(|e| e.queue.clone())?
        };
        let mut dev_opt: Option<ID3D12Device> = None;
        if unsafe { queue.GetDevice(&mut dev_opt) }.is_err() {
            return None;
        }
        let device = dev_opt?;
        *guard = DccBarrierExecutor::create(queue, device);
    }
    guard.as_mut().map(f)
}

fn dcc_cast_resources(plan: &[(usize, D3D12_RESOURCE_STATES)]) -> Option<Vec<(ID3D12Resource, D3D12_RESOURCE_STATES)>> {
    let mut out = Vec::with_capacity(plan.len());
    for &(ptr, state) in plan {
        let borrowed = ManuallyDrop::new(unsafe { IUnknown::from_raw(ptr as *mut c_void) });
        let res = borrowed.cast::<ID3D12Resource>().ok()?;
        out.push((res, state));
    }
    Some(out)
}

/// Transitions every planned attachment `before -> COMMON` on a dedicated
/// DIRECT-queue list and bounded-waits until DCC is decompressed. `None`
/// (fail closed to native) on any failure; a best-effort restore runs first
/// so resources are never left in `COMMON`.
pub fn decompress_attachments_to_common(rt_ptrs: &[usize], dsv_ptr: Option<usize>) -> Option<DccDecompressGuard> {
    let plan = dcc_attach_plan(rt_ptrs, dsv_ptr);
    if plan.is_empty() {
        return Some(DccDecompressGuard { items: Vec::new() });
    }
    // No DIRECT queue has ever been registered by the Execute detour: no
    // D3D12 work has been submitted yet, so no D3D12 GPU writer (and no
    // DCC-compressed RT contents) can exist — decompression is a no-op.
    // This also keeps offline/mock routing tests (fake resource pointers,
    // no live device) from ever touching COM. Once UE submits anything,
    // the queue registers and every later pass takes the full path below.
    let direct_registered = {
        let syncs = D3D12_QUEUE_SYNCS.lock().unwrap_or_else(|e| e.into_inner());
        syncs
            .iter()
            .any(|e| (unsafe { e.queue.GetDesc() }.Type) == D3D12_COMMAND_LIST_TYPE_DIRECT)
    };
    if !direct_registered {
        return Some(DccDecompressGuard { items: Vec::new() });
    }
    let items = dcc_cast_resources(&plan)?;
    let barriers: Vec<(ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)> = items
        .iter()
        .map(|(res, before)| (res.clone(), *before, D3D12_RESOURCE_STATE_COMMON))
        .collect();
    let ok = with_dcc_barrier_executor(|ex| ex.run_barriers(&barriers))?;
    if !ok {
        eprintln!(
            "asa-client-prof: DCC decompress barrier did not complete; restoring COMMON->before and holding shadow native"
        );
        let restore: Vec<(ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)> = items
            .iter()
            .map(|(res, before)| (res.clone(), D3D12_RESOURCE_STATE_COMMON, *before))
            .collect();
        let _ = with_dcc_barrier_executor(|ex| ex.run_barriers(&restore));
        return None;
    }
    Some(DccDecompressGuard { items })
}

/// Restores every decompressed attachment `COMMON -> before` and
/// bounded-waits. Queue FIFO ordering guarantees UE's later-submitted CLs
/// observe the restored state even if this wait times out (logged loudly).
pub fn restore_attachments_from_common(guard: DccDecompressGuard) {
    if guard.items.is_empty() {
        return;
    }
    let barriers: Vec<(ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)> = guard
        .items
        .iter()
        .map(|(res, before)| (res.clone(), D3D12_RESOURCE_STATE_COMMON, *before))
        .collect();
    let ok = with_dcc_barrier_executor(|ex| ex.run_barriers(&barriers)).unwrap_or(false);
    if !ok {
        eprintln!(
            "asa-client-prof: DCC restore barrier did not complete within bound (queue FIFO still orders it before UE submits)"
        );
    }
}

unsafe extern "system" fn detour_queue_execute_command_lists(
    queue: *mut c_void,
    num_lists: u32,
    pp_lists: *const *mut c_void,
) {
    let vt = unsafe { read_com_vtable(queue) };
    if ATTACHED.load(Ordering::Acquire)
        && HOOKS_INSTALLED.load(Ordering::Acquire)
        && !pp_lists.is_null()
        && num_lists > 0
    {
        let n = (num_lists as usize).min(256);
        for i in 0..n {
            let cl_raw = unsafe { *pp_lists.add(i) };
            ensure_cl_vtable_hooked_raw(cl_raw, "ExecuteCommandLists");
        }
    }
    let orig_addr = ORIG_QUEUE_EXECUTE_CMD_LISTS.lookup(vt);
    if orig_addr != 0 {
        let orig: QueueExecuteCommandListsFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(queue, num_lists, pp_lists) };
    }
    // Cross-API sync: register this queue once and signal after the lists
    // are queued, so the draw gate can prove GPU quiescence before Vulkan
    // touches imported resources. Only paid while cutover is active.
    if crate::real_shader_cutover::is_active() {
        unsafe { register_d3d12_queue_sync(queue) };
        signal_d3d12_queue_sync(queue);
    }
}

// =============================================================================
// Command-List COM Detours (Per-Vtable Original Dispatch + 1-Load Fast-Path)
// =============================================================================

macro_rules! def_root_va_detour {
    ($name:ident, $orig:ident, $kind:expr) => {
        unsafe extern "system" fn $name(cl: *mut c_void, param: u32, gpu_va: u64) {
            let vt = unsafe { read_com_vtable(cl) };
            if CAPTURING_ACTIVE.load(Ordering::Acquire) {
                with_rt_lock(|rt| {
                    let store = &rt.store;
                    rt.frame.on_set_root_va(store, cl as usize, $kind, param, gpu_va);
                });
            }
            if crate::real_shader_cutover::is_active() {
                let mut resolved: Option<(usize, u64, u64, Option<u32>)> = None;
                with_rt_trylock(|rt| {
                    if let Some((r, off)) = rt.store.resources.lookup_by_gpu_va(gpu_va) {
                        if r.ptr != 0 {
                            resolved = Some((r.ptr, off, r.width.saturating_sub(off), r.heap_type));
                        }
                    }
                });
                if let Some((res_ptr, byte_off, range_bytes, heap_type)) = resolved {
                    // CPU-visible UPLOAD root buffers can never be SHARED:
                    // map the live range so submit-time snapshots it into a
                    // real Vulkan buffer instead of dropping the binding.
                    // Stored `heap_type` is often `None` (ObservedView
                    // records), so the hook queries live heap properties.
                    let _ = heap_type;
                    let cpu_data_ptr = unsafe { map_upload_root_buffer(res_ptr as *mut c_void, byte_off, range_bytes) };
                    crate::real_shader_cutover::on_cl_set_root_va_with_cpu(
                        cl as usize,
                        $kind,
                        param,
                        res_ptr,
                        byte_off,
                        range_bytes,
                        cpu_data_ptr,
                    );
                }
            }
            let orig_addr = $orig.lookup(vt);
            if orig_addr != 0 {
                let orig: ClSetRootVaFn = unsafe { std::mem::transmute(orig_addr) };
                unsafe { orig(cl, param, gpu_va) };
            }
        }
    };
}

/// Maps a CPU-visible UPLOAD-heap root buffer range and returns the CPU
/// pointer to `byte_off` (kept mapped for the process lifetime — UE upload
/// rings are persistent; unmapping would race the GPU writer). Returns `0`
/// on any cast/Map failure (fail closed: binding stays dropped).
/// # Safety: `res_ptr` must be a live `ID3D12Resource` COM pointer.
unsafe fn map_upload_root_buffer(res_ptr: *mut c_void, byte_off: u64, range: u64) -> usize {
    if res_ptr.is_null() {
        return 0;
    }
    let borrowed = ManuallyDrop::new(unsafe { IUnknown::from_raw(res_ptr) });
    let Ok(resource) = borrowed.cast::<ID3D12Resource>() else {
        return 0;
    };
    // CPU visibility is proven by Map itself (Phase 2 Track 3f): the previous
    // `GetHeapProperties` Type==UPLOAD gate silently dropped ring buffers
    // whose heap query failed or reported non-UPLOAD for ObservedView-tracked
    // resources. Map on a non-CPU-visible heap fails cleanly with no state
    // change, so attempting it is safe; success is the proof.
    let desc = unsafe { resource.GetDesc() };
    let size = if range == 0 || byte_off.saturating_add(range) > desc.Width {
        desc.Width
    } else {
        byte_off.saturating_add(range)
    };
    if byte_off >= size {
        return 0;
    }
    let mut mapped: *mut c_void = std::ptr::null_mut();
    let read_range = D3D12_RANGE {
        Begin: byte_off as usize,
        End: size.min(usize::MAX as u64) as usize,
    };
    if unsafe { resource.Map(0, Some(&read_range), Some(&mut mapped)) }.is_err() || mapped.is_null() {
        return 0;
    }
    (mapped as usize).saturating_add(byte_off as usize)
}

macro_rules! def_root_table_detour {
    ($name:ident, $orig:ident, $kind:expr) => {
        unsafe extern "system" fn $name(cl: *mut c_void, param: u32, handle: D3D12_GPU_DESCRIPTOR_HANDLE) {
            let vt = unsafe { read_com_vtable(cl) };
            if CAPTURING_ACTIVE.load(Ordering::Acquire) {
                with_rt_lock(|rt| {
                    let store = &rt.store;
                    rt.frame
                        .on_set_root_descriptor_table(store, cl as usize, $kind, param, handle.ptr)
                });
            }
            if crate::real_shader_cutover::is_active() {
                crate::real_shader_cutover::on_cl_set_root_descriptor_table(
                    cl as usize,
                    $kind,
                    param,
                    handle.ptr as usize,
                );
            }
            let orig_addr = $orig.lookup(vt);
            if orig_addr != 0 {
                let orig: ClSetRootTableFn = unsafe { std::mem::transmute(orig_addr) };
                unsafe { orig(cl, param, handle) };
            }
        }
    };
}

macro_rules! def_root_const_detour {
    ($single:ident, $orig_s:ident, $multi:ident, $orig_m:ident, $kind:expr) => {
        unsafe extern "system" fn $single(cl: *mut c_void, param: u32, src: u32, off: u32) {
            let vt = unsafe { read_com_vtable(cl) };
            if CAPTURING_ACTIVE.load(Ordering::Acquire) {
                with_rt_lock(|rt| {
                    rt.frame
                        .on_set_root_32bit_constants(cl as usize, $kind, param, off, &[src])
                });
            }
            if crate::real_shader_cutover::is_active() {
                crate::real_shader_cutover::on_cl_set_root_32bit_constants(
                    cl as usize,
                    $kind.is_compute(),
                    param,
                    off,
                    &[src],
                );
            }
            let orig_addr = $orig_s.lookup(vt);
            if orig_addr != 0 {
                let orig: ClSetRootConstFn = unsafe { std::mem::transmute(orig_addr) };
                unsafe { orig(cl, param, src, off) };
            }
        }
        unsafe extern "system" fn $multi(cl: *mut c_void, param: u32, num: u32, p_src: *const c_void, off: u32) {
            let vt = unsafe { read_com_vtable(cl) };
            let cap = CAPTURING_ACTIVE.load(Ordering::Acquire);
            let cut = crate::real_shader_cutover::is_active();
            if (cap || cut) && !p_src.is_null() && num > 0 {
                let vals = unsafe { std::slice::from_raw_parts(p_src.cast::<u32>(), (num as usize).min(64)) };
                if cap {
                    with_rt_lock(|rt| {
                        rt.frame
                            .on_set_root_32bit_constants(cl as usize, $kind, param, off, vals)
                    });
                }
                if cut {
                    crate::real_shader_cutover::on_cl_set_root_32bit_constants(
                        cl as usize,
                        $kind.is_compute(),
                        param,
                        off,
                        vals,
                    );
                }
            }
            let orig_addr = $orig_m.lookup(vt);
            if orig_addr != 0 {
                let orig: ClSetRootConstsFn = unsafe { std::mem::transmute(orig_addr) };
                unsafe { orig(cl, param, num, p_src, off) };
            }
        }
    };
}

macro_rules! def_cl_ptr_detour {
    ($name:ident, $orig:ident, $method:ident, $is_compute_rs:expr) => {
        unsafe extern "system" fn $name(cl: *mut c_void, ptr: *mut c_void) {
            let vt = unsafe { read_com_vtable(cl) };
            if CAPTURING_ACTIVE.load(Ordering::Acquire) {
                with_rt_lock(|rt| rt.frame.$method(cl as usize, ptr as usize));
            }
            if crate::real_shader_cutover::is_active() {
                crate::real_shader_cutover::on_cl_set_root_signature(cl as usize, $is_compute_rs, ptr as usize);
            }
            let orig_addr = $orig.lookup(vt);
            if orig_addr != 0 {
                let orig: ClSetPtrFn = unsafe { std::mem::transmute(orig_addr) };
                unsafe { orig(cl, ptr) };
            }
        }
    };
}

macro_rules! def_cl_dispatch_detour {
    ($name:ident, $orig:ident, $op:expr) => {
        unsafe extern "system" fn $name(cl: *mut c_void, x: u32, y: u32, z: u32) {
            let vt = unsafe { read_com_vtable(cl) };
            if CAPTURING_ACTIVE.load(Ordering::Acquire) {
                with_rt_lock(|rt| {
                    let store = &rt.store;
                    rt.frame
                        .on_draw_or_dispatch(store, cl as usize, $op, [x, y, z, 0]);
                });
            }
            let skip_native = if crate::real_shader_cutover::is_active() {
                crate::real_shader_cutover::on_cl_draw_or_dispatch(cl as usize, $op, [x, y, z, 0])
            } else {
                false
            };
            if !skip_native {
                let orig_addr = $orig.lookup(vt);
                if orig_addr != 0 {
                    let orig: ClDispatchFn = unsafe { std::mem::transmute(orig_addr) };
                    unsafe { orig(cl, x, y, z) };
                }
            }
        }
    };
}

def_root_va_detour!(detour_cl_set_gfx_cbv, ORIG_CL_SET_GFX_CBV, RootBindKind::GraphicsCbv);
def_root_va_detour!(detour_cl_set_gfx_srv, ORIG_CL_SET_GFX_SRV, RootBindKind::GraphicsSrv);
def_root_va_detour!(detour_cl_set_gfx_uav, ORIG_CL_SET_GFX_UAV, RootBindKind::GraphicsUav);
def_root_va_detour!(detour_cl_set_comp_cbv, ORIG_CL_SET_COMP_CBV, RootBindKind::ComputeCbv);
def_root_va_detour!(detour_cl_set_comp_srv, ORIG_CL_SET_COMP_SRV, RootBindKind::ComputeSrv);
def_root_va_detour!(detour_cl_set_comp_uav, ORIG_CL_SET_COMP_UAV, RootBindKind::ComputeUav);
def_root_table_detour!(
    detour_cl_set_gfx_table,
    ORIG_CL_SET_GFX_TABLE,
    RootBindKind::GraphicsDescriptorTable
);
def_root_table_detour!(
    detour_cl_set_comp_table,
    ORIG_CL_SET_COMP_TABLE,
    RootBindKind::ComputeDescriptorTable
);
def_root_const_detour!(
    detour_cl_set_gfx_const,
    ORIG_CL_SET_GFX_CONST,
    detour_cl_set_gfx_consts,
    ORIG_CL_SET_GFX_CONSTS,
    RootBindKind::Graphics32BitConstants
);
def_root_const_detour!(
    detour_cl_set_comp_const,
    ORIG_CL_SET_COMP_CONST,
    detour_cl_set_comp_consts,
    ORIG_CL_SET_COMP_CONSTS,
    RootBindKind::Compute32BitConstants
);
def_cl_ptr_detour!(
    detour_cl_set_compute_root_signature,
    ORIG_CL_SET_COMP_RS,
    on_set_compute_root_signature,
    true
);
def_cl_ptr_detour!(
    detour_cl_set_graphics_root_signature,
    ORIG_CL_SET_GFX_RS,
    on_set_graphics_root_signature,
    false
);
def_cl_dispatch_detour!(detour_cl_dispatch, ORIG_CL_DISPATCH, DrawOpKind::Dispatch);
def_cl_dispatch_detour!(
    detour_cl6_dispatch_mesh,
    ORIG_CL_DISPATCH_MESH,
    DrawOpKind::DispatchMesh
);

unsafe extern "system" fn detour_cl_set_pipeline_state(cl: *mut c_void, ptr: *mut c_void) {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        with_rt_lock(|rt| rt.frame.on_set_pipeline_state(cl as usize, ptr as usize));
    }
    if crate::real_shader_cutover::is_active() {
        crate::real_shader_cutover::on_cl_set_pipeline_state(cl as usize, ptr as usize);
    }
    let orig_addr = ORIG_CL_SET_PSO.lookup(vt);
    if orig_addr != 0 {
        let orig: ClSetPtrFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, ptr) };
    }
}

unsafe extern "system" fn detour_cl_ia_set_vertex_buffers(
    cl: *mut c_void,
    start_slot: u32,
    num_views: u32,
    p_views: *const D3D12_VERTEX_BUFFER_VIEW,
) {
    let vt = unsafe { read_com_vtable(cl) };
    let cap = CAPTURING_ACTIVE.load(Ordering::Acquire);
    let cut = crate::real_shader_cutover::is_active();
    if (cap || cut) && !p_views.is_null() && num_views > 0 {
        let count = (num_views as usize).min(32);
        let mut views = [(0u64, 0u32, 0u32); 32];
        for (i, slot) in views.iter_mut().enumerate().take(count) {
            let v = unsafe { *p_views.add(i) };
            *slot = (v.BufferLocation, v.SizeInBytes, v.StrideInBytes);
        }
        let mut vb_binds: [(u32, usize, u64, u64, u32); 32] = [(0, 0, 0, 0, 0); 32];
        let mut vb_n = 0usize;
        // Hot per-draw path: never BLOCK on CAPTURE_STATE when not capturing a frame.
        // Cutover-only resolution uses try_lock and silently skips on contention (the draw
        // then falls back to native in cutover); blocking here serialized every RHI thread
        // behind Present/PSO work during map load and starved the game thread (GC watchdog).
        let apply = |rt: &mut CaptureRuntime| {
            let store = &rt.store;
            if cap {
                rt.frame
                    .on_ia_set_vertex_buffers(store, cl as usize, start_slot, &views[..count]);
            }
            if cut {
                for (i, &(va, size_bytes, stride_bytes)) in views[..count].iter().enumerate() {
                    let slot = start_slot.saturating_add(i as u32);
                    if va == 0 && size_bytes == 0 {
                        if vb_n < vb_binds.len() {
                            vb_binds[vb_n] = (slot, 0, 0, 0, 0);
                            vb_n += 1;
                        }
                        continue;
                    }
                    if let Some((r, off)) = store.resources.lookup_by_gpu_va(va) {
                        if r.ptr != 0 && vb_n < vb_binds.len() {
                            let sz = if size_bytes > 0 {
                                u64::from(size_bytes)
                            } else {
                                r.width.saturating_sub(off)
                            };
                            vb_binds[vb_n] = (slot, r.ptr, off, sz, stride_bytes);
                            vb_n += 1;
                        }
                    }
                }
            }
        };
        if cap {
            with_rt_lock(apply);
        } else {
            with_rt_trylock(apply);
        }
        for &(slot, ptr, off, sz, stride) in &vb_binds[..vb_n] {
            crate::real_shader_cutover::on_cl_set_vertex_buffer(cl as usize, slot, ptr, off, sz, stride);
        }
    }
    let orig_addr = ORIG_CL_IA_SET_VB.lookup(vt);
    if orig_addr != 0 {
        let orig: ClIaSetVbFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, start_slot, num_views, p_views) };
    }
}

unsafe extern "system" fn detour_cl_ia_set_index_buffer(cl: *mut c_void, p_view: *const D3D12_INDEX_BUFFER_VIEW) {
    let vt = unsafe { read_com_vtable(cl) };
    let cap = CAPTURING_ACTIVE.load(Ordering::Acquire);
    let cut = crate::real_shader_cutover::is_active();
    if cap || cut {
        let view = (!p_view.is_null()).then(|| {
            let v = unsafe { *p_view };
            (v.BufferLocation, v.SizeInBytes, v.Format.0 as u32)
        });
        let mut ib_bind: Option<crate::real_shader_cutover::BoundIndexBuffer> = None;
        let mut ib_clear = false;
        // Same non-blocking rule as IASetVertexBuffers: cutover-only index resolution must
        // never block on CAPTURE_STATE during map load (try_lock; skip cleanly on contention).
        let apply = |rt: &mut CaptureRuntime| {
            let store = &rt.store;
            if cap {
                rt.frame.on_ia_set_index_buffer(store, cl as usize, view);
            }
            if cut {
                match view {
                    Some((va, size_bytes, dxgi_fmt)) if va != 0 || size_bytes != 0 => {
                        if let Some((r, off)) = store.resources.lookup_by_gpu_va(va) {
                            if r.ptr != 0 {
                                let sz = if size_bytes > 0 {
                                    u64::from(size_bytes)
                                } else {
                                    r.width.saturating_sub(off)
                                };
                                ib_bind = Some(crate::real_shader_cutover::BoundIndexBuffer {
                                    resource_ptr: r.ptr,
                                    byte_offset: off,
                                    size_bytes: sz,
                                    dxgi_format: dxgi_fmt,
                                });
                            }
                        }
                    }
                    _ => {
                        ib_clear = true;
                    }
                }
            }
        };
        if cap {
            with_rt_lock(apply);
        } else {
            with_rt_trylock(apply);
        }
        if ib_clear || ib_bind.is_some() {
            crate::real_shader_cutover::on_cl_set_index_buffer(cl as usize, ib_bind);
        }
    }
    let orig_addr = ORIG_CL_IA_SET_IB.lookup(vt);
    if orig_addr != 0 {
        let orig: ClIaSetIbFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, p_view) };
    }
}

/// Resolves + records every bound AOV (MRT/DSV/UAV) for a pass-boundary context, when enabled.
fn record_aov_context(rt: &mut CaptureRuntime, cl: *mut c_void, ctx: &super::AovPassContext) {
    if !rt.config.rt_readback {
        return;
    }
    let Some(dev) = rt.device.clone() else {
        return;
    };
    let bindings = resolve_aov_bindings(&rt.store, ctx);
    if bindings.is_empty() {
        return;
    }
    let caps = rt.config.aov_caps;
    unsafe {
        record_rt_readback(
            &dev,
            cl,
            &rt.store,
            &mut rt.frame,
            &mut rt.readback_queue,
            &caps,
            ctx.pass_index,
            ctx.pass_name.clone(),
            ctx.pass_path.clone(),
            &bindings,
        );
    }
}

unsafe extern "system" fn detour_cl_close(cl: *mut c_void) -> i32 {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            with_rt_lock(|rt| {
                if let Some(ctx) = rt.frame.on_close_cmdlist(cl as usize) {
                    record_aov_context(rt, cl, &ctx);
                }
            });
        }
    }
    let orig_addr = ORIG_CL_CLOSE.lookup(vt);
    let hr = if orig_addr != 0 {
        let orig: ClCloseFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl) }
    } else {
        0
    };
    if hr >= 0 {
        ensure_cl_vtable_hooked_raw(cl, "Close");
    }
    hr
}

unsafe extern "system" fn detour_cl_reset(cl: *mut c_void, p_alloc: *mut c_void, p_pso: *mut c_void) -> i32 {
    let vt = unsafe { read_com_vtable(cl) };
    let orig_addr = ORIG_CL_RESET.lookup(vt);
    let hr = if orig_addr != 0 {
        let orig: ClResetFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, p_alloc, p_pso) }
    } else {
        0
    };
    if hr >= 0 {
        // After Reset succeeds, D3D12 transitions the CL to its OPEN vtable — ensure it is hooked.
        ensure_cl_vtable_hooked_raw(cl, "Reset");
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            with_rt_lock(|rt| {
                rt.frame.on_reset_cmdlist(cl as usize);
                if !p_pso.is_null() {
                    rt.frame.on_set_pipeline_state(cl as usize, p_pso as usize);
                }
            });
        }
        if crate::real_shader_cutover::is_active() {
            crate::real_shader_cutover::on_cl_reset(cl as usize, p_pso as usize);
        }
    }
    hr
}

unsafe extern "system" fn detour_cl_begin_event(cl: *mut c_void, meta: u32, p_data: *const c_void, size: u32) {
    let vt = unsafe { read_com_vtable(cl) };
    let cap = CAPTURING_ACTIVE.load(Ordering::Acquire);
    let cut = crate::real_shader_cutover::is_active();
    if cap || cut {
        let name = if !p_data.is_null() && size > 0 {
            let slice =
                unsafe { std::slice::from_raw_parts(p_data.cast::<u8>(), (size as usize).min(MAX_PIX_EVENT_BYTES)) };
            decode_pix_event_name(meta, slice)
        } else {
            String::new()
        };
        if cut {
            crate::real_shader_cutover::on_cl_begin_event(cl as usize, &name);
        }
        if cap {
            with_rt_lock(|rt| rt.frame.on_begin_event(cl as usize, name));
        }
    }
    let orig_addr = ORIG_CL_BEGIN_EVENT.lookup(vt);
    if orig_addr != 0 {
        let orig: ClBeginEventFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, meta, p_data, size) };
    }
}

unsafe extern "system" fn detour_cl_end_event(cl: *mut c_void) {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        if let Some(_g) = ReentrancyGuard::try_enter() {
            with_rt_lock(|rt| {
                if let Some(ctx) = rt.frame.active_pass_aov_context(cl as usize) {
                    rt.frame.mark_pass_rt_readback_attempted(ctx.pass_index);
                    record_aov_context(rt, cl, &ctx);
                }
                rt.frame.on_end_event(cl as usize);
            });
        }
    }
    if crate::real_shader_cutover::is_active() {
        crate::real_shader_cutover::on_cl_end_event(cl as usize);
    }
    let orig_addr = ORIG_CL_END_EVENT.lookup(vt);
    if orig_addr != 0 {
        let orig: ClEndEventFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl) };
    }
}

unsafe extern "system" fn detour_cl_om_set_render_targets(
    cl: *mut c_void,
    num_rtvs: u32,
    p_rtvs: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    single: i32,
    p_dsv: *const D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let vt = unsafe { read_com_vtable(cl) };
    let cap = CAPTURING_ACTIVE.load(Ordering::Acquire);
    let cut = crate::real_shader_cutover::is_active();
    if cap || cut {
        let mut rtvs = [0usize; 8];
        let count = if !p_rtvs.is_null() {
            let n = (num_rtvs as usize).min(8);
            if single != 0 && n > 0 {
                // `RTsSingleHandleToDescriptorRange=TRUE`: `p_rtvs` is ONE base
                // handle; slots 1..n live at `base + i*increment`. Reading only
                // the base silently dropped every MRT slot past 0 (UE RDG binds
                // GBuffer MRTs exactly this way). Unknown increment fails closed
                // to the base handle only.
                let base = unsafe { (*p_rtvs).ptr };
                let mut increment = 0usize;
                with_rt_trylock(|rt| {
                    increment = rt
                        .store
                        .resources
                        .descriptor_increment_for_cpu(base)
                        .map(|v| v as usize)
                        .unwrap_or(0);
                    if increment == 0 {
                        if let Some(dev) = rt.device.as_ref() {
                            increment = unsafe {
                                dev.GetDescriptorHandleIncrementSize(
                                    windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                                )
                            } as usize;
                        }
                    }
                });
                let expanded = expand_single_handle_range(base, n, increment);
                let got = expanded.len();
                rtvs[..got].copy_from_slice(&expanded);
                got
            } else {
                for (i, slot) in rtvs.iter_mut().enumerate().take(n) {
                    *slot = unsafe { (*p_rtvs.add(i)).ptr };
                }
                n
            }
        } else {
            0
        };
        let dsv = (!p_dsv.is_null()).then(|| unsafe { (*p_dsv).ptr }).filter(|&p| p != 0);
        if cap {
            if let Some(_g) = ReentrancyGuard::try_enter() {
                with_rt_lock(|rt| {
                    if let Some(ctx) = rt.frame.on_om_set_render_targets(cl as usize, &rtvs[..count], dsv) {
                        record_aov_context(rt, cl, &ctx);
                    }
                });
            }
        }
        if cut {
            crate::real_shader_cutover::on_cl_om_set_render_targets(cl as usize, &rtvs[..count], dsv);
        }
    }
    let orig_addr = ORIG_CL_OM_SET_RTS.lookup(vt);
    if orig_addr != 0 {
        let orig: ClOmSetRtsFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, num_rtvs, p_rtvs, single, p_dsv) };
    }
}

/// Post-barrier bindless-LUT capture: after the original `ResourceBarrier`, any
/// transition that completes a known atmosphere LUT write (`UAV`/`RT` ->
/// shader-read) is copied out inline (`StateAfter -> COPY_SOURCE -> StateAfter`)
/// via the same bounded `record_rt_readback` path as pass-boundary AOVs. SM 6.6
/// bindless LUTs are invisible to root-descriptor-table UAV scans, so this is
/// the only hook that sees them. Fail-closed: capture active + rt_readback on,
/// direct/compute list, live tracked resource, per-frame dedup + cap of 16.
unsafe extern "system" fn detour_cl_resource_barrier(
    cl: *mut c_void,
    num_barriers: u32,
    barriers: *const D3D12_RESOURCE_BARRIER,
) {
    let vt = unsafe { read_com_vtable(cl) };
    let orig_addr = ORIG_CL_RESOURCE_BARRIER.lookup(vt);
    if orig_addr != 0 {
        let orig: ClResourceBarrierFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cl, num_barriers, barriers) };
    }
    if !CAPTURING_ACTIVE.load(Ordering::Acquire) || barriers.is_null() || num_barriers == 0 {
        return;
    }
    let Some(_g) = ReentrancyGuard::try_enter() else {
        return;
    };
    // Snapshot barrier fields up front (caller-owned array; pResource refs are
    // borrowed via `as_raw` only — never dropped/released here).
    let mut snaps: Vec<(usize, u32, u32, u32)> = Vec::new();
    for i in 0..num_barriers as usize {
        let b = unsafe { &*barriers.add(i) };
        if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
            continue;
        }
        let tr = unsafe { &b.Anonymous.Transition };
        let res_ptr = tr.pResource.as_ref().map(|r| r.as_raw() as usize).unwrap_or(0);
        snaps.push((res_ptr, tr.StateBefore.0 as u32, tr.StateAfter.0 as u32, tr.Subresource));
    }
    with_rt_lock(|rt| {
        if !rt.config.rt_readback || rt.device.is_none() {
            return;
        }
        for (res_ptr, before, after, subresource) in snaps {
            if res_ptr < 0x1_0000 || !is_lut_capture_transition(true, before, after, subresource) {
                continue;
            }
            if !super::lifetime::is_resource_alive(res_ptr) {
                continue;
            }
            let Some(rec) = rt.store.resources.lookup_by_ptr(res_ptr).cloned() else {
                continue;
            };
            let Some(label) = lut_slot_label(
                rec.dimension,
                rec.width as u32,
                rec.height,
                u32::from(rec.depth_or_array_size),
                rec.sample_count,
            ) else {
                continue;
            };
            let Some(slot) = claim_lut_readback(&rt.frame.lut_readbacks_claimed, res_ptr, &label) else {
                continue;
            };
            rt.frame.lut_readbacks_claimed.push((res_ptr, slot.clone()));
            let binding = AovBinding {
                binding_slot: slot,
                kind: AovKind::Uav,
                cpu_handle: 0,
                resource_ptr: res_ptr,
                resource_id: Some(rec.resource_id),
                view_format: rec.dxgi_format,
                mip_slice: 0,
                first_array_slice: 0,
                restore_state: Some(after),
            };
            let pass_index = rt.frame.passes.len();
            let caps = rt.config.aov_caps;
            unsafe {
                record_rt_readback(
                    rt.device.as_ref().expect("checked above"),
                    cl,
                    &rt.store,
                    &mut rt.frame,
                    &mut rt.readback_queue,
                    &caps,
                    pass_index,
                    "LutCapture".to_owned(),
                    "LutCapture".to_owned(),
                    std::slice::from_ref(&binding),
                );
            }
        }
    });
}

// =============================================================================
// Post-draw native RT readbacks for ShadowVerify E010 pairs
// (`shadow_<seq>_native.png` beside the bridge's `shadow_<seq>_vulkan.png`).
// =============================================================================

struct PendingNativeRt {
    buf: ID3D12Resource,
    seq: u64,
    width: u32,
    height: u32,
    dxgi_format: u32,
    row_pitch: usize,
    total_bytes: usize,
}

static PENDING_NATIVE_RTS: Mutex<Vec<PendingNativeRt>> = Mutex::new(Vec::new());

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(attrs: *const c_void, manual: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

unsafe fn emit_native_transition(
    cl: &ID3D12GraphicsCommandList,
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let mut barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(res.clone())),
                Subresource: 0,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    };
    unsafe { cl.ResourceBarrier(std::slice::from_ref(&barrier)) };
    let tr = unsafe { ManuallyDrop::take(&mut barrier.Anonymous.Transition) };
    let _ = ManuallyDrop::into_inner(tr.pResource);
}

/// Appends post-draw native RT readback copies for any shadow-executed passes
/// the coordinator just routed on this command list. Fail-closed per item.
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn append_pending_native_readbacks(cl_raw: *mut c_void) {
    // Host-side D3D12 barrier transitions desync UE RDG state tracking and
    // crashed the client (exit 3) on multi-submit rungs. Native PNGs are
    // captured bridge-side from the Vulkan import instead; drain and drop.
    let _ = cl_raw;
    if crate::real_shader_cutover::is_active() {
        let _ = crate::real_shader_cutover::take_pending_native_readbacks();
    }
    return;
    #[allow(unreachable_code)]
    {
        if !crate::real_shader_cutover::is_active() {
            return;
        }
        let pendings = crate::real_shader_cutover::take_pending_native_readbacks();
        if pendings.is_empty() {
            return;
        }
        let device = {
            let mut slot: Option<ID3D12Device> = None;
            with_rt_trylock(|rt| {
                slot = rt.device.clone();
            });
            match slot {
                Some(d) => d,
                None => {
                    let mut dev_opt = None;
                    let cl_b = ManuallyDrop::new(IUnknown::from_raw(cl_raw));
                    let Ok(cl) = cl_b.cast::<ID3D12GraphicsCommandList>() else {
                        return;
                    };
                    if unsafe { cl.GetDevice(&mut dev_opt) }.is_err() {
                        return;
                    }
                    let Some(d) = dev_opt else { return };
                    d
                }
            }
        };
        let cl_b = ManuallyDrop::new(IUnknown::from_raw(cl_raw));
        let Ok(cl) = cl_b.cast::<ID3D12GraphicsCommandList>() else {
            return;
        };
        if unsafe { cl.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
            return;
        }
        for p in pendings {
            // Only the first pair is linted; extra D3D12 barrier transitions
            // desync UE RDG state tracking, so stop after seq 1.
            if p.seq > 1 {
                continue;
            }
            if p.resource_ptr < 0x1_0000 || p.width == 0 || p.height == 0 {
                continue;
            }
            let rt_b = ManuallyDrop::new(IUnknown::from_raw(p.resource_ptr as *mut c_void));
            let Ok(rt_res) = rt_b.cast::<ID3D12Resource>() else {
                continue;
            };
            let desc = unsafe { rt_res.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count > 1 {
                continue;
            }
            let fmt = if p.dxgi_format != 0 {
                p.dxgi_format
            } else {
                desc.Format.0 as u32
            };
            if dxgi_format_bpp(fmt).is_none() {
                continue;
            }
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_u64 = 0u64;
            unsafe {
                device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total_u64));
            }
            let total = total_u64 as usize;
            if total == 0 || total > 64 * 1024 * 1024 {
                continue;
            }
            let heap_props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: total_u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut rb_opt: Option<ID3D12Resource> = None;
            if unsafe {
                device.CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb_opt,
                )
            }
            .is_err()
            {
                continue;
            }
            let Some(readback_buf) = rb_opt else { continue };
            unsafe {
                emit_native_transition(
                    &cl,
                    &rt_res,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(readback_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint,
                    },
                };
                let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(rt_res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                cl.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let _ = ManuallyDrop::take(&mut dst_loc.pResource);
                let _ = ManuallyDrop::take(&mut src_loc.pResource);
                emit_native_transition(
                    &cl,
                    &rt_res,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
            }
            let row_pitch = footprint.Footprint.RowPitch as usize;
            let mut guard = PENDING_NATIVE_RTS.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < 64 {
                guard.push(PendingNativeRt {
                    buf: readback_buf,
                    seq: p.seq,
                    width: footprint.Footprint.Width,
                    height: footprint.Footprint.Height,
                    dxgi_format: fmt,
                    row_pitch,
                    total_bytes: total,
                });
            }
        }
    }
}

/// Finishes pending native readbacks: fence-signals `queue`, waits bounded,
/// unpacks to RGBA8 (host unpacker) and writes `shadow_<seq>_native.png`.
unsafe fn finish_pending_native_readbacks(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    let pending: Vec<PendingNativeRt> = {
        let mut g = PENDING_NATIVE_RTS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    };
    if pending.is_empty() {
        return;
    }
    let out_dir = std::env::var("ASA_REAL_SHADER_SHADOW_OUT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let Some(out_dir) = out_dir else { return };
    let Ok(fence): Result<ID3D12Fence, _> = (unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }) else {
        return;
    };
    if unsafe { queue.Signal(&fence, 1) }.is_err() {
        return;
    }
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if ev.is_null() {
        return;
    }
    // Short bounded wait only: blocking Present for seconds risks UE's own
    // submission watchdog. Incomplete fences requeue for the next Present.
    let wait_ok = unsafe { fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE(ev)) }.is_ok()
        && unsafe { WaitForSingleObject(ev, 200) } == 0;
    unsafe { CloseHandle(ev) };
    if !wait_ok {
        let mut guard = PENDING_NATIVE_RTS.lock().unwrap_or_else(|e| e.into_inner());
        guard.splice(0..0, pending);
        return;
    }
    for item in pending {
        let read_range = D3D12_RANGE {
            Begin: 0,
            End: item.total_bytes,
        };
        let mut mapped: *mut c_void = std::ptr::null_mut();
        if unsafe { item.buf.Map(0, Some(&read_range), Some(&mut mapped)) }.is_err() || mapped.is_null() {
            continue;
        }
        let slice = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), item.total_bytes) };
        let unpacked = unpack_rt_to_rgba8(slice, item.width, item.height, item.row_pitch, item.dxgi_format, 1);
        unsafe { item.buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        let Ok(rgba) = unpacked else { continue };
        let path = std::path::Path::new(&out_dir).join(format!("shadow_{}_native.png", item.seq));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match super::dump::encode_rgba8_png(item.width, item.height, &rgba) {
            Ok(bytes) => match std::fs::write(&path, &bytes) {
                Ok(()) => eprintln!(
                    "asa-client-prof real_shader_cutover: native shadow PNG seq={} -> {}",
                    item.seq,
                    path.display()
                ),
                Err(e) => eprintln!(
                    "asa-client-prof real_shader_cutover: native shadow PNG write failed seq={}: {e}",
                    item.seq
                ),
            },
            Err(e) => eprintln!(
                "asa-client-prof real_shader_cutover: native shadow PNG encode failed seq={}: {e:?}",
                item.seq
            ),
        }
    }
}

unsafe extern "system" fn detour_cl_draw_instanced(cl: *mut c_void, vc: u32, ic: u32, sv: u32, si: u32) {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        with_rt_lock(|rt| {
            let store = &rt.store;
            rt.frame
                .on_draw_or_dispatch(store, cl as usize, DrawOpKind::DrawInstanced, [vc, ic, sv, si]);
        });
    }
    let skip_native = if crate::real_shader_cutover::is_active() {
        crate::real_shader_cutover::on_cl_draw_or_dispatch(cl as usize, DrawOpKind::DrawInstanced, [vc, ic, sv, si])
    } else {
        false
    };
    if !skip_native {
        let orig_addr = ORIG_CL_DRAW_INSTANCED.lookup(vt);
        if orig_addr != 0 {
            let orig: ClDrawInstancedFn = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(cl, vc, ic, sv, si) };
        }
        unsafe { append_pending_native_readbacks(cl) };
    }
}

unsafe extern "system" fn detour_cl_draw_indexed_instanced(
    cl: *mut c_void,
    ic: u32,
    inst: u32,
    si: u32,
    bv: i32,
    sinst: u32,
) {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        with_rt_lock(|rt| {
            let store = &rt.store;
            rt.frame.on_draw_or_dispatch(
                store,
                cl as usize,
                DrawOpKind::DrawIndexedInstanced,
                [ic, inst, si, sinst],
            );
        });
    }
    let skip_native = if crate::real_shader_cutover::is_active() {
        crate::real_shader_cutover::on_cl_draw_or_dispatch(
            cl as usize,
            DrawOpKind::DrawIndexedInstanced,
            [ic, inst, si, sinst],
        )
    } else {
        false
    };
    if !skip_native {
        let orig_addr = ORIG_CL_DRAW_INDEXED.lookup(vt);
        if orig_addr != 0 {
            let orig: ClDrawIndexedFn = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(cl, ic, inst, si, bv, sinst) };
        }
        unsafe { append_pending_native_readbacks(cl) };
    }
}

unsafe extern "system" fn detour_cl_execute_indirect(
    cl: *mut c_void,
    p_sig: *mut c_void,
    max_cnt: u32,
    p_arg: *mut c_void,
    arg_off: u64,
    p_cnt: *mut c_void,
    cnt_off: u64,
) {
    let vt = unsafe { read_com_vtable(cl) };
    if CAPTURING_ACTIVE.load(Ordering::Acquire) {
        with_rt_lock(|rt| {
            let store = &rt.store;
            rt.frame.on_draw_or_dispatch(
                store,
                cl as usize,
                DrawOpKind::ExecuteIndirect,
                [max_cnt, u32::from(!p_cnt.is_null()), 0, 0],
            );
        });
    }
    let skip_native = if crate::real_shader_cutover::is_active() {
        crate::real_shader_cutover::on_cl_draw_or_dispatch(
            cl as usize,
            DrawOpKind::ExecuteIndirect,
            [max_cnt, u32::from(!p_cnt.is_null()), 0, 0],
        )
    } else {
        false
    };
    if !skip_native {
        let orig_addr = ORIG_CL_EXECUTE_INDIRECT.lookup(vt);
        if orig_addr != 0 {
            let orig: ClExecuteIndirectFn = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(cl, p_sig, max_cnt, p_arg, arg_off, p_cnt, cnt_off) };
        }
    }
}

#[cfg(test)]
mod cross_api_sync_tests {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_RENDER_TARGET,
    };

    use super::{D3D12_FLUSH_WAIT_TIMEOUT_MS, dcc_attach_plan, queue_sync_quiet, sync_gate_allows};

    #[test]
    fn queue_quiet_requires_signalled_and_completed() {
        // Nothing signalled yet: quiescence is unprovable -> fail closed.
        assert!(!queue_sync_quiet(0, 0));
        assert!(!queue_sync_quiet(0, 7));
        // Signalled but GPU still behind: not quiet.
        assert!(!queue_sync_quiet(5, 4));
        // Signalled and completed at/past it: quiet.
        assert!(queue_sync_quiet(5, 5));
        assert!(queue_sync_quiet(5, 6));
    }

    #[test]
    fn gate_fail_closed_when_vulkan_may_run_but_not_quiet() {
        // No Vulkan execution possible: routing proceeds without a flush.
        assert!(sync_gate_allows(false, None));
        assert!(sync_gate_allows(false, Some(false)));
        // Vulkan may run: only a proven-quiet flush allows it.
        assert!(!sync_gate_allows(true, None));
        assert!(!sync_gate_allows(true, Some(false)));
        assert!(sync_gate_allows(true, Some(true)));
        // Bounded wait well inside a 60 FPS frame budget headroom.
        assert!(D3D12_FLUSH_WAIT_TIMEOUT_MS > 0 && D3D12_FLUSH_WAIT_TIMEOUT_MS <= 1000);
    }

    #[test]
    fn dcc_plan_transitions_rt_and_dsv_from_non_promotable_states() {
        // COMMON is the decompressed interop state (raw 0); attachments are
        // bound in RENDER_TARGET / DEPTH_WRITE and must come from there.
        assert_eq!(D3D12_RESOURCE_STATE_COMMON.0, 0);
        assert_eq!(D3D12_RESOURCE_STATE_RENDER_TARGET.0, 0x4);
        assert_eq!(D3D12_RESOURCE_STATE_DEPTH_WRITE.0, 0x10);
        let plan = dcc_attach_plan(&[0x1_0000, 0x2_0000], Some(0x3_0000));
        assert_eq!(
            plan,
            vec![
                (0x1_0000, D3D12_RESOURCE_STATE_RENDER_TARGET),
                (0x2_0000, D3D12_RESOURCE_STATE_RENDER_TARGET),
                (0x3_0000, D3D12_RESOURCE_STATE_DEPTH_WRITE),
            ]
        );
    }

    #[test]
    fn dcc_plan_dedups_and_drops_null_pointers() {
        assert!(dcc_attach_plan(&[], None).is_empty());
        assert!(dcc_attach_plan(&[0, 0x10], Some(0)).is_empty());
        // Same resource as RT and DSV (or repeated MRT entries) transitions once.
        let plan = dcc_attach_plan(&[0x1_0000, 0x1_0000], Some(0x1_0000));
        assert_eq!(plan, vec![(0x1_0000, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
    }
}
